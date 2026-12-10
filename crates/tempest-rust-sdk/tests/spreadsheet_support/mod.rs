//! What the spreadsheet contract tests share: the fixtures' base64, the
//! cell encoding of the recorders, the error as the recorders write it,
//! and the `.xlsx` limits of a call.

#![allow(dead_code)]

use serde_json::{Value, json};
use tempest_rust_sdk::exceptions::AppError;
use tempest_rust_sdk::spreadsheet::{SpreadsheetReadError, XlsxCellValue, XlsxLimits, XlsxRow};

pub fn base64(text: &str) -> Vec<u8> {
    const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut bytes: Vec<u8> = Vec::new();
    let mut buffer: u32 = 0;
    let mut bits: u32 = 0;
    for character in text.bytes().filter(|byte| *byte != b'=') {
        let value: u32 = u32::try_from(
            ALPHABET
                .iter()
                .position(|letter| *letter == character)
                .unwrap(),
        )
        .unwrap();
        buffer = (buffer << 6) | value;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            bytes.push(u8::try_from(buffer >> bits).unwrap());
            buffer &= (1 << bits) - 1;
        }
    }
    bytes
}

pub fn encode(value: &XlsxCellValue) -> Value {
    match value {
        XlsxCellValue::Empty => json!({"t": "empty", "v": null}),
        XlsxCellValue::Bool(flag) => json!({"t": "bool", "v": flag}),
        XlsxCellValue::Int(number) => json!({"t": "int", "v": number}),
        XlsxCellValue::Float(_) => json!({"t": "float", "v": value.to_string()}),
        XlsxCellValue::Text(text) => json!({"t": "text", "v": text}),
        XlsxCellValue::DateTime(_) => json!({"t": "datetime", "v": value.to_json()}),
        XlsxCellValue::Time(_) => json!({"t": "time", "v": value.to_json()}),
        XlsxCellValue::Duration(_) => {
            let seconds: f64 = value.to_json().as_f64().unwrap();
            json!({"t": "duration", "v": XlsxCellValue::Float(seconds).to_string()})
        }
    }
}

pub fn rows_of(rows: &[XlsxRow]) -> Value {
    rows.iter()
        .map(|row| {
            row.iter()
                .map(|(key, value)| json!([key, encode(value)]))
                .collect::<Vec<Value>>()
        })
        .collect()
}

pub fn error_of(error: SpreadsheetReadError) -> Value {
    let error: AppError = match error {
        SpreadsheetReadError::Invalid(message) => return json!({"value_error": message}),
        SpreadsheetReadError::Io(error) => panic!("unexpected I/O error: {error}"),
        SpreadsheetReadError::App(error) => error,
    };
    let mut details: Value = Value::Object(error.details.clone());
    if let Some(reason) = details.get_mut("reason") {
        *reason = json!("<reason>");
    }
    json!({
        "error": {
            "status": error.status_code,
            "code": error.code,
            "message": error.message,
            "details": details,
            "message_params": error.message_params,
        }
    })
}

pub fn limits_of(call: &Value) -> XlsxLimits {
    let mut limits: XlsxLimits = XlsxLimits::default();
    if let Some(value) = call.get("max_rows") {
        limits.max_rows = value.as_u64().map(|rows| usize::try_from(rows).unwrap());
    }
    if let Some(value) = call.get("max_uncompressed_bytes") {
        limits.max_uncompressed_bytes = value.as_u64();
    }
    if let Some(value) = call.get("max_compression_ratio") {
        limits.max_compression_ratio = value.as_f64();
    }
    limits
}
