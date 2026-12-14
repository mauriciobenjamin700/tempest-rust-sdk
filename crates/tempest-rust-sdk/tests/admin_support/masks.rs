//! The parts of a response the contract masks or normalises before
//! comparing, shared by `tests/admin_contract.rs`.

use std::fmt::Write as _;

use serde_json::Value;
use sha2::{Digest, Sha256};

/// An empty text cell, which `openpyxl` writes as an `inlineStr` with no
/// value and `rust_xlsxwriter` as a blank: both read back as `None`, so
/// the recorded type is read as the blank's `n` (D81).
pub fn empty_text_as_blank(mut workbook: Value) -> Value {
    for sheet in workbook.as_array_mut().expect("sheets") {
        for cell in sheet["cells"].as_array_mut().expect("cells") {
            if cell["value"].is_null() && cell["type"] == "inlineStr" {
                cell["type"] = Value::from("n");
            }
        }
    }
    workbook
}

/// A `Set-Cookie` header with its `expires=` date replaced by `<now>`.
pub fn canonical_cookie(header: &str) -> String {
    header
        .split("; ")
        .map(|part| {
            if part.to_ascii_lowercase().starts_with("expires=") {
                "expires=<now>"
            } else {
                part
            }
        })
        .collect::<Vec<&str>>()
        .join("; ")
}

/// The hex SHA-256 of `bytes`.
pub fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .fold(String::new(), |mut hex, byte| {
            let _ = write!(hex, "{byte:02x}");
            hex
        })
}

/// `body` with the value of its `payload` hidden input blanked: the
/// import preview's signed, zlib-compressed CSV.
pub fn without_payload(body: &str) -> String {
    const MARKER: &str = "name=\"payload\" value=\"";
    let Some(start) = body.find(MARKER).map(|index| index + MARKER.len()) else {
        return body.to_owned();
    };
    let end: usize = body[start..]
        .find('"')
        .map_or(body.len(), |index| start + index);
    format!("{}{}", &body[..start], &body[end..])
}

/// A session cookie without its `cfp` (a digest of the stored bcrypt
/// hash, whose salt is random) and the signature over it; every other
/// field and attribute stays.
pub fn without_credential(cookie: &str) -> String {
    match (cookie.find("cfp"), cookie.rfind("\"; ")) {
        (Some(start), Some(end)) if start < end => {
            format!("{}{}", &cookie[..start], &cookie[end..])
        }
        _ => cookie.to_owned(),
    }
}

/// `body` with the message of the SQL console's error box blanked: a
/// parse error is `sqlglot`'s in Python and `sqlparser`'s in Rust, and a
/// database error SQLAlchemy's and `sqlx`'s (D100).
pub fn without_sql_error(body: &str) -> String {
    const MARKER: &str = "role=\"alert\">";
    let Some(alert) = body.find(MARKER) else {
        return body.to_owned();
    };
    let Some(start) = body[alert..].find("<span>").map(|index| alert + index + 6) else {
        return body.to_owned();
    };
    let end: usize = body[start..]
        .find("</span>")
        .map_or(body.len(), |index| start + index);
    format!("{}{}", &body[..start], &body[end..])
}
