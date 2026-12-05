//! Opaque pagination cursors: URL-safe base64 of a compact JSON object.

use std::fmt;

use serde_json::{Map, Value};

use crate::encoding::{decode_base64_lenient, encode_base64, to_ascii_json};

/// Why a cursor could not be decoded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InvalidCursorError {
    /// Not base64 or not JSON. Displays as Python's `Invalid cursor`.
    Cursor,
    /// Valid JSON that is not an object. Displays as Python's
    /// `Invalid cursor payload`.
    Payload,
}

impl fmt::Display for InvalidCursorError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::Cursor => "Invalid cursor",
            Self::Payload => "Invalid cursor payload",
        })
    }
}

impl std::error::Error for InvalidCursorError {}

/// Encode a cursor payload as an opaque URL-safe string.
///
/// The same bytes as Python's `encode_cursor`. Python stringifies values
/// JSON cannot hold (`default=str`); here the payload is already JSON, so
/// convert a datetime with the format you want to read back.
///
/// ```
/// use serde_json::json;
/// use tempest_rust_sdk::{decode_cursor, encode_cursor};
///
/// let payload = json!({"id": "123", "value": 1737});
/// let cursor = encode_cursor(payload.as_object().unwrap());
/// assert_eq!(cursor, "eyJpZCI6IjEyMyIsInZhbHVlIjoxNzM3fQ");
/// assert_eq!(&decode_cursor(&cursor).unwrap(), payload.as_object().unwrap());
/// ```
#[must_use]
pub fn encode_cursor(payload: &Map<String, Value>) -> String {
    encode_base64(to_ascii_json(payload).as_bytes())
}

/// Decode a cursor produced by [`encode_cursor`].
///
/// # Errors
///
/// [`InvalidCursorError::Cursor`] when the text is not base64 of JSON,
/// [`InvalidCursorError::Payload`] when the JSON is not an object.
pub fn decode_cursor(cursor: &str) -> Result<Map<String, Value>, InvalidCursorError> {
    if !cursor.is_ascii() {
        return Err(InvalidCursorError::Cursor);
    }
    let padding: usize = (4 - cursor.len() % 4) % 4;
    let standard: Vec<u8> = cursor
        .bytes()
        .map(|byte| match byte {
            b'-' => b'+',
            b'_' => b'/',
            other => other,
        })
        .chain(std::iter::repeat_n(b'=', padding))
        .collect();
    let raw: Vec<u8> = decode_base64_lenient(&standard).ok_or(InvalidCursorError::Cursor)?;
    match serde_json::from_slice::<Value>(&raw) {
        Ok(Value::Object(payload)) => Ok(payload),
        Ok(_) => Err(InvalidCursorError::Payload),
        Err(_) => Err(InvalidCursorError::Cursor),
    }
}
