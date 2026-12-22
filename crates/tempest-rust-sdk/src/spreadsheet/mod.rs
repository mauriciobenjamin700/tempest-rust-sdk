//! Spreadsheet generation: `.xlsx` documents a recipient can work with.
//! The port of `tempest_fastapi_sdk.spreadsheet`.
//!
//! A PDF is what you send when the numbers are final; a spreadsheet is
//! what you send when the recipient has to sort, filter, re-total or audit
//! them: a budget, a price table, a reconciliation, an export.
//!
//! - number formats pinned to pt-BR by the `[$-416]` language code
//!   ([`BR_CURRENCY_FORMAT`] and friends), so the file renders the same on
//!   an en-US or de-DE machine;
//! - the theme as plain data ([`SheetStyle`]);
//! - [`SheetWriter`], a row cursor with column specs, so callers append
//!   rows instead of tracking `(row, column)` pairs;
//! - [`read_xlsx`] and friends, the inverse: a tab as rows keyed by its
//!   header, bounded against ZIP bombs, optionally parsed into a schema;
//! - [`read_google_sheet`] and friends: a Google Sheet shared by link, as
//!   CSV or as `.xlsx`, through a [`SheetExportClient`] (`reqwest::Client`
//!   with the `http` feature).
//!
//! The writer and the readers need the `spreadsheet` feature; the formats
//! and the theme are in every build.

#[cfg(feature = "spreadsheet")]
mod cells;
#[cfg(any(feature = "spreadsheet", all(feature = "geo", feature = "http")))]
pub(crate) mod csv;
mod formats;
#[cfg(feature = "spreadsheet")]
mod google;
#[cfg(feature = "spreadsheet")]
mod reader;
mod styles;
#[cfg(feature = "spreadsheet")]
mod workbook;
#[cfg(feature = "spreadsheet")]
mod writer;

#[cfg(feature = "spreadsheet")]
pub use cells::{DATE_OVERFLOW_TEXT, XlsxCellValue};
#[cfg(feature = "spreadsheet")]
pub use csv::{CSV_FIELD_SIZE_LIMIT, CsvError, read_records as read_csv_records};
pub use formats::{
    BR_CURRENCY_FORMAT, BR_CURRENCY_FORMAT_NO_SYMBOL, BR_DATE_FORMAT, BR_DATETIME_FORMAT,
    BR_INTEGER_FORMAT, BR_PERCENT_FORMAT, BR_QUANTITY_FORMAT, TEXT_FORMAT,
};
#[cfg(feature = "spreadsheet")]
pub use google::{
    DEFAULT_GOOGLE_CSV_MAX_DOWNLOAD_BYTES, DEFAULT_GOOGLE_SHEET_MAX_DOWNLOAD_BYTES, ExportFuture,
    GoogleCsvLimits, GoogleExportFormat, GoogleSheetRow, SheetExportClient, SheetExportResponse,
    XLSX_MEDIA_TYPE, download_google_sheet_xlsx, google_sheet_export_url, read_google_sheet,
    read_google_sheet_as, read_google_sheet_xlsx,
};
#[cfg(feature = "spreadsheet")]
pub use reader::{
    DEFAULT_MAX_CONCURRENT_XLSX_READS, DEFAULT_XLSX_MAX_COMPRESSION_RATIO, DEFAULT_XLSX_MAX_ROWS,
    DEFAULT_XLSX_MAX_UNCOMPRESSED_BYTES, SheetRef, SpreadsheetReadError, XlsxLimits, XlsxRow,
    XlsxSource, read_xlsx, read_xlsx_as, read_xlsx_as_async, read_xlsx_async, read_xlsx_sheets,
    read_xlsx_sheets_async,
};
#[cfg(all(feature = "spreadsheet", feature = "admin"))]
pub(crate) use reader::{guarded, uncached_formulas};
#[cfg(feature = "spreadsheet")]
pub use rust_xlsxwriter::{Workbook, Worksheet, XlsxError};
pub use styles::SheetStyle;
#[cfg(feature = "spreadsheet")]
pub use writer::{
    CellValue, Column, DEFAULT_DATE_FORMAT, DEFAULT_DATETIME_FORMAT, DEFAULT_SHEET_TITLE, Formula,
    FormulaError, HorizontalAlignment, RowOptions, SheetWriter, new_workbook, workbook_to_bytes,
};
