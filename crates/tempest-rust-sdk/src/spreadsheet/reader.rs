//! Read `.xlsx` workbooks as rows: an upload, a file, a downloaded
//! export. The port of `tempest_fastapi_sdk.spreadsheet.reader`.
//!
//! Each tab is read as a CSV export is: row 1 is the header, every later
//! row becomes a map keyed by it, blank rows are skipped without shifting
//! the numbering, and [`read_xlsx_as`] parses each row into a schema and
//! reports the first failure by its row number in the sheet.
//!
//! An `.xlsx` is a ZIP, so every reader is bounded before a sheet is
//! parsed: the decompressed size and the compression ratio are checked
//! against the ZIP's central directory, and the rows of a tab are counted
//! as they are read. Past a limit the reader fails with
//! [`SpreadsheetTooLargeError`]; it never returns part of a sheet.

use std::fs::File;
use std::io::{Cursor, Read, Seek};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock};

use indexmap::IndexMap;
use serde_json::{Map, Value, json};
use tokio::sync::Semaphore;
use zip::ZipArchive;

use super::cells::{XlsxCellValue, python_float};
use super::workbook::{self, RawRow, Shared, SheetPart};
use super::writer::python_repr;
use crate::exceptions::{
    AppError, Details, InvalidSpreadsheetError, MessageParams, SheetNotFoundError,
    SpreadsheetRowError, SpreadsheetTooLargeError,
};
use crate::schemas::{FromInput, parse_input};
use crate::schemas::{ValidateError, ValidationErrorItem};

/// Data rows a tab may hold before the readers refuse it.
///
/// Counted per tab, blank rows excluded, while the tab is streamed: row
/// `max_rows + 1` fails before it is kept.
pub const DEFAULT_XLSX_MAX_ROWS: usize = 100_000;

/// Bytes the workbook's parts may add up to once decompressed (100 MiB).
///
/// The size of the upload says nothing about what the parser reads: a
/// 1.7 MB file can inflate to 505 MB of sheet XML. The sum is taken from
/// the ZIP's central directory before any part is opened. A member whose
/// directory entry lies about its size reads up to the declared size and
/// then fails its CRC, as [`InvalidSpreadsheetError`].
pub const DEFAULT_XLSX_MAX_UNCOMPRESSED_BYTES: u64 = 100 * 1024 * 1024;

/// Decompressed-to-compressed size a single ZIP member may reach.
///
/// Checked on members of at least 1 MiB decompressed. Legitimate
/// workbooks measure 7 to 15; a sheet built to inflate, about 300.
pub const DEFAULT_XLSX_MAX_COMPRESSION_RATIO: f64 = 100.0;

/// Members smaller than this (decompressed) skip the ratio check.
const RATIO_FLOOR_BYTES: u64 = 1024 * 1024;

/// Reads the async readers let run at once, across the process.
///
/// Python keeps one semaphore per event loop; here one is shared by every
/// runtime. What it bounds is memory (each read holds its whole tab) and
/// the blocking pool the rest of the service shares. Pass your own
/// [`Semaphore`] to size it differently.
pub const DEFAULT_MAX_CONCURRENT_XLSX_READS: usize = 4;

static READ_SEMAPHORE: LazyLock<Arc<Semaphore>> =
    LazyLock::new(|| Arc::new(Semaphore::new(DEFAULT_MAX_CONCURRENT_XLSX_READS)));

/// One row of a read tab: header to value, in header order.
pub type XlsxRow = IndexMap<String, XlsxCellValue>;

/// Where a workbook is read from: `XlsxSource`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum XlsxSource {
    /// The bytes of the file: an upload, an HTTP body.
    Bytes(Vec<u8>),
    /// A path on the filesystem.
    Path(PathBuf),
}

impl From<Vec<u8>> for XlsxSource {
    fn from(bytes: Vec<u8>) -> Self {
        Self::Bytes(bytes)
    }
}

impl From<&[u8]> for XlsxSource {
    fn from(bytes: &[u8]) -> Self {
        Self::Bytes(bytes.to_vec())
    }
}

impl From<PathBuf> for XlsxSource {
    fn from(path: PathBuf) -> Self {
        Self::Path(path)
    }
}

impl From<&Path> for XlsxSource {
    fn from(path: &Path) -> Self {
        Self::Path(path.to_path_buf())
    }
}

/// Which tab to read: by title, or by position (negative from the end, as
/// a Python index).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SheetRef {
    /// The tab with this title.
    Name(String),
    /// The tab at this position.
    Index(i64),
}

impl Default for SheetRef {
    /// The first tab.
    fn default() -> Self {
        Self::Index(0)
    }
}

impl From<&str> for SheetRef {
    fn from(name: &str) -> Self {
        Self::Name(name.to_owned())
    }
}

impl From<String> for SheetRef {
    fn from(name: String) -> Self {
        Self::Name(name)
    }
}

impl From<i64> for SheetRef {
    fn from(index: i64) -> Self {
        Self::Index(index)
    }
}

impl From<i32> for SheetRef {
    fn from(index: i32) -> Self {
        Self::Index(i64::from(index))
    }
}

impl SheetRef {
    fn repr(&self) -> String {
        match self {
            Self::Name(name) => python_repr(name),
            Self::Index(index) => index.to_string(),
        }
    }

    fn to_json(&self) -> Value {
        match self {
            Self::Name(name) => json!(name),
            Self::Index(index) => json!(index),
        }
    }
}

/// The limits of one read. `None` turns a limit off.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct XlsxLimits {
    /// Data rows a tab may hold: [`DEFAULT_XLSX_MAX_ROWS`].
    pub max_rows: Option<usize>,
    /// Decompressed bytes of the whole archive:
    /// [`DEFAULT_XLSX_MAX_UNCOMPRESSED_BYTES`].
    pub max_uncompressed_bytes: Option<u64>,
    /// Ratio of a member of at least 1 MiB:
    /// [`DEFAULT_XLSX_MAX_COMPRESSION_RATIO`].
    pub max_compression_ratio: Option<f64>,
}

impl Default for XlsxLimits {
    fn default() -> Self {
        Self {
            max_rows: Some(DEFAULT_XLSX_MAX_ROWS),
            max_uncompressed_bytes: Some(DEFAULT_XLSX_MAX_UNCOMPRESSED_BYTES),
            max_compression_ratio: Some(DEFAULT_XLSX_MAX_COMPRESSION_RATIO),
        }
    }
}

/// Why a read failed.
#[derive(Debug)]
pub enum SpreadsheetReadError {
    /// A refused argument, Python's `ValueError` with its message: a limit
    /// that is not positive. A `500` if it reaches a response.
    Invalid(String),
    /// The path could not be opened or read. A `500` if it reaches a
    /// response.
    Io(std::io::Error),
    /// The answer for the client: [`InvalidSpreadsheetError`],
    /// [`SheetNotFoundError`], [`SpreadsheetRowError`],
    /// [`SpreadsheetTooLargeError`], or an error a schema raised.
    App(AppError),
}

impl std::fmt::Display for SpreadsheetReadError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Invalid(message) => formatter.write_str(message),
            Self::Io(error) => write!(formatter, "{error}"),
            Self::App(error) => write!(formatter, "{error}"),
        }
    }
}

impl std::error::Error for SpreadsheetReadError {}

impl<E: crate::exceptions::AppException> From<E> for SpreadsheetReadError {
    fn from(error: E) -> Self {
        Self::App(error.into())
    }
}

impl From<SpreadsheetReadError> for AppError {
    /// The application error as it is; a refused argument or an I/O
    /// failure as a logged `500`, as an unhandled Python exception.
    fn from(error: SpreadsheetReadError) -> Self {
        match error {
            SpreadsheetReadError::App(error) => error,
            other => {
                tracing::error!(error = %other, "spreadsheet read failed");
                Self::default()
            }
        }
    }
}

#[cfg(feature = "api")]
impl axum::response::IntoResponse for SpreadsheetReadError {
    fn into_response(self) -> axum::response::Response {
        AppError::from(self).into_response()
    }
}

fn invalid(reason: impl Into<String>) -> SpreadsheetReadError {
    let mut details: Details = Details::new();
    details.insert("reason".to_owned(), json!(reason.into()));
    InvalidSpreadsheetError {
        details,
        ..InvalidSpreadsheetError::default()
    }
    .into()
}

/// `_number_rows`'s refusal: `kept` rows already held, row `number` would
/// pass `max`. `sheet` is `None` for a CSV export.
pub(super) fn too_many_rows(
    sheet: Option<&str>,
    max: usize,
    kept: usize,
    number: u32,
) -> SpreadsheetReadError {
    let subject: String = sheet.map_or_else(
        || "The sheet".to_owned(),
        |title| format!("Sheet {}", python_repr(title)),
    );
    too_large(
        format!("{subject} has more than {max} data rows (reading stopped at row {number})."),
        &json!({
            "limit": "rows",
            "max": max,
            "actual": kept + 1,
            "sheet": sheet,
            "row": number,
        }),
    )
}

pub(super) fn too_large(message: String, details: &Value) -> SpreadsheetReadError {
    SpreadsheetTooLargeError {
        message: Some(message),
        details: details.as_object().cloned().unwrap_or_default(),
        ..SpreadsheetTooLargeError::default()
    }
    .into()
}

/// `_check_limit`: a limit is positive or off.
pub(super) fn check_limit<T: PartialOrd + Default>(
    name: &str,
    value: Option<T>,
    repr: impl Fn(&T) -> String,
) -> Result<(), SpreadsheetReadError> {
    match value {
        Some(value) if value <= T::default() => Err(SpreadsheetReadError::Invalid(format!(
            "{name} must be positive or None, got {}.",
            repr(&value)
        ))),
        _ => Ok(()),
    }
}

trait ReadSeek: Read + Seek + Send {}

impl<T: Read + Seek + Send> ReadSeek for T {}

type Archive<'a> = ZipArchive<Box<dyn ReadSeek + 'a>>;

/// `_check_archive`: the decompressed total and each member's ratio, from
/// the central directory.
fn check_archive(
    archive: &mut Archive<'_>,
    limits: &XlsxLimits,
) -> Result<(), SpreadsheetReadError> {
    let mut members: Vec<(String, u64, u64)> = Vec::with_capacity(archive.len());
    for index in 0..archive.len() {
        let member = archive
            .by_index_raw(index)
            .map_err(|error| invalid(error.to_string()))?;
        members.push((
            member
                .name()
                .map_err(|error| invalid(error.to_string()))?
                .into_owned(),
            member.size(),
            member.compressed_size(),
        ));
    }
    let total: u64 = members.iter().map(|(_, size, _)| size).sum();
    if let Some(max) = limits.max_uncompressed_bytes
        && total > max
    {
        return Err(too_large(
            format!("The spreadsheet decompresses to {total} bytes; the limit is {max}."),
            &json!({"limit": "uncompressed_bytes", "max": max, "actual": total}),
        ));
    }
    let Some(max) = limits.max_compression_ratio else {
        return Ok(());
    };
    for (name, size, compressed) in members {
        if size < RATIO_FLOOR_BYTES {
            continue;
        }
        #[allow(clippy::cast_precision_loss)]
        let ratio: f64 = size as f64 / compressed.max(1) as f64;
        if ratio > max {
            return Err(too_large(
                format!(
                    "{} decompresses {ratio:.1} times its stored size; the limit is {}.",
                    python_repr(&name),
                    python_float(max)
                ),
                &json!({
                    "limit": "compression_ratio",
                    "max": max,
                    "actual": (ratio * 10.0).round() / 10.0,
                    "member": name,
                }),
            ));
        }
    }
    Ok(())
}

/// `_workbook`: the limits checked, the archive opened and its sheets
/// listed.
fn open<'a>(
    source: &'a XlsxSource,
    limits: &XlsxLimits,
) -> Result<(Archive<'a>, Vec<SheetPart>, Shared), SpreadsheetReadError> {
    check_limit(
        "max_uncompressed_bytes",
        limits.max_uncompressed_bytes,
        u64::to_string,
    )?;
    check_limit(
        "max_compression_ratio",
        limits.max_compression_ratio,
        |ratio| python_float(*ratio),
    )?;
    let reader: Box<dyn ReadSeek + 'a> = match source {
        XlsxSource::Bytes(bytes) => Box::new(Cursor::new(bytes.as_slice())),
        XlsxSource::Path(path) => Box::new(File::open(path).map_err(SpreadsheetReadError::Io)?),
    };
    let mut archive: Archive<'a> =
        ZipArchive::new(reader).map_err(|error| invalid(error.to_string()))?;
    if limits.max_uncompressed_bytes.is_some() || limits.max_compression_ratio.is_some() {
        check_archive(&mut archive, limits)?;
    }
    let (sheets, shared) = workbook::sheets(&mut archive).map_err(invalid)?;
    Ok((archive, sheets, shared))
}

/// One record of the sheet, as `iter_rows(values_only=True)` gives it:
/// as wide as its last cell, holes filled with [`XlsxCellValue::Empty`].
fn record(cells: Vec<(u32, XlsxCellValue)>) -> Vec<XlsxCellValue> {
    let Some(width) = cells.last().map(|(column, _)| *column as usize) else {
        return Vec::new();
    };
    let mut values: Vec<XlsxCellValue> = vec![XlsxCellValue::Empty; width];
    for (column, value) in cells {
        let column: usize = column as usize;
        if (1..=width).contains(&column) {
            values[column - 1] = value;
        }
    }
    values
}

/// `_number_rows` over one tab: what follows the header, numbered as the
/// sheet numbers it, blank rows skipped, `max_rows` enforced.
struct Numbering<'a> {
    title: &'a str,
    max_rows: Option<usize>,
    next: u32,
    header: Option<Vec<String>>,
    rows: Vec<(u32, XlsxRow)>,
}

impl Numbering<'_> {
    fn push(&mut self, values: Vec<XlsxCellValue>) -> Result<(), SpreadsheetReadError> {
        let number: u32 = self.next;
        self.next += 1;
        let Some(header) = self.header.as_ref() else {
            self.header = Some(values.iter().map(ToString::to_string).collect());
            return Ok(());
        };
        let mut cells: Vec<XlsxCellValue> = values.into_iter().take(header.len()).collect();
        if cells.iter().all(XlsxCellValue::is_blank) {
            return Ok(());
        }
        if let Some(max) = self.max_rows
            && self.rows.len() >= max
        {
            return Err(too_many_rows(
                Some(self.title),
                max,
                self.rows.len(),
                number,
            ));
        }
        cells.resize(header.len(), XlsxCellValue::Empty);
        let row: XlsxRow = header.iter().cloned().zip(cells).collect();
        self.rows.push((number, row));
        Ok(())
    }

    /// One `<row>` as the sheet stores it; missing rows before it count as
    /// empty records, as `openpyxl` yields them.
    fn raw(&mut self, (index, cells): RawRow) -> Result<(), SpreadsheetReadError> {
        while self.next < index {
            self.push(Vec::new())?;
        }
        if self.next == index {
            self.push(record(cells))?;
        }
        Ok(())
    }
}

/// `_sheet_rows`: the numbered rows of one tab.
fn sheet_rows(
    archive: &mut Archive<'_>,
    sheet: &SheetPart,
    shared: &Shared,
    max_rows: Option<usize>,
) -> Result<Vec<(u32, XlsxRow)>, SpreadsheetReadError> {
    let mut numbering: Numbering<'_> = Numbering {
        title: &sheet.title,
        max_rows,
        next: 1,
        header: None,
        rows: Vec::new(),
    };
    workbook::rows(
        archive,
        &sheet.path,
        shared,
        |raw| numbering.raw(raw),
        invalid,
    )?;
    Ok(numbering.rows)
}

/// `_pick_sheet`: the tab by title or position.
fn pick<'a>(
    sheets: &'a [SheetPart],
    sheet: &SheetRef,
) -> Result<&'a SheetPart, SpreadsheetReadError> {
    let found: Option<&SheetPart> = match sheet {
        SheetRef::Name(name) => sheets.iter().find(|part| &part.title == name),
        SheetRef::Index(index) => {
            let count: i64 = i64::try_from(sheets.len()).unwrap_or(i64::MAX);
            let position: i64 = if *index < 0 { index + count } else { *index };
            usize::try_from(position)
                .ok()
                .and_then(|position| sheets.get(position))
        }
    };
    found.ok_or_else(|| {
        let mut params: MessageParams = MessageParams::new();
        params.insert(
            "sheet".to_owned(),
            match sheet {
                SheetRef::Name(name) => name.clone(),
                SheetRef::Index(index) => index.to_string(),
            },
        );
        SheetNotFoundError {
            message: Some(format!("The spreadsheet has no sheet {}.", sheet.repr())),
            message_params: params,
            details: json!({
                "sheet": sheet.to_json(),
                "available": sheets.iter().map(|part| part.title.clone()).collect::<Vec<String>>(),
            })
            .as_object()
            .cloned()
            .unwrap_or_default(),
            ..SheetNotFoundError::default()
        }
        .into()
    })
}

/// `_read_sheet`: one tab, numbered.
fn read_sheet(
    source: &XlsxSource,
    sheet: &SheetRef,
    limits: &XlsxLimits,
) -> Result<(String, Vec<(u32, XlsxRow)>), SpreadsheetReadError> {
    check_limit("max_rows", limits.max_rows, usize::to_string)?;
    let (mut archive, sheets, shared) = open(source, limits)?;
    let part: SheetPart = pick(&sheets, sheet)?.clone();
    let rows: Vec<(u32, XlsxRow)> = sheet_rows(&mut archive, &part, &shared, limits.max_rows)?;
    Ok((part.title, rows))
}

/// Read one tab of a workbook as a list of rows.
///
/// Row 1 is the header; a header cell that is not text is named by its
/// Python `str()`, an empty one is `""`. Columns past the header are
/// dropped, short rows padded with [`XlsxCellValue::Empty`].
///
/// # Errors
///
/// - [`SpreadsheetReadError::App`] with [`InvalidSpreadsheetError`] when
///   the file is not an `.xlsx`, [`SheetNotFoundError`] when the tab does
///   not exist, [`SpreadsheetTooLargeError`] past a limit;
/// - [`SpreadsheetReadError::Invalid`] for a limit that is not positive;
/// - [`SpreadsheetReadError::Io`] when the path cannot be read.
pub fn read_xlsx(
    source: &XlsxSource,
    sheet: impl Into<SheetRef>,
    limits: &XlsxLimits,
) -> Result<Vec<XlsxRow>, SpreadsheetReadError> {
    let (_, rows) = read_sheet(source, &sheet.into(), limits)?;
    Ok(rows.into_iter().map(|(_, row)| row).collect())
}

/// Read every tab, keyed by title, in workbook order.
///
/// # Errors
///
/// As [`read_xlsx`], without the missing tab; `max_rows` applies to each
/// tab on its own.
pub fn read_xlsx_sheets(
    source: &XlsxSource,
    limits: &XlsxLimits,
) -> Result<IndexMap<String, Vec<XlsxRow>>, SpreadsheetReadError> {
    check_limit("max_rows", limits.max_rows, usize::to_string)?;
    let (mut archive, sheets, shared) = open(source, limits)?;
    let mut read: IndexMap<String, Vec<XlsxRow>> = IndexMap::new();
    for part in &sheets {
        let rows: Vec<(u32, XlsxRow)> = sheet_rows(&mut archive, part, &shared, limits.max_rows)?;
        read.insert(
            part.title.clone(),
            rows.into_iter().map(|(_, row)| row).collect(),
        );
    }
    Ok(read)
}

/// Read one tab and parse each row into `T`.
///
/// Each row goes to `T` as a JSON object of its cells
/// ([`XlsxCellValue::to_json`]); with `omit_blank` the blank cells are
/// left out, so a field's default applies to an empty cell.
///
/// # Errors
///
/// As [`read_xlsx`], plus [`SpreadsheetRowError`] for the first row that
/// fails, naming the row as the sheet numbers it, the tab and the
/// validation errors; an application error a validator raises is
/// returned as it is.
pub fn read_xlsx_as<T: FromInput>(
    source: &XlsxSource,
    sheet: impl Into<SheetRef>,
    omit_blank: bool,
    limits: &XlsxLimits,
) -> Result<Vec<T>, SpreadsheetReadError> {
    let (title, rows) = read_sheet(source, &sheet.into(), limits)?;
    let payloads = rows.into_iter().map(|(number, row)| {
        let payload: Map<String, Value> = row
            .iter()
            .filter(|(_, value)| !omit_blank || !value.is_blank())
            .map(|(key, value)| (key.clone(), value.to_json()))
            .collect();
        (number, payload)
    });
    validate_rows(payloads, |number, errors| row_error(number, &title, errors))
}

/// `_validate_rows`: each payload parsed into `T`; the first failure is
/// `row_error(number, errors)`, an application error a validator raises
/// is returned as it is.
pub(super) fn validate_rows<T: FromInput>(
    payloads: impl Iterator<Item = (u32, Map<String, Value>)>,
    row_error: impl Fn(u32, &[Value]) -> SpreadsheetReadError,
) -> Result<Vec<T>, SpreadsheetReadError> {
    let mut models: Vec<T> = Vec::new();
    for (number, payload) in payloads {
        match parse_input::<T>(&Value::Object(payload), &[]) {
            Ok(model) => models.push(model),
            Err(ValidateError::App(error)) => return Err(SpreadsheetReadError::App(*error)),
            Err(ValidateError::Fields(items)) => {
                return Err(row_error(number, &error_items(&items)));
            }
        }
    }
    Ok(models)
}

/// `exc.errors(include_url=False, include_context=False)`.
fn error_items(items: &[ValidationErrorItem]) -> Vec<Value> {
    items
        .iter()
        .map(|item| json!({"type": item.error_type, "loc": item.loc, "msg": item.msg, "input": item.input}))
        .collect()
}

fn row_error(number: u32, title: &str, errors: &[Value]) -> SpreadsheetReadError {
    let mut params: MessageParams = MessageParams::new();
    params.insert("row".to_owned(), number.to_string());
    params.insert("sheet".to_owned(), title.to_owned());
    SpreadsheetRowError {
        message: Some(format!(
            "Row {number} of sheet {} failed validation.",
            python_repr(title)
        )),
        message_params: params,
        details: json!({"row": number, "sheet": title, "errors": errors})
            .as_object()
            .cloned()
            .unwrap_or_default(),
        ..SpreadsheetRowError::default()
    }
    .into()
}

/// The admin import's `_uncached_formulas`: formula cells of the first
/// tab without a calculated value (see `workbook::uncached_formulas`).
/// Run after [`read_xlsx`] accepted `bytes`, so the archive is within
/// its limits.
///
/// # Errors
///
/// [`InvalidSpreadsheetError`] when a part cannot be read.
#[cfg(feature = "admin")]
pub(crate) fn uncached_formulas(bytes: &[u8]) -> Result<Vec<String>, SpreadsheetReadError> {
    let reader: Box<dyn ReadSeek + '_> = Box::new(Cursor::new(bytes));
    let mut archive: Archive<'_> =
        ZipArchive::new(reader).map_err(|error| invalid(error.to_string()))?;
    let (sheets, _) = workbook::sheets(&mut archive).map_err(invalid)?;
    let Some(first) = sheets.first() else {
        return Ok(Vec::new());
    };
    if archive.index_for_name(&first.path).is_none() {
        return Ok(Vec::new());
    }
    workbook::uncached_formulas(&mut archive, &first.path).map_err(invalid)
}

/// Run `job` on the blocking pool once `semaphore` (or the shared one)
/// gives a permit.
pub(crate) async fn guarded<T: Send + 'static>(
    semaphore: Option<Arc<Semaphore>>,
    job: impl FnOnce() -> Result<T, SpreadsheetReadError> + Send + 'static,
) -> Result<T, SpreadsheetReadError> {
    let semaphore: Arc<Semaphore> = semaphore.unwrap_or_else(|| Arc::clone(&READ_SEMAPHORE));
    let _permit = semaphore
        .acquire_owned()
        .await
        .map_err(|error| SpreadsheetReadError::Io(std::io::Error::other(error)))?;
    match tokio::task::spawn_blocking(job).await {
        Ok(result) => result,
        Err(error) if error.is_panic() => std::panic::resume_unwind(error.into_panic()),
        Err(error) => Err(SpreadsheetReadError::Io(std::io::Error::other(error))),
    }
}

/// [`read_xlsx`] on the blocking pool, at most
/// [`DEFAULT_MAX_CONCURRENT_XLSX_READS`] at once unless `semaphore` is
/// given.
///
/// # Errors
///
/// As [`read_xlsx`].
pub async fn read_xlsx_async(
    source: XlsxSource,
    sheet: impl Into<SheetRef>,
    limits: XlsxLimits,
    semaphore: Option<Arc<Semaphore>>,
) -> Result<Vec<XlsxRow>, SpreadsheetReadError> {
    let sheet: SheetRef = sheet.into();
    guarded(semaphore, move || read_xlsx(&source, sheet, &limits)).await
}

/// [`read_xlsx_sheets`] on the blocking pool, bounded as
/// [`read_xlsx_async`].
///
/// # Errors
///
/// As [`read_xlsx_sheets`].
pub async fn read_xlsx_sheets_async(
    source: XlsxSource,
    limits: XlsxLimits,
    semaphore: Option<Arc<Semaphore>>,
) -> Result<IndexMap<String, Vec<XlsxRow>>, SpreadsheetReadError> {
    guarded(semaphore, move || read_xlsx_sheets(&source, &limits)).await
}

/// [`read_xlsx_as`] on the blocking pool, bounded as
/// [`read_xlsx_async`].
///
/// # Errors
///
/// As [`read_xlsx_as`].
pub async fn read_xlsx_as_async<T: FromInput + Send + 'static>(
    source: XlsxSource,
    sheet: impl Into<SheetRef>,
    omit_blank: bool,
    limits: XlsxLimits,
    semaphore: Option<Arc<Semaphore>>,
) -> Result<Vec<T>, SpreadsheetReadError> {
    let sheet: SheetRef = sheet.into();
    guarded(semaphore, move || {
        read_xlsx_as(&source, sheet, omit_blank, &limits)
    })
    .await
}
