//! The parts of an `.xlsx` a value reader needs, read as `openpyxl`
//! (`read_only=True, data_only=True`) reads them: the sheet list and
//! date system, the shared strings, the date formats, and each sheet's
//! rows, streamed.

use std::collections::{HashMap, HashSet};
use std::io::{BufReader, Read, Seek};

use quick_xml::Reader;
use quick_xml::events::{BytesStart, Event};
use zip::ZipArchive;

use super::cells::{
    XlsxCellValue, builtin_format, cast_number, from_excel, from_iso8601, is_date_format,
    is_timedelta_format,
};

/// Why a part could not be read: the `details.reason` of
/// `InvalidSpreadsheetError`.
pub(super) type Reason = String;

/// One sheet of the workbook: its title and its part in the archive.
#[derive(Debug, Clone)]
pub(super) struct SheetPart {
    pub(super) title: String,
    pub(super) path: String,
}

/// What every sheet shares: the strings, the date styles, the date
/// system.
#[derive(Debug, Default)]
pub(super) struct Shared {
    strings: Vec<String>,
    dates: HashSet<usize>,
    durations: HashSet<usize>,
    date1904: bool,
}

/// One row as the sheet stores it: its number and its cells by column.
pub(super) type RawRow = (u32, Vec<(u32, XlsxCellValue)>);

fn local(name: &[u8]) -> &[u8] {
    name.rsplit(|byte| *byte == b':').next().unwrap_or(name)
}

fn attribute(start: &BytesStart<'_>, name: &str) -> Option<String> {
    start.attributes().flatten().find_map(|attribute| {
        (local(attribute.key.as_ref().as_bytes()) == name.as_bytes()).then(|| {
            attribute
                .normalized_value(quick_xml::XmlVersion::Implicit1_0)
                .map(std::borrow::Cow::into_owned)
                .unwrap_or_default()
        })
    })
}

fn part<R: Read + Seek>(archive: &mut ZipArchive<R>, path: &str) -> Result<Option<String>, Reason> {
    let mut file = match archive.by_name(path) {
        Ok(file) => file,
        Err(zip::result::ZipError::FileNotFound) => return Ok(None),
        Err(error) => return Err(error.to_string()),
    };
    let mut text: String = String::new();
    file.read_to_string(&mut text)
        .map_err(|error| error.to_string())?;
    Ok(Some(text))
}

/// Every start or empty element of `xml`.
fn starts(xml: &str, mut visit: impl FnMut(&BytesStart<'_>)) -> Result<(), Reason> {
    let mut reader: Reader<&[u8]> = Reader::from_str(xml);
    loop {
        match reader.read_event().map_err(|error| error.to_string())? {
            Event::Start(start) | Event::Empty(start) => visit(&start),
            Event::Eof => return Ok(()),
            _ => {}
        }
    }
}

/// One relationship of the workbook: its type (the last segment of the
/// type URI) and the archive path it points to.
struct Relationship {
    kind: String,
    path: String,
}

/// The content types of the workbook part `openpyxl` accepts.
const WORKBOOK_TYPES: [&str; 4] = [
    "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml",
    "application/vnd.openxmlformats-officedocument.spreadsheetml.template.main+xml",
    "application/vnd.ms-excel.sheet.macroEnabled.main+xml",
    "application/vnd.ms-excel.template.macroEnabled.main+xml",
];

/// The workbook part named by `[Content_Types].xml`.
fn workbook_path<R: Read + Seek>(archive: &mut ZipArchive<R>) -> Result<String, Reason> {
    let types: String = part(archive, "[Content_Types].xml")?
        .ok_or_else(|| "There is no item named '[Content_Types].xml' in the archive".to_owned())?;
    let mut found: Option<String> = None;
    starts(&types, |start| {
        if found.is_none()
            && local(start.name().as_ref().as_bytes()) == b"Override"
            && attribute(start, "ContentType")
                .is_some_and(|kind| WORKBOOK_TYPES.contains(&kind.as_str()))
        {
            found =
                attribute(start, "PartName").map(|name| name.trim_start_matches('/').to_owned());
        }
    })?;
    found.ok_or_else(|| "File contains no valid workbook part".to_owned())
}

/// The relationships of the part at `owner`, by id, with their targets
/// resolved against the part's folder.
fn relationships<R: Read + Seek>(
    archive: &mut ZipArchive<R>,
    owner: &str,
) -> Result<HashMap<String, Relationship>, Reason> {
    let (folder, name) = owner.rsplit_once('/').unwrap_or(("", owner));
    let rels: String = if folder.is_empty() {
        format!("_rels/{name}.rels")
    } else {
        format!("{folder}/_rels/{name}.rels")
    };
    let Some(xml) = part(archive, &rels)? else {
        return Ok(HashMap::new());
    };
    let mut found: HashMap<String, Relationship> = HashMap::new();
    starts(&xml, |start| {
        if local(start.name().as_ref().as_bytes()) != b"Relationship" {
            return;
        }
        if let (Some(id), Some(target)) = (attribute(start, "Id"), attribute(start, "Target")) {
            let path: String = match target.strip_prefix('/') {
                Some(absolute) => absolute.to_owned(),
                None if folder.is_empty() => target,
                None => format!("{folder}/{target}"),
            };
            let kind: String = attribute(start, "Type")
                .and_then(|kind| kind.rsplit('/').next().map(ToOwned::to_owned))
                .unwrap_or_default();
            found.insert(id, Relationship { kind, path });
        }
    })?;
    Ok(found)
}

/// The worksheets of the workbook, in order, and what they share.
pub(super) fn sheets<R: Read + Seek>(
    archive: &mut ZipArchive<R>,
) -> Result<(Vec<SheetPart>, Shared), Reason> {
    let path: String = workbook_path(archive)?;
    let workbook: String = part(archive, &path)?
        .ok_or_else(|| format!("There is no item named '{path}' in the archive"))?;
    let targets: HashMap<String, Relationship> = relationships(archive, &path)?;
    let mut sheets: Vec<SheetPart> = Vec::new();
    let mut date1904: bool = false;
    let mut missing: Option<String> = None;
    starts(&workbook, |start| {
        match local(start.name().as_ref().as_bytes()) {
            b"workbookPr" => {
                date1904 =
                    attribute(start, "date1904").is_some_and(|flag| flag == "1" || flag == "true");
            }
            b"sheet" => {
                let title: String = attribute(start, "name").unwrap_or_default();
                match attribute(start, "id").and_then(|id| targets.get(&id)) {
                    Some(target) if target.kind == "worksheet" => sheets.push(SheetPart {
                        title,
                        path: target.path.clone(),
                    }),
                    Some(_) => {}
                    None => missing = Some(title),
                }
            }
            _ => {}
        }
    })?;
    if let Some(title) = missing {
        return Err(format!("sheet {title:?} has no part"));
    }
    let mut shared: Shared = Shared {
        date1904,
        ..Shared::default()
    };
    for target in targets.values() {
        match target.kind.as_str() {
            "sharedStrings" => {
                if let Some(xml) = part(archive, &target.path)? {
                    shared.strings = strings(&xml)?;
                }
            }
            "styles" => {
                if let Some(xml) = part(archive, &target.path)? {
                    (shared.dates, shared.durations) = date_styles(&xml)?;
                }
            }
            _ => {}
        }
    }
    Ok((sheets, shared))
}

/// The text of every `<si>`: its plain `<t>` and the `<t>` of its runs,
/// phonetic runs left out, with `x005F_` removed as `openpyxl` does.
fn strings(xml: &str) -> Result<Vec<String>, Reason> {
    let mut reader: Reader<&[u8]> = Reader::from_str(xml);
    let mut strings: Vec<String> = Vec::new();
    let mut current: Option<String> = None;
    let mut in_text: bool = false;
    let mut phonetic: u32 = 0;
    loop {
        match reader.read_event().map_err(|error| error.to_string())? {
            Event::Start(start) => match local(start.name().as_ref().as_bytes()) {
                b"si" => current = Some(String::new()),
                b"t" => in_text = phonetic == 0,
                b"rPh" => phonetic += 1,
                _ => {}
            },
            Event::Empty(start) if local(start.name().as_ref().as_bytes()) == b"si" => {
                strings.push(String::new());
            }
            Event::End(end) => match local(end.name().as_ref().as_bytes()) {
                b"si" => strings.push(current.take().unwrap_or_default().replace("x005F_", "")),
                b"t" => in_text = false,
                b"rPh" => phonetic = phonetic.saturating_sub(1),
                _ => {}
            },
            Event::Text(text) if in_text => {
                if let Some(current) = current.as_mut() {
                    current.push_str(&text.xml_content(quick_xml::XmlVersion::Implicit1_0));
                }
            }
            Event::GeneralRef(reference) if in_text => {
                if let Some(current) = current.as_mut() {
                    current.push_str(&entity(&reference));
                }
            }
            Event::Eof => return Ok(strings),
            _ => {}
        }
    }
}

fn entity(name: &str) -> String {
    match name {
        "amp" => "&".to_owned(),
        "lt" => "<".to_owned(),
        "gt" => ">".to_owned(),
        "quot" => "\"".to_owned(),
        "apos" => "'".to_owned(),
        other => {
            let code: Option<u32> = other
                .strip_prefix("#x")
                .and_then(|hex| u32::from_str_radix(hex, 16).ok())
                .or_else(|| {
                    other
                        .strip_prefix('#')
                        .and_then(|decimal| decimal.parse().ok())
                });
            code.and_then(char::from_u32)
                .map(String::from)
                .unwrap_or_default()
        }
    }
}

/// The `cellXfs` indexes whose number format is a date, and those whose
/// format is a duration.
fn date_styles(xml: &str) -> Result<(HashSet<usize>, HashSet<usize>), Reason> {
    let mut custom: HashMap<u32, String> = HashMap::new();
    let mut formats: Vec<u32> = Vec::new();
    let mut reader: Reader<&[u8]> = Reader::from_str(xml);
    let mut in_cell_xfs: bool = false;
    loop {
        match reader.read_event().map_err(|error| error.to_string())? {
            Event::Start(start) | Event::Empty(start) => {
                match local(start.name().as_ref().as_bytes()) {
                    b"numFmt" => {
                        if let (Some(id), Some(code)) = (
                            attribute(&start, "numFmtId"),
                            attribute(&start, "formatCode"),
                        ) {
                            custom.insert(id.parse().unwrap_or(u32::MAX), code);
                        }
                    }
                    b"cellXfs" => in_cell_xfs = true,
                    b"xf" if in_cell_xfs => {
                        formats.push(
                            attribute(&start, "numFmtId")
                                .and_then(|id| id.parse().ok())
                                .unwrap_or(0),
                        );
                    }
                    _ => {}
                }
            }
            Event::End(end) if local(end.name().as_ref().as_bytes()) == b"cellXfs" => {
                in_cell_xfs = false;
            }
            Event::Eof => break,
            _ => {}
        }
    }
    let mut dates: HashSet<usize> = HashSet::new();
    let mut durations: HashSet<usize> = HashSet::new();
    for (index, id) in formats.iter().enumerate() {
        let format: Option<&str> = custom
            .get(id)
            .map(String::as_str)
            .or_else(|| builtin_format(*id));
        if let Some(format) = format {
            if is_date_format(format) {
                dates.insert(index);
            }
            if is_timedelta_format(format) {
                durations.insert(index);
            }
        }
    }
    Ok((dates, durations))
}

/// `coordinate_to_tuple`: the row and column of `A1`.
fn coordinate(reference: &str) -> Option<(u32, u32)> {
    let letters: usize = reference
        .chars()
        .take_while(char::is_ascii_alphabetic)
        .count();
    let row: u32 = reference[letters..].parse().ok()?;
    let column: u32 = reference[..letters]
        .chars()
        .try_fold(0_u32, |column, letter| {
            column
                .checked_mul(26)?
                .checked_add(u32::from(letter.to_ascii_uppercase()) - u32::from('A') + 1)
        })?;
    Some((row, column))
}

/// The number of a `<row>`: its `r`, or the one after `previous`.
fn row_number(start: &BytesStart<'_>, previous: u32) -> u32 {
    attribute(start, "r")
        .and_then(|number| number.parse().ok())
        .unwrap_or(previous + 1)
}

/// The column of a `<c>`: from its `r`, or the one after `previous`.
fn column_number(start: &BytesStart<'_>, previous: u32) -> u32 {
    attribute(start, "r")
        .and_then(|reference| coordinate(&reference))
        .map_or(previous + 1, |(_, column)| column)
}

/// One `<c>` being read.
#[derive(Default)]
struct Cell {
    kind: String,
    style: usize,
    column: u32,
    value: Option<String>,
    inline: Option<String>,
}

impl Cell {
    /// A `<c>` opened at `column`, with its type and style.
    fn start(start: &BytesStart<'_>, column: u32) -> Self {
        Self {
            kind: attribute(start, "t").unwrap_or_else(|| "n".to_owned()),
            style: attribute(start, "s")
                .and_then(|style| style.parse().ok())
                .unwrap_or(0),
            column,
            ..Self::default()
        }
    }

    /// `parse_cell` of `WorkSheetParser` with `data_only=True`.
    fn finish(self, shared: &Shared) -> XlsxCellValue {
        if self.kind == "inlineStr" {
            return self
                .inline
                .map_or(XlsxCellValue::Empty, XlsxCellValue::Text);
        }
        let Some(value) = self.value.filter(|value| !value.is_empty()) else {
            return XlsxCellValue::Empty;
        };
        match self.kind.as_str() {
            "n" => {
                let Some(number) = cast_number(&value) else {
                    return XlsxCellValue::Text(value);
                };
                if shared.dates.contains(&self.style) {
                    from_excel(
                        &number,
                        shared.date1904,
                        shared.durations.contains(&self.style),
                    )
                } else {
                    number
                }
            }
            "s" => value
                .trim()
                .parse::<usize>()
                .ok()
                .and_then(|index| shared.strings.get(index).cloned())
                .map_or(XlsxCellValue::Empty, XlsxCellValue::Text),
            "b" => XlsxCellValue::Bool(value.trim().parse::<i64>().is_ok_and(|flag| flag != 0)),
            "d" => from_iso8601(&value),
            _ => XlsxCellValue::Text(value),
        }
    }
}

/// Stream the rows of the sheet at `path`, calling `row` for each, in
/// order. An error from `row` stops the read.
pub(super) fn rows<R: Read + Seek, E>(
    archive: &mut ZipArchive<R>,
    path: &str,
    shared: &Shared,
    mut row: impl FnMut(RawRow) -> Result<(), E>,
    invalid: impl Fn(Reason) -> E,
) -> Result<(), E> {
    let file = archive
        .by_name(path)
        .map_err(|error| invalid(error.to_string()))?;
    let mut reader: Reader<BufReader<_>> = Reader::from_reader(BufReader::new(file));
    let mut buffer: Vec<u8> = Vec::new();
    let mut row_counter: u32 = 0;
    let mut column_counter: u32 = 0;
    let mut cells: Vec<(u32, XlsxCellValue)> = Vec::new();
    let mut cell: Option<Cell> = None;
    let mut text: Option<String> = None;
    let mut in_inline: bool = false;
    let mut phonetic: u32 = 0;
    loop {
        let event = reader
            .read_event_into(&mut buffer)
            .map_err(|error| invalid(error.to_string()))?;
        match event {
            Event::Empty(start) => match local(start.name().as_ref().as_bytes()) {
                b"row" => {
                    row_counter = row_number(&start, row_counter);
                    row((row_counter, Vec::new()))?;
                }
                b"c" => {
                    column_counter = column_number(&start, column_counter);
                    cells.push((column_counter, XlsxCellValue::Empty));
                }
                _ => {}
            },
            Event::Start(start) => match local(start.name().as_ref().as_bytes()) {
                b"row" => {
                    row_counter = row_number(&start, row_counter);
                    column_counter = 0;
                    cells.clear();
                }
                b"c" => {
                    column_counter = column_number(&start, column_counter);
                    cell = Some(Cell::start(&start, column_counter));
                }
                b"v" => text = Some(String::new()),
                b"is" => in_inline = true,
                b"rPh" => phonetic += 1,
                b"t" if in_inline && phonetic == 0 => text = Some(String::new()),
                _ => {}
            },
            Event::End(end) => match local(end.name().as_ref().as_bytes()) {
                b"v" => {
                    if let Some(cell) = cell.as_mut() {
                        cell.value = text.take();
                    }
                }
                b"t" if in_inline => {
                    if let (Some(cell), Some(piece)) = (cell.as_mut(), text.take()) {
                        cell.inline.get_or_insert_with(String::new).push_str(&piece);
                    }
                }
                b"is" => {
                    in_inline = false;
                    if let Some(cell) = cell.as_mut() {
                        cell.inline.get_or_insert_with(String::new);
                    }
                }
                b"rPh" => phonetic = phonetic.saturating_sub(1),
                b"c" => {
                    if let Some(done) = cell.take() {
                        let column: u32 = done.column;
                        cells.push((column, done.finish(shared)));
                    }
                }
                b"row" => {
                    row((row_counter, std::mem::take(&mut cells)))?;
                }
                _ => {}
            },
            Event::Text(content) => {
                if let Some(text) = text.as_mut() {
                    text.push_str(&content.xml_content(quick_xml::XmlVersion::Implicit1_0));
                }
            }
            Event::GeneralRef(reference) => {
                if let Some(text) = text.as_mut() {
                    text.push_str(&entity(&reference));
                }
            }
            Event::Eof => return Ok(()),
            _ => {}
        }
        buffer.clear();
    }
}

#[cfg(feature = "admin")]
/// Column letters of a 1-based column index (`1` is `A`): `_letters_for`.
fn letters(mut column: u32) -> String {
    let mut out: Vec<char> = Vec::new();
    while column > 0 {
        let remainder: u32 = (column - 1) % 26;
        column = (column - 1) / 26;
        out.push(char::from_u32(u32::from('A') + remainder).unwrap_or('A'));
    }
    out.iter().rev().collect()
}

#[cfg(feature = "admin")]
/// What `_uncached_formulas` looks at in one `<c>`: its direct `<v>`
/// (and whether it holds text), `<is>` and `<f>`.
#[derive(Default)]
struct FormulaCell {
    column: u32,
    string_typed: bool,
    value: Option<bool>,
    inline: bool,
    formula: bool,
}

#[cfg(feature = "admin")]
impl FormulaCell {
    /// Whether the formula, if any, stored its result.
    fn cached(&self) -> bool {
        self.value == Some(true) || (self.value.is_some() && self.string_typed)
    }
}

#[cfg(feature = "admin")]
/// `_uncached_formulas` over the sheet at `path`: the coordinates (`B2`),
/// in sheet order, of formula cells with no calculated value in a column
/// whose row-1 cell has one. A formula counts as cached when its `<v>`
/// holds text, or is empty on a `t="str"` cell (a formula that evaluated
/// to empty text).
pub(super) fn uncached_formulas<R: Read + Seek>(
    archive: &mut ZipArchive<R>,
    path: &str,
) -> Result<Vec<String>, Reason> {
    let file = archive.by_name(path).map_err(|error| error.to_string())?;
    let mut reader: Reader<BufReader<_>> = Reader::from_reader(BufReader::new(file));
    let mut buffer: Vec<u8> = Vec::new();
    let mut headed: HashSet<u32> = HashSet::new();
    let mut missing: Vec<(u32, String)> = Vec::new();
    let mut row_counter: u32 = 0;
    let mut column_counter: u32 = 0;
    let mut cell: Option<FormulaCell> = None;
    let mut depth: u32 = 0;
    let mut in_value: bool = false;
    loop {
        let event = reader
            .read_event_into(&mut buffer)
            .map_err(|error| error.to_string())?;
        let empty: bool = matches!(event, Event::Empty(_));
        match event {
            Event::Start(start) | Event::Empty(start) if cell.is_none() => {
                match local(start.name().as_ref().as_bytes()) {
                    b"row" => {
                        row_counter = row_number(&start, row_counter);
                        column_counter = 0;
                    }
                    b"c" => {
                        column_counter = column_number(&start, column_counter);
                        if !empty {
                            cell = Some(FormulaCell {
                                column: column_counter,
                                string_typed: attribute(&start, "t").as_deref() == Some("str"),
                                ..FormulaCell::default()
                            });
                            depth = 0;
                        }
                    }
                    _ => {}
                }
            }
            Event::Start(start) | Event::Empty(start) => {
                if depth == 0
                    && let Some(cell) = cell.as_mut()
                {
                    match local(start.name().as_ref().as_bytes()) {
                        b"v" => {
                            cell.value = Some(false);
                            in_value = !empty;
                        }
                        b"is" => cell.inline = true,
                        b"f" => cell.formula = true,
                        _ => {}
                    }
                }
                if !empty {
                    depth += 1;
                }
            }
            Event::Text(content) if in_value && depth == 1 && !content.is_empty() => {
                if let Some(cell) = cell.as_mut() {
                    cell.value = Some(true);
                }
            }
            Event::GeneralRef(_) if in_value && depth == 1 => {
                if let Some(cell) = cell.as_mut() {
                    cell.value = Some(true);
                }
            }
            Event::End(_) if depth > 0 => {
                depth -= 1;
                in_value = in_value && depth > 0;
            }
            Event::End(end) if local(end.name().as_ref().as_bytes()) == b"c" => {
                if let Some(done) = cell.take() {
                    let has_value: bool = done.value.is_some() || done.inline;
                    if row_counter == 1 {
                        if has_value {
                            headed.insert(done.column);
                        }
                    } else if done.formula && !done.cached() {
                        let reference: String = format!("{}{row_counter}", letters(done.column));
                        missing.push((done.column, reference));
                    }
                }
            }
            Event::Eof => break,
            _ => {}
        }
        buffer.clear();
    }
    Ok(missing
        .into_iter()
        .filter(|(column, _)| headed.contains(column))
        .map(|(_, reference)| reference)
        .collect())
}
