//! Contract tests: `read_xlsx`, `read_xlsx_sheets` and `read_xlsx_as`
//! read the same workbooks as the Python SDK, with the same rows and the
//! same errors.
//!
//! `tests/fixtures/spreadsheet_reader.json` is recorded by
//! `scripts/python_spreadsheet_reader_fixtures.py`: hand-built workbooks
//! (base64) and each call with its rows or its error. Cells are encoded as
//! there: a type tag and the value, floats and durations as Python's
//! `repr()`, so `30.0` and `30` stay apart.
#![cfg(feature = "spreadsheet")]

use std::path::PathBuf;
use std::sync::Arc;

use serde::Serialize;
use serde_json::{Value, json};
use tempest_rust_sdk::Schema;
use tempest_rust_sdk::exceptions::AppError;
use tempest_rust_sdk::spreadsheet::{
    SheetRef, SpreadsheetReadError, XlsxLimits, XlsxRow, XlsxSource, read_xlsx, read_xlsx_as,
    read_xlsx_as_async, read_xlsx_async, read_xlsx_sheets, read_xlsx_sheets_async,
};
use tokio::sync::Semaphore;

mod spreadsheet_support;

use spreadsheet_support::{base64, error_of, limits_of, rows_of};

const FIXTURES: &str = include_str!("fixtures/spreadsheet_reader.json");

/// The row schema; `Sale` of the recorder.
#[derive(Debug, Serialize, Schema)]
struct Sale {
    produto: String,
    total: f64,
    #[schema(default = 0)]
    quantidade: i64,
}

fn sheet_of(call: &Value) -> SheetRef {
    match call.get("sheet") {
        None => SheetRef::default(),
        Some(Value::String(name)) => SheetRef::from(name.as_str()),
        Some(index) => SheetRef::from(index.as_i64().unwrap()),
    }
}

fn outcome(call: &Value, source: &XlsxSource) -> Value {
    let limits: XlsxLimits = limits_of(call);
    let result: Result<Value, SpreadsheetReadError> = match call["call"].as_str().unwrap() {
        "read_xlsx" => read_xlsx(source, sheet_of(call), &limits).map(|rows| {
            if call.get("summary").is_some() {
                json!({"count": rows.len(), "rows": rows_of(&rows[..2])})
            } else {
                json!({"rows": rows_of(&rows)})
            }
        }),
        "read_xlsx_sheets" => read_xlsx_sheets(source, &limits).map(|sheets| {
            let sheets: Vec<Value> = sheets
                .iter()
                .map(|(title, rows)| json!([title, rows_of(rows)]))
                .collect();
            json!({"sheets": sheets})
        }),
        "read_xlsx_as" => {
            let omit_blank: bool = call
                .get("omit_blank")
                .and_then(Value::as_bool)
                .unwrap_or(true);
            read_xlsx_as::<Sale>(source, sheet_of(call), omit_blank, &limits)
                .map(|models| json!({"models": models}))
        }
        other => panic!("unknown call {other}"),
    };
    result.unwrap_or_else(error_of)
}

fn fixtures() -> Value {
    serde_json::from_str(FIXTURES).unwrap()
}

fn source(fixtures: &Value, name: &str) -> XlsxSource {
    XlsxSource::Bytes(base64(fixtures["workbooks"][name].as_str().unwrap()))
}

const OUTCOME_KEYS: [&str; 6] = ["rows", "count", "sheets", "models", "error", "value_error"];

#[test]
fn every_call_matches_python() {
    let fixtures: Value = fixtures();
    let mut checked: usize = 0;
    for call in fixtures["calls"].as_array().unwrap() {
        let source: XlsxSource = source(&fixtures, call["workbook"].as_str().unwrap());
        let expected: Value = OUTCOME_KEYS
            .iter()
            .filter_map(|key| {
                call.get(*key)
                    .map(|value| ((*key).to_owned(), value.clone()))
            })
            .collect::<serde_json::Map<String, Value>>()
            .into();
        assert!(
            expected
                .as_object()
                .is_some_and(|outcome| !outcome.is_empty())
        );
        assert_eq!(outcome(call, &source), expected, "call {call:?}");
        checked += 1;
    }
    assert_eq!(checked, fixtures["calls"].as_array().unwrap().len());
    assert!(checked > 20);
}

#[test]
fn a_path_reads_as_its_bytes() {
    let fixtures: Value = fixtures();
    let XlsxSource::Bytes(bytes) = source(&fixtures, "types") else {
        unreachable!()
    };
    let path: PathBuf =
        std::env::temp_dir().join(format!("tempest-reader-{}.xlsx", std::process::id()));
    std::fs::write(&path, &bytes).unwrap();
    let from_path: Vec<XlsxRow> =
        read_xlsx(&XlsxSource::Path(path.clone()), 0, &XlsxLimits::default()).unwrap();
    std::fs::remove_file(&path).unwrap();
    let from_bytes: Vec<XlsxRow> =
        read_xlsx(&XlsxSource::Bytes(bytes), 0, &XlsxLimits::default()).unwrap();
    assert_eq!(from_path, from_bytes);
    let missing: SpreadsheetReadError =
        read_xlsx(&XlsxSource::Path(path), 0, &XlsxLimits::default()).unwrap_err();
    assert!(matches!(missing, SpreadsheetReadError::Io(_)));
}

#[tokio::test]
async fn the_async_readers_match_the_sync_ones() {
    let fixtures: Value = fixtures();
    let limits: XlsxLimits = XlsxLimits::default();
    let multi: XlsxSource = source(&fixtures, "multi");
    let sales: XlsxSource = source(&fixtures, "sales");
    assert_eq!(
        read_xlsx_async(multi.clone(), "Resumo", limits, None)
            .await
            .unwrap(),
        read_xlsx(&multi, "Resumo", &limits).unwrap()
    );
    let semaphore: Arc<Semaphore> = Arc::new(Semaphore::new(1));
    assert_eq!(
        read_xlsx_sheets_async(multi.clone(), limits, Some(Arc::clone(&semaphore)))
            .await
            .unwrap(),
        read_xlsx_sheets(&multi, &limits).unwrap()
    );
    let models: Vec<Sale> = read_xlsx_as_async(sales.clone(), 0, true, limits, Some(semaphore))
        .await
        .unwrap();
    assert_eq!(
        serde_json::to_value(models).unwrap(),
        json!([
            {"produto": "Café", "total": 12.5, "quantidade": 2},
            {"produto": "Pão", "total": 3.0, "quantidade": 0},
        ])
    );
    let error: AppError = read_xlsx_async(sales, 9, limits, None)
        .await
        .unwrap_err()
        .into();
    assert_eq!(error.code, "SPREADSHEET_SHEET_NOT_FOUND");
}
