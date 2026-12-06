//! URL-safe base64 and Python's ASCII-only compact JSON, shared by the
//! cursors and the JWTs.

use std::fmt::Write;

use serde_json::{Map, Value};

/// The standard base64 alphabet; the URL-safe one swaps `+/` for `-_`.
const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// Compact JSON with every non-ASCII character escaped, as Python's
/// `json.dumps(..., separators=(",", ":"))` writes it.
pub(crate) fn to_ascii_json(payload: &Map<String, Value>) -> String {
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
pub(crate) fn encode_base64(bytes: &[u8]) -> String {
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

/// Standard base64 with `=` padding: Python's `base64.b64encode`.
#[cfg(any(feature = "api", feature = "http", feature = "db", feature = "tasks"))]
pub(crate) fn encode_base64_standard(bytes: &[u8]) -> String {
    let mut encoded: String = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let block: u32 = chunk.iter().enumerate().fold(0, |acc, (index, byte)| {
            acc | (u32::from(*byte) << (16 - 8 * index))
        });
        for position in 0..4 {
            if position <= chunk.len() {
                let sextet: usize = ((block >> (18 - 6 * position)) & 0x3f) as usize;
                encoded.push(char::from(ALPHABET[sextet]));
            } else {
                encoded.push('=');
            }
        }
    }
    encoded
}

/// Decode base64 as `CPython`'s non-strict `binascii.a2b_base64` does.
///
/// Characters outside the alphabet are skipped, enough `=` after two or
/// three data characters ends the input, and a dangling data group fails.
pub(crate) fn decode_base64_lenient(text: &[u8]) -> Option<Vec<u8>> {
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

/// Decode standard base64 as `base64.b64decode(text, validate=True)`
/// does: only the alphabet, then at most the padding the length needs and
/// nothing after it. `None` for anything Python refuses.
#[cfg(any(feature = "settings", feature = "storage"))]
pub(crate) fn decode_base64_validated(text: &str) -> Option<Vec<u8>> {
    let data: &str = text.trim_end_matches('=');
    let padding: usize = text.len() - data.len();
    if !data
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || byte == b'+' || byte == b'/')
    {
        return None;
    }
    if data.len() % 4 == 1 || padding != (4 - data.len() % 4) % 4 {
        return None;
    }
    decode_base64_lenient(text.as_bytes())
}

/// Decode one JWS segment as `PyJWT` does: URL-safe alphabet only, at most
/// two `=` (and then a length multiple of four), and the canonical
/// encoding of what it decodes to.
#[cfg(feature = "auth")]
pub(crate) fn decode_base64url_strict(segment: &str) -> Option<Vec<u8>> {
    let stripped: &str = segment.trim_end_matches('=');
    let padding: usize = segment.len() - stripped.len();
    if padding > 2 || (padding > 0 && !segment.len().is_multiple_of(4)) || stripped.len() % 4 == 1 {
        return None;
    }
    if !stripped
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
    {
        return None;
    }
    let standard: Vec<u8> = stripped
        .bytes()
        .map(|byte| match byte {
            b'-' => b'+',
            b'_' => b'/',
            other => other,
        })
        .chain(std::iter::repeat_n(b'=', (4 - stripped.len() % 4) % 4))
        .collect();
    let decoded: Vec<u8> = decode_base64_lenient(&standard)?;
    (encode_base64(&decoded) == stripped).then_some(decoded)
}

/// The lowercase hex SHA-256 of `text`'s UTF-8 bytes, Python's
/// `hashlib.sha256(text.encode("utf-8")).hexdigest()`.
pub(crate) fn sha256_hex(text: &str) -> String {
    use sha2::Digest;
    hex(&sha2::Sha256::digest(text.as_bytes()))
}

/// The lowercase hex of `bytes`, Python's `bytes.hex()` and `hexdigest()`.
pub(crate) fn hex(bytes: &[u8]) -> String {
    let mut text: String = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(text, "{byte:02x}");
    }
    text
}
