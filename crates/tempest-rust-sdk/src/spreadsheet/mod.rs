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
//!   rows instead of tracking `(row, column)` pairs.
//!
//! The writer needs the `spreadsheet` feature (`rust_xlsxwriter`); the
//! formats and the theme are in every build.

mod formats;
mod styles;
#[cfg(feature = "spreadsheet")]
mod writer;

pub use formats::{
    BR_CURRENCY_FORMAT, BR_CURRENCY_FORMAT_NO_SYMBOL, BR_DATE_FORMAT, BR_DATETIME_FORMAT,
    BR_INTEGER_FORMAT, BR_PERCENT_FORMAT, BR_QUANTITY_FORMAT, TEXT_FORMAT,
};
#[cfg(feature = "spreadsheet")]
pub use rust_xlsxwriter::{Workbook, Worksheet, XlsxError};
pub use styles::SheetStyle;
#[cfg(feature = "spreadsheet")]
pub use writer::{
    CellValue, Column, DEFAULT_DATE_FORMAT, DEFAULT_DATETIME_FORMAT, DEFAULT_SHEET_TITLE, Formula,
    FormulaError, HorizontalAlignment, RowOptions, SheetWriter, new_workbook, workbook_to_bytes,
};
