//! Opaque pagination cursors: URL-safe base64 of a compact JSON object.

use std::fmt::{self, Write};

use serde_json::{Map, Value};

/// The standard base64 alphabet; the URL-safe one swaps `+/` for `-_`.
const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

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

/// Compact JSON with every non-ASCII character escaped, as Python's
/// `json.dumps(..., separators=(",", ":"))` writes it.
fn to_ascii_json(payload: &Map<String, Value>) -> String {
    let compact: String = serde_json::to_string(payload).unwrap_or_else(|_| "{}".to_owned());
    let mut escaped: String = String::with_capacity(compact.len());
    for character in compact.chars() {
        if character.is_ascii() {
            escaped.push(character);
        } else {
            let mut units: [u16; 2] = [0; 2];
            for unit in character.encode_utf16(&mut units) {
                let _ = write!(escaped, "\\u{unit:04x}");
            }
        }
    }
    escaped
}

/// URL-safe base64 without padding.
fn encode_base64(bytes: &[u8]) -> String {
    let mut encoded: String = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let block: u32 = chunk.iter().enumerate().fold(0, |acc, (index, byte)| {
            acc | (u32::from(*byte) << (16 - 8 * index))
        });
        for position in 0..=chunk.len() {
            let sextet: usize = ((block >> (18 - 6 * position)) & 0x3f) as usize;
            let symbol: char = match ALPHABET[sextet] {
                b'+' => '-',
                b'/' => '_',
                other => char::from(other),
            };
            encoded.push(symbol);
        }
    }
    encoded
}

/// Decode base64 as `CPython`'s non-strict `binascii.a2b_base64` does.
///
/// Characters outside the alphabet are skipped, enough `=` after two or
/// three data characters ends the input, and a dangling data group fails.
fn decode_base64_lenient(text: &[u8]) -> Option<Vec<u8>> {
    let mut decoded: Vec<u8> = Vec::with_capacity(text.len() / 4 * 3);
    let mut quad_position: u8 = 0;
    let mut pads: u8 = 0;
    let mut left: u8 = 0;
    for &symbol in text {
        if symbol == b'=' {
            if quad_position >= 2 {
                pads += 1;
                if quad_position + pads >= 4 {
                    return Some(decoded);
                }
            }
            continue;
        }
        let Some(value) = ALPHABET.iter().position(|candidate| *candidate == symbol) else {
            continue;
        };
        let value: u8 = u8::try_from(value).unwrap_or(0);
        pads = 0;
        match quad_position {
            0 => left = value,
            1 => {
                decoded.push((left << 2) | (value >> 4));
                left = value & 0x0f;
            }
            2 => {
                decoded.push((left << 4) | (value >> 2));
                left = value & 0x03;
            }
            _ => decoded.push((left << 6) | value),
        }
        quad_position = (quad_position + 1) & 3;
    }
    (quad_position == 0).then_some(decoded)
}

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
