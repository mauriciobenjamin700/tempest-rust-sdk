//! The errors of reading a spreadsheet: the exceptions of Python's
//! `spreadsheet.reader`.

use super::http::generic_exception;
use crate::exceptions::{AppException, Details, MessageParams};

generic_exception!(
    /// 422: the file is not a valid `.xlsx`.
    ///
    /// Not a ZIP, or a ZIP without the workbook parts. `details.reason`
    /// carries the engine's description.
    InvalidSpreadsheetError,
    422,
    "SPREADSHEET_INVALID",
    "The file is not a valid .xlsx spreadsheet.",
    "Raised when the file is not a valid ``.xlsx`` spreadsheet."
);

generic_exception!(
    /// 422: the workbook has no sheet with the asked name or position.
    ///
    /// `details.available` lists the sheets the workbook does have.
    SheetNotFoundError,
    422,
    "SPREADSHEET_SHEET_NOT_FOUND",
    "The spreadsheet has no such sheet.",
    "Raised when the workbook has no such sheet."
);

generic_exception!(
    /// 422: a row failed the schema of `read_xlsx_as`.
    ///
    /// `details` names the row (as the sheet numbers it), the sheet and
    /// the validation errors.
    SpreadsheetRowError,
    422,
    "SPREADSHEET_ROW_INVALID",
    "A row of the spreadsheet failed validation.",
    "Raised when a row of the spreadsheet fails validation."
);

generic_exception!(
    /// 413: the workbook exceeds a reading limit.
    ///
    /// `details.limit` says which: `rows`, `uncompressed_bytes` or
    /// `compression_ratio`; `max` and `actual` give the numbers.
    SpreadsheetTooLargeError,
    413,
    "SPREADSHEET_TOO_LARGE",
    "The spreadsheet is too large to read.",
    "Raised when the spreadsheet exceeds a reading limit."
);
