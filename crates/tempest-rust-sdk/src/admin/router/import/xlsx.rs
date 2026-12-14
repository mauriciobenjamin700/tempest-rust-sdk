//! The `.xlsx` side of the import: Python's `xlsx_to_csv`, `_convert`,
//! `_cell_text` and `XlsxUncachedFormulaError` from
//! `tempest_fastapi_sdk.admin.spreadsheet_io`.
//!
//! The first tab is read with [`read_xlsx`] under the import's own limits
//! and written back as the CSV text the two-step import already
//! validates, previews and signs, so a workbook goes through exactly the
//! rules a CSV does.

use crate::admin::csv_import::ADMIN_IMPORT_MAX_BYTES;
use crate::exceptions::AppError;
use crate::spreadsheet::{
    SpreadsheetReadError, XlsxCellValue, XlsxLimits, XlsxRow, XlsxSource, guarded, read_xlsx,
    uncached_formulas,
};

use super::super::export::csv_row;

/// Data rows an `.xlsx` import may hold (32 768 with the 512 KiB cap):
/// Python's `ADMIN_XLSX_IMPORT_MAX_ROWS`. It assumes a data row of at
/// least 16 bytes of CSV, so the CSV the sheet becomes fits the signed
/// payload.
pub(super) const ADMIN_XLSX_IMPORT_MAX_ROWS: usize = ADMIN_IMPORT_MAX_BYTES / 16;

/// Bytes the workbook's parts may decompress to on import (16 MiB):
/// Python's `ADMIN_XLSX_IMPORT_MAX_UNCOMPRESSED_BYTES`.
pub(super) const ADMIN_XLSX_IMPORT_MAX_UNCOMPRESSED_BYTES: usize = 32 * ADMIN_IMPORT_MAX_BYTES;

/// Cells named in the formula refusal: Python's `_FORMULA_CELLS_SHOWN`.
pub(super) const FORMULA_CELLS_SHOWN: usize = 5;

/// The code of `SpreadsheetTooLargeError`.
const TOO_LARGE_CODE: &str = "SPREADSHEET_TOO_LARGE";

/// Why a workbook was not turned into CSV.
pub(super) enum XlsxRefusal {
    /// Python's `XlsxUncachedFormulaError`: formula cells, in sheet order
    /// (`B2`), that store no calculated value.
    UncachedFormula(Vec<String>),
    /// A reader limit was passed: Python's `SpreadsheetTooLargeError`.
    TooLarge,
    /// Not an `.xlsx`: any other application error of the reader.
    Unreadable,
    /// Not the client's fault: a `500`, as an unhandled Python exception.
    Internal(AppError),
}

/// What the blocking job found.
enum Converted {
    Csv(String),
    Formulas(Vec<String>),
}

/// Python's `_cell_text`: one cell as the text a CSV cell would hold.
/// Empty is `""`, a boolean `true` / `false`, a date or time ISO 8601, a
/// whole float without its `.0`, anything else its Python `str()`.
fn cell_text(value: &XlsxCellValue) -> String {
    match value {
        XlsxCellValue::Empty => String::new(),
        XlsxCellValue::Bool(flag) => if *flag { "true" } else { "false" }.to_owned(),
        XlsxCellValue::DateTime(_) => value.to_json().as_str().unwrap_or_default().to_owned(),
        XlsxCellValue::Float(number) if number.is_finite() && number.fract() == 0.0 => {
            if *number == 0.0 {
                "0".to_owned()
            } else {
                format!("{number:.0}")
            }
        }
        other => other.to_string(),
    }
}

/// Python's `_convert`: read the first tab, refuse uncached formulas and
/// write the CSV text, header first; `""` when the tab has no data row.
fn convert(raw: &[u8]) -> Result<Converted, SpreadsheetReadError> {
    let limits = XlsxLimits {
        max_rows: Some(ADMIN_XLSX_IMPORT_MAX_ROWS),
        max_uncompressed_bytes: Some(ADMIN_XLSX_IMPORT_MAX_UNCOMPRESSED_BYTES as u64),
        ..XlsxLimits::default()
    };
    let records: Vec<XlsxRow> = read_xlsx(&XlsxSource::Bytes(raw.to_vec()), 0, &limits)?;
    let uncached: Vec<String> = uncached_formulas(raw)?;
    if !uncached.is_empty() {
        return Ok(Converted::Formulas(uncached));
    }
    let Some(first) = records.first() else {
        return Ok(Converted::Csv(String::new()));
    };
    let header: Vec<String> = first.keys().cloned().collect();
    let mut out: String = String::new();
    csv_row(&mut out, &header);
    for record in &records {
        let cells: Vec<String> = header
            .iter()
            .map(|name| record.get(name).map(cell_text).unwrap_or_default())
            .collect();
        csv_row(&mut out, &cells);
    }
    Ok(Converted::Csv(out))
}

/// Python's `xlsx_to_csv`: the conversion on the blocking pool, behind
/// the readers' shared semaphore.
pub(super) async fn xlsx_to_csv(raw: Vec<u8>) -> Result<String, XlsxRefusal> {
    match guarded(None, move || convert(&raw)).await {
        Ok(Converted::Csv(text)) => Ok(text),
        Ok(Converted::Formulas(cells)) => Err(XlsxRefusal::UncachedFormula(cells)),
        Err(SpreadsheetReadError::App(error)) if error.code == TOO_LARGE_CODE => {
            Err(XlsxRefusal::TooLarge)
        }
        Err(SpreadsheetReadError::App(_)) => Err(XlsxRefusal::Unreadable),
        Err(other) => Err(XlsxRefusal::Internal(AppError::from(other))),
    }
}

#[cfg(test)]
mod tests {
    use chrono::NaiveDate;

    use super::*;

    #[test]
    fn cells_read_as_python_writes_them() {
        let moment = NaiveDate::from_ymd_opt(2026, 1, 15)
            .and_then(|date| date.and_hms_opt(0, 0, 0))
            .expect("date");
        assert_eq!(cell_text(&XlsxCellValue::Empty), "");
        assert_eq!(cell_text(&XlsxCellValue::Bool(true)), "true");
        assert_eq!(cell_text(&XlsxCellValue::Float(3.0)), "3");
        assert_eq!(cell_text(&XlsxCellValue::Float(-0.0)), "0");
        assert_eq!(
            cell_text(&XlsxCellValue::Float(1e20)),
            "100000000000000000000"
        );
        assert_eq!(cell_text(&XlsxCellValue::Float(2.5)), "2.5");
        assert_eq!(
            cell_text(&XlsxCellValue::DateTime(moment)),
            "2026-01-15T00:00:00"
        );
    }
}
