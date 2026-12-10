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
    "The source is not an ``.xlsx`` workbook."
);

generic_exception!(
    /// 422: the workbook has no sheet with the asked name or position.
    ///
    /// `details.available` lists the sheets the workbook does have.
    SheetNotFoundError,
    422,
    "SPREADSHEET_SHEET_NOT_FOUND",
    "The spreadsheet has no such sheet.",
    "The workbook has no tab with the requested name or index."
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
    "One row of a workbook tab did not validate against the target model."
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
    "The workbook is past one of the limits the readers enforce."
);

generic_exception!(
    /// 502: the Google Sheets export did not answer with the document.
    ///
    /// A non-2xx status, or a 2xx with another content type (the sign-in
    /// page of a sheet not shared as "Anyone with the link"), or an
    /// `.xlsx` export that is not a workbook. `details` carries the export
    /// URL and what came back.
    GoogleSheetAccessError,
    502,
    "GOOGLE_SHEET_UNAVAILABLE",
    "The Google Sheet could not be downloaded. Check the link and share the sheet as 'Anyone with the link'.",
    "The export URL did not answer with the requested document."
);

generic_exception!(
    /// 422: a row of a Google Sheet failed the schema of
    /// `read_google_sheet_as`.
    ///
    /// `details` names the row (as the sheet numbers it) and the
    /// validation errors. Python's subclass of `SpreadsheetRowError`.
    GoogleSheetRowError,
    422,
    "GOOGLE_SHEET_ROW_INVALID",
    "A row of the Google Sheet failed validation.",
    "One row of the sheet did not validate against the target model."
);
