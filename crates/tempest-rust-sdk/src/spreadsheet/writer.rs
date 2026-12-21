//! Row-by-row worksheet writing with a cursor, column specs and a theme:
//! the port of `tempest_fastapi_sdk.spreadsheet.writer`.
//!
//! [`SheetWriter`] keeps the row cursor, applies per-column number formats
//! and alignment from one [`Column`] list, and paints the theme from a
//! [`SheetStyle`]. Callers describe the table once and then append rows.
//! Rows are numbered from 1, as Excel and `openpyxl` number them.

use std::fmt;
use std::fmt::Write as _;

use chrono::{NaiveDate, NaiveDateTime};
use rust_xlsxwriter::{
    ColNum, Color, Format, FormatAlign, FormatBorder, FormatPattern, RowNum, Workbook, Worksheet,
    XlsxError,
};

use super::styles::SheetStyle;

/// The number format `openpyxl` gives a date written with none:
/// `yyyy-mm-dd`.
pub const DEFAULT_DATE_FORMAT: &str = "yyyy-mm-dd";

/// The number format `openpyxl` gives a date and time written with none:
/// `yyyy-mm-dd h:mm:ss`.
pub const DEFAULT_DATETIME_FORMAT: &str = "yyyy-mm-dd h:mm:ss";

/// The name of the only sheet of [`new_workbook`] called with no titles,
/// `openpyxl`'s default.
pub const DEFAULT_SHEET_TITLE: &str = "Sheet";

/// A [`Formula`] whose expression does not start with `=`: Python's
/// `ValueError`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FormulaError {
    /// The refused expression.
    pub expression: String,
}

impl fmt::Display for FormulaError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "Formula expression must start with '=', got {}",
            python_repr(&self.expression)
        )
    }
}

/// `repr()` of a Python string: single quotes unless the text has a single
/// quote and no double one, backslash escapes for the quote, `\`, `\n`,
/// `\r`, `\t` and other control characters.
pub(super) fn python_repr(text: &str) -> String {
    let quote: char = if text.contains('\'') && !text.contains('"') {
        '"'
    } else {
        '\''
    };
    let mut repr: String = String::from(quote);
    for character in text.chars() {
        match character {
            '\\' => repr.push_str("\\\\"),
            '\n' => repr.push_str("\\n"),
            '\r' => repr.push_str("\\r"),
            '\t' => repr.push_str("\\t"),
            _ if character == quote => {
                repr.push('\\');
                repr.push(character);
            }
            _ if character.is_control() => {
                write!(repr, "\\x{:02x}", u32::from(character)).unwrap_or_default();
            }
            _ => repr.push(character),
        }
    }
    repr.push(quote);
    repr
}

impl std::error::Error for FormulaError {}

/// A cell that holds a live formula: `Formula`.
///
/// A plain string is always written as text, whatever its first
/// character; only a `Formula` becomes a formula. Before that split, any
/// string starting with `=` became one, which made every exported
/// user-controlled string a formula-injection vector.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Formula {
    expression: String,
}

impl Formula {
    /// The formula `expression`, `=` included (`"=SUM(C2:C9)"`).
    ///
    /// # Errors
    ///
    /// [`FormulaError`] when `expression` does not start with `=`.
    pub fn new(expression: impl Into<String>) -> Result<Self, FormulaError> {
        let expression: String = expression.into();
        if !expression.starts_with('=') {
            return Err(FormulaError { expression });
        }
        Ok(Self { expression })
    }

    /// The expression, `=` included.
    #[must_use]
    pub fn expression(&self) -> &str {
        &self.expression
    }
}

/// What a cell may receive: `CellValue`.
///
/// Narrower than what the engine accepts, and deliberately so: an
/// unconverted domain object never reaches a cell.
#[derive(Debug, Clone, PartialEq)]
pub enum CellValue {
    /// `None`: a styled empty cell.
    Empty,
    /// Text, written as text whatever its first character.
    Text(String),
    /// A boolean, which `openpyxl` writes as a boolean cell (Python's
    /// `bool` is an `int`, so `SheetWriter` takes it).
    Bool(bool),
    /// A whole number.
    Int(i64),
    /// A number; write money as a number with
    /// [`BR_CURRENCY_FORMAT`](super::BR_CURRENCY_FORMAT), never as text.
    Number(f64),
    /// A date.
    Date(NaiveDate),
    /// A date and time.
    DateTime(NaiveDateTime),
    /// A live formula.
    Formula(Formula),
}

impl From<&str> for CellValue {
    fn from(value: &str) -> Self {
        Self::Text(value.to_owned())
    }
}

impl From<String> for CellValue {
    fn from(value: String) -> Self {
        Self::Text(value)
    }
}

impl From<bool> for CellValue {
    fn from(value: bool) -> Self {
        Self::Bool(value)
    }
}

impl From<i64> for CellValue {
    fn from(value: i64) -> Self {
        Self::Int(value)
    }
}

impl From<i32> for CellValue {
    fn from(value: i32) -> Self {
        Self::Int(i64::from(value))
    }
}

impl From<f64> for CellValue {
    fn from(value: f64) -> Self {
        Self::Number(value)
    }
}

impl From<NaiveDate> for CellValue {
    fn from(value: NaiveDate) -> Self {
        Self::Date(value)
    }
}

impl From<NaiveDateTime> for CellValue {
    fn from(value: NaiveDateTime) -> Self {
        Self::DateTime(value)
    }
}

impl From<Formula> for CellValue {
    fn from(value: Formula) -> Self {
        Self::Formula(value)
    }
}

impl<T: Into<Self>> From<Option<T>> for CellValue {
    fn from(value: Option<T>) -> Self {
        value.map_or(Self::Empty, Into::into)
    }
}

/// Horizontal alignment of a column, with `openpyxl`'s values.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HorizontalAlignment {
    /// `general`.
    General,
    /// `left`.
    Left,
    /// `center`.
    Center,
    /// `right`.
    Right,
    /// `fill`.
    Fill,
    /// `justify`.
    Justify,
    /// `centerContinuous`.
    CenterContinuous,
    /// `distributed`.
    Distributed,
}

impl HorizontalAlignment {
    /// The value the file stores.
    #[must_use]
    pub const fn value(self) -> &'static str {
        match self {
            Self::General => "general",
            Self::Left => "left",
            Self::Center => "center",
            Self::Right => "right",
            Self::Fill => "fill",
            Self::Justify => "justify",
            Self::CenterContinuous => "centerContinuous",
            Self::Distributed => "distributed",
        }
    }

    const fn align(self) -> FormatAlign {
        match self {
            Self::General => FormatAlign::General,
            Self::Left => FormatAlign::Left,
            Self::Center => FormatAlign::Center,
            Self::Right => FormatAlign::Right,
            Self::Fill => FormatAlign::Fill,
            Self::Justify => FormatAlign::Justify,
            Self::CenterContinuous => FormatAlign::CenterAcross,
            Self::Distributed => FormatAlign::Distributed,
        }
    }
}

/// One column of the table: `Column`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Column {
    /// Header text.
    pub title: String,
    /// Width in the file's character units, `None` for the default. The
    /// file stores this exact value, as `openpyxl` does; Excel shows it
    /// about 0.7 narrower, its cell padding.
    pub width: Option<u16>,
    /// Number format of the column's body cells.
    pub number_format: Option<String>,
    /// Horizontal alignment of the body cells.
    pub horizontal: Option<HorizontalAlignment>,
    /// Wrap long text in the body cells.
    pub wrap: bool,
}

impl Column {
    /// A column titled `title`, every other setting default.
    #[must_use]
    pub fn new(title: impl Into<String>) -> Self {
        Self {
            title: title.into(),
            ..Self::default()
        }
    }
}

/// How [`SheetWriter::write_row`] paints a row: Python's keyword
/// arguments.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RowOptions {
    /// Per-cell number formats; where given (even `None`) they replace the
    /// column's, past their end the column's apply.
    pub formats: Option<Vec<Option<String>>>,
    /// Bold text.
    pub bold: bool,
    /// Fill colour.
    pub background: Option<String>,
    /// Draw the thin grid. Default `true`.
    pub border: bool,
}

impl Default for RowOptions {
    fn default() -> Self {
        Self {
            formats: None,
            bold: false,
            background: None,
            border: true,
        }
    }
}

/// Append rows to a worksheet with a cursor: `SheetWriter`.
///
/// Every method that writes returns the cursor after it, the next row to
/// write.
///
/// ```
/// use tempest_rust_sdk::spreadsheet::{
///     BR_CURRENCY_FORMAT, Column, HorizontalAlignment, SheetWriter, new_workbook,
///     workbook_to_bytes,
/// };
///
/// let mut workbook = new_workbook(&["Orçamento"]).unwrap();
/// let mut writer = SheetWriter::new(
///     workbook.worksheet_from_index(0).unwrap(),
///     vec![
///         Column { width: Some(48), wrap: true, ..Column::new("Item") },
///         Column { width: Some(12), horizontal: Some(HorizontalAlignment::Center), ..Column::new("Qtd.") },
///         Column { width: Some(18), number_format: Some(BR_CURRENCY_FORMAT.to_owned()), ..Column::new("Valor") },
///     ],
/// );
/// writer.title_block(&["PREFEITURA MUNICIPAL", "Pregão 1/2026"], None).unwrap();
/// writer.header_row(None).unwrap();
/// let next = writer.write_row(&["Serviço de instalação".into(), 2.into(), 2930.0.into()], &Default::default()).unwrap();
/// assert_eq!(next, 5);
/// writer.apply_widths().unwrap();
/// assert!(workbook_to_bytes(&mut workbook).unwrap().starts_with(b"PK"));
/// ```
pub struct SheetWriter<'a> {
    sheet: &'a mut Worksheet,
    /// The table's columns.
    pub columns: Vec<Column>,
    /// The theme.
    pub style: SheetStyle,
    /// The next row to write, from 1.
    pub row: u32,
}

impl fmt::Debug for SheetWriter<'_> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("SheetWriter")
            .field("columns", &self.columns)
            .field("style", &self.style)
            .field("row", &self.row)
            .finish_non_exhaustive()
    }
}

impl<'a> SheetWriter<'a> {
    /// A writer on `sheet` with the default theme, starting at row 1.
    #[must_use]
    pub fn new(sheet: &'a mut Worksheet, columns: Vec<Column>) -> Self {
        Self::with_style(sheet, columns, SheetStyle::default(), 1)
    }

    /// A writer with `style`, starting at `start_row` (from 1).
    #[must_use]
    pub fn with_style(
        sheet: &'a mut Worksheet,
        columns: Vec<Column>,
        style: SheetStyle,
        start_row: u32,
    ) -> Self {
        Self {
            sheet,
            columns,
            style,
            row: start_row,
        }
    }

    /// The table's width in columns, at least 1.
    #[must_use]
    pub fn column_count(&self) -> usize {
        self.columns.len().max(1)
    }

    /// One merged, centred, bold line per entry of `lines`, across `span`
    /// columns (the table's width by default).
    ///
    /// A one-column span is written without a merge: the engine refuses a
    /// single-cell merged range, which `openpyxl` records.
    ///
    /// # Errors
    ///
    /// The engine's [`XlsxError`].
    pub fn title_block(&mut self, lines: &[&str], span: Option<usize>) -> Result<u32, XlsxError> {
        let last: ColNum = column_number(span.unwrap_or_else(|| self.column_count()).max(1) - 1);
        let format: Format = self
            .font(true, self.style.title_size, None)
            .set_align(FormatAlign::Center)
            .set_align(FormatAlign::Top)
            .set_text_wrap();
        for text in lines {
            let row: RowNum = self.row_number();
            let text: String = clean(text);
            if last == 0 {
                self.sheet.write_string_with_format(row, 0, text, &format)?;
            } else {
                self.sheet.merge_range(row, 0, row, last, &text, &format)?;
            }
            self.row += 1;
        }
        Ok(self.row)
    }

    /// The column-header row: `titles`, or the columns' titles.
    ///
    /// # Errors
    ///
    /// The engine's [`XlsxError`].
    pub fn header_row(&mut self, titles: Option<&[&str]>) -> Result<u32, XlsxError> {
        let texts: Vec<String> = titles.map_or_else(
            || {
                self.columns
                    .iter()
                    .map(|column| column.title.clone())
                    .collect()
            },
            |titles| titles.iter().map(|title| (*title).to_owned()).collect(),
        );
        let format: Format = self.bordered(
            self.font(
                true,
                self.style.header_size,
                Some(&self.style.header_foreground),
            )
            .set_pattern(FormatPattern::Solid)
            .set_background_color(color(&self.style.header_background))
            .set_align(FormatAlign::Center)
            .set_align(FormatAlign::Top)
            .set_text_wrap(),
        );
        let row: RowNum = self.row_number();
        for (index, text) in texts.iter().enumerate() {
            self.sheet
                .write_string_with_format(row, column_number(index), clean(text), &format)?;
        }
        self.row += 1;
        Ok(self.row)
    }

    /// One body row.
    ///
    /// # Errors
    ///
    /// The engine's [`XlsxError`].
    pub fn write_row(
        &mut self,
        values: &[CellValue],
        options: &RowOptions,
    ) -> Result<u32, XlsxError> {
        let row: RowNum = self.row_number();
        for (index, value) in values.iter().enumerate() {
            let column: Option<&Column> = self.columns.get(index);
            let mut format: Format = self.font(options.bold, self.style.header_size, None);
            if let Some(background) = &options.background {
                format = format
                    .set_pattern(FormatPattern::Solid)
                    .set_background_color(color(background));
            }
            if options.border {
                format = self.bordered(format);
            }
            let number_format: Option<&str> = match &options.formats {
                Some(formats) if index < formats.len() => formats[index].as_deref(),
                _ => column.and_then(|column| column.number_format.as_deref()),
            };
            let number_format: Option<&str> = number_format.or(match value {
                CellValue::Date(_) => Some(DEFAULT_DATE_FORMAT),
                CellValue::DateTime(_) => Some(DEFAULT_DATETIME_FORMAT),
                _ => None,
            });
            if let Some(number_format) = number_format {
                format = format.set_num_format(number_format);
            }
            if let Some(column) = column.filter(|column| column.horizontal.is_some() || column.wrap)
            {
                if let Some(horizontal) = column.horizontal {
                    format = format.set_align(horizontal.align());
                }
                format = format.set_align(FormatAlign::Top);
                if column.wrap {
                    format = format.set_text_wrap();
                }
            }
            self.put(row, column_number(index), value, &format)?;
        }
        self.row += 1;
        Ok(self.row)
    }

    /// A bold row on the theme's group fill: a subheading inside the table.
    ///
    /// # Errors
    ///
    /// The engine's [`XlsxError`].
    pub fn group_row(&mut self, values: &[CellValue]) -> Result<u32, XlsxError> {
        let options: RowOptions = RowOptions {
            bold: true,
            background: Some(self.style.group_background.clone()),
            ..RowOptions::default()
        };
        self.write_row(values, &options)
    }

    /// A bold row on the theme's total fill.
    ///
    /// # Errors
    ///
    /// The engine's [`XlsxError`].
    pub fn total_row(&mut self, values: &[CellValue]) -> Result<u32, XlsxError> {
        let options: RowOptions = RowOptions {
            bold: true,
            background: Some(self.style.total_background.clone()),
            ..RowOptions::default()
        };
        self.write_row(values, &options)
    }

    /// Skip `count` rows.
    pub const fn blank_rows(&mut self, count: u32) -> u32 {
        self.row += count;
        self.row
    }

    /// Set every column that has a width.
    ///
    /// # Errors
    ///
    /// The engine's [`XlsxError`].
    pub fn apply_widths(&mut self) -> Result<(), XlsxError> {
        for (index, column) in self.columns.iter().enumerate() {
            if let Some(width) = column.width {
                self.sheet
                    .set_column_width_pixels(column_number(index), u32::from(width) * 7)?;
            }
        }
        Ok(())
    }

    /// Freeze every row above `row` (the cursor by default), so the header
    /// stays on screen while scrolling. Row 1 freezes nothing.
    ///
    /// # Errors
    ///
    /// The engine's [`XlsxError`].
    pub fn freeze_below(&mut self, row: Option<u32>) -> Result<(), XlsxError> {
        let row: u32 = row.unwrap_or(self.row);
        if row > 1 {
            self.sheet.set_freeze_panes(row - 1, 0)?;
        }
        Ok(())
    }

    fn row_number(&self) -> RowNum {
        self.row.saturating_sub(1)
    }

    fn put(
        &mut self,
        row: RowNum,
        column: ColNum,
        value: &CellValue,
        format: &Format,
    ) -> Result<(), XlsxError> {
        match value {
            CellValue::Empty => self.sheet.write_blank(row, column, format)?,
            CellValue::Text(text) => {
                self.sheet
                    .write_string_with_format(row, column, clean(text), format)?
            }
            CellValue::Bool(flag) => self
                .sheet
                .write_boolean_with_format(row, column, *flag, format)?,
            CellValue::Int(number) => {
                #[allow(clippy::cast_precision_loss)]
                let number: f64 = *number as f64;
                self.sheet
                    .write_number_with_format(row, column, number, format)?
            }
            CellValue::Number(number) => self
                .sheet
                .write_number_with_format(row, column, *number, format)?,
            CellValue::Date(date) => self
                .sheet
                .write_date_with_format(row, column, date, format)?,
            CellValue::DateTime(moment) => self
                .sheet
                .write_datetime_with_format(row, column, moment, format)?,
            CellValue::Formula(formula) => {
                self.sheet
                    .write_formula_with_format(row, column, formula.expression(), format)?
            }
        };
        Ok(())
    }

    fn font(&self, bold: bool, size: u16, foreground: Option<&str>) -> Format {
        let mut format: Format = Format::new().set_font_size(size);
        if bold {
            format = format.set_bold();
        }
        if let Some(foreground) = foreground {
            format = format.set_font_color(color(foreground));
        }
        if let Some(name) = &self.style.font_name {
            format = format.set_font_name(name);
        }
        format
    }

    fn bordered(&self, format: Format) -> Format {
        format
            .set_border(FormatBorder::Thin)
            .set_border_color(color(&self.style.border_color))
    }
}

/// `value` without the control characters the file format cannot hold,
/// which `openpyxl` drops (`ILLEGAL_CHARACTERS_RE`).
fn clean(value: &str) -> String {
    value
        .chars()
        .filter(|character| {
            !matches!(character, '\u{0}'..='\u{8}' | '\u{b}'..='\u{c}' | '\u{e}'..='\u{1f}')
        })
        .collect()
}

/// A hex colour (`RRGGBB` or `AARRGGBB`): its last six digits.
fn color(hex: &str) -> Color {
    let digits: &str = hex.get(hex.len().saturating_sub(6)..).unwrap_or(hex);
    Color::RGB(u32::from_str_radix(digits, 16).unwrap_or(0))
}

fn column_number(index: usize) -> ColNum {
    ColNum::try_from(index).unwrap_or(ColNum::MAX)
}

/// A workbook with one sheet per title, in order; with no titles, one
/// sheet named [`DEFAULT_SHEET_TITLE`].
///
/// # Errors
///
/// The engine's [`XlsxError`] for an invalid or repeated title.
pub fn new_workbook(titles: &[&str]) -> Result<Workbook, XlsxError> {
    let mut workbook: Workbook = Workbook::new();
    if titles.is_empty() {
        workbook.add_worksheet().set_name(DEFAULT_SHEET_TITLE)?;
    }
    for title in titles {
        workbook.add_worksheet().set_name(*title)?;
    }
    Ok(workbook)
}

/// The `.xlsx` bytes of `workbook`.
///
/// # Errors
///
/// The engine's [`XlsxError`].
pub fn workbook_to_bytes(workbook: &mut Workbook) -> Result<Vec<u8>, XlsxError> {
    workbook.save_to_buffer()
}
