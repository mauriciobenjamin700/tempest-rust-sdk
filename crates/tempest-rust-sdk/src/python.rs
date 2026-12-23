//! Python built-in behaviors the port must reproduce exactly.

use std::fmt::Write;

#[cfg(feature = "api")]
use axum::http::HeaderMap;
#[cfg(feature = "api")]
use axum::http::header::COOKIE;
use serde_json::Value;

/// Whether `character` is whitespace for Python's `str.strip()`.
///
/// Unicode `White_Space` plus the four ASCII separators `\x1c`–`\x1f`,
/// which Python strips and Rust's `char::is_whitespace` does not.
pub(crate) fn is_python_whitespace(character: char) -> bool {
    character.is_whitespace() || ('\x1c'..='\x1f').contains(&character)
}

/// Python's `str.strip()` with no argument.
pub(crate) fn strip(value: &str) -> &str {
    value.trim_matches(is_python_whitespace)
}

/// Python's `repr()` of a `str`.
///
/// Single quotes unless the text holds a `'` and no `"`. Backslash, the
/// chosen quote, `\t`, `\n` and `\r` are escaped, and the other Latin-1
/// characters Python does not print become `\xhh`.
pub(crate) fn repr_str(value: &str) -> String {
    let quote: char = if value.contains('\'') && !value.contains('"') {
        '"'
    } else {
        '\''
    };
    let mut rendered: String = String::with_capacity(value.len() + 2);
    rendered.push(quote);
    for character in value.chars() {
        match character {
            '\\' => rendered.push_str("\\\\"),
            '\t' => rendered.push_str("\\t"),
            '\n' => rendered.push_str("\\n"),
            '\r' => rendered.push_str("\\r"),
            '\0'..='\x1f' | '\x7f'..='\u{a0}' | '\u{ad}' => {
                let _ = write!(rendered, "\\x{:02x}", u32::from(character));
            }
            other if other == quote => {
                rendered.push('\\');
                rendered.push(other);
            }
            other => rendered.push(other),
        }
    }
    rendered.push(quote);
    rendered
}

/// Python's `repr()` of a `float`: the shortest round-trip digits, with
/// an exponent of two digits or more outside `1e-4 <= |x| < 1e16`.
pub(crate) fn repr_float(value: f64) -> String {
    if value.is_nan() {
        return "nan".to_owned();
    }
    if value.is_infinite() {
        return if value > 0.0 { "inf" } else { "-inf" }.to_owned();
    }
    let magnitude: f64 = value.abs();
    if magnitude != 0.0 && !(1e-4..1e16).contains(&magnitude) {
        let scientific: String = format!("{value:e}");
        let (mantissa, exponent) = scientific.split_once('e').unwrap_or((&scientific, "0"));
        let (sign, digits) = exponent
            .strip_prefix('-')
            .map_or(("+", exponent), |digits| ("-", digits));
        return format!("{mantissa}e{sign}{digits:0>2}");
    }
    let plain: String = format!("{value}");
    if plain.contains('.') {
        plain
    } else {
        format!("{plain}.0")
    }
}

/// Python's `repr()` of the value a JSON document decodes to.
pub(crate) fn repr_value(value: &Value) -> String {
    match value {
        Value::Null => "None".to_owned(),
        Value::Bool(true) => "True".to_owned(),
        Value::Bool(false) => "False".to_owned(),
        Value::Number(number) => number
            .as_i64()
            .map(|integer| integer.to_string())
            .or_else(|| number.as_u64().map(|integer| integer.to_string()))
            .unwrap_or_else(|| repr_float(number.as_f64().unwrap_or(f64::NAN))),
        Value::String(text) => repr_str(text),
        Value::Array(items) => {
            let inner: Vec<String> = items.iter().map(repr_value).collect();
            format!("[{}]", inner.join(", "))
        }
        Value::Object(entries) => {
            let inner: Vec<String> = entries
                .iter()
                .map(|(key, item)| format!("{}: {}", repr_str(key), repr_value(item)))
                .collect();
            format!("{{{}}}", inner.join(", "))
        }
    }
}

/// A UTC datetime as Python's `datetime.isoformat()` writes an aware one:
/// `+00:00`, and six fraction digits only when there is a fraction.
pub(crate) fn isoformat(value: &chrono::DateTime<chrono::Utc>) -> String {
    let formatted: String = crate::schemas::format_utc(value);
    format!("{}+00:00", formatted.trim_end_matches('Z'))
}

/// Python's `json.dumps(value, ensure_ascii=False)` with the default
/// separators: `", "` between items and `": "` after a key.
///
/// Strings are escaped as `serde_json` escapes them, which is the set
/// Python's encoder escapes when `ensure_ascii` is off. Floats use
/// [`repr_float`], Python's `float.__repr__`.
pub(crate) fn dumps(value: &Value) -> String {
    let mut rendered: String = String::new();
    write_json(&mut rendered, value, JsonStyle::DEFAULT);
    rendered
}

/// Python's `json.dumps(value, separators=(",", ":"), ensure_ascii=...)`.
///
/// With `ensure_ascii`, every non-ASCII character is written `\uXXXX`,
/// a character outside the BMP as its UTF-16 surrogate pair.
#[cfg(any(feature = "http", feature = "api", feature = "rooms"))]
pub(crate) fn dumps_compact(value: &Value, ensure_ascii: bool) -> String {
    let mut rendered: String = String::new();
    write_json(
        &mut rendered,
        value,
        JsonStyle {
            item: ",",
            key: ":",
            ensure_ascii,
        },
    );
    rendered
}

/// Python's `json.dumps(value, indent=indent, ensure_ascii=...)`: one
/// item per line, `","` after each but the last, `": "` after a key, and
/// `[]` / `{}` for an empty container. With `ensure_ascii` (Python's
/// default), every non-ASCII character is written `\uXXXX`.
pub(crate) fn dumps_indent(value: &Value, indent: usize, ensure_ascii: bool) -> String {
    let style: JsonStyle = JsonStyle {
        ensure_ascii,
        ..JsonStyle::DEFAULT
    };
    let mut rendered: String = String::new();
    write_indented(&mut rendered, value, indent, 0, style);
    rendered
}

fn write_indented(
    rendered: &mut String,
    value: &Value,
    indent: usize,
    depth: usize,
    style: JsonStyle,
) {
    let inner: String = " ".repeat(indent * (depth + 1));
    match value {
        Value::Array(items) if !items.is_empty() => {
            rendered.push_str("[\n");
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    rendered.push_str(",\n");
                }
                rendered.push_str(&inner);
                write_indented(rendered, item, indent, depth + 1, style);
            }
            rendered.push('\n');
            rendered.push_str(&" ".repeat(indent * depth));
            rendered.push(']');
        }
        Value::Object(entries) if !entries.is_empty() => {
            rendered.push_str("{\n");
            for (index, (key, item)) in entries.iter().enumerate() {
                if index > 0 {
                    rendered.push_str(",\n");
                }
                rendered.push_str(&inner);
                write_string(rendered, key, style);
                rendered.push_str(": ");
                write_indented(rendered, item, indent, depth + 1, style);
            }
            rendered.push('\n');
            rendered.push_str(&" ".repeat(indent * depth));
            rendered.push('}');
        }
        other => write_json(rendered, other, style),
    }
}

/// `value` with every object's keys sorted, as `json.dumps(sort_keys=True)`
/// writes them.
pub(crate) fn sort_keys(value: &Value) -> Value {
    match value {
        Value::Array(items) => Value::Array(items.iter().map(sort_keys).collect()),
        Value::Object(entries) => {
            let mut keys: Vec<&String> = entries.keys().collect();
            keys.sort();
            Value::Object(
                keys.into_iter()
                    .map(|key| (key.clone(), sort_keys(&entries[key])))
                    .collect(),
            )
        }
        other => other.clone(),
    }
}

/// The knobs of `json.dumps` the port uses.
#[derive(Clone, Copy)]
struct JsonStyle {
    item: &'static str,
    key: &'static str,
    ensure_ascii: bool,
}

impl JsonStyle {
    const DEFAULT: Self = Self {
        item: ", ",
        key: ": ",
        ensure_ascii: false,
    };
}

fn write_string(rendered: &mut String, text: &str, style: JsonStyle) {
    if style.ensure_ascii {
        write_ascii_string(rendered, text);
    } else {
        rendered.push_str(&Value::String(text.to_owned()).to_string());
    }
}

fn write_json(rendered: &mut String, value: &Value, style: JsonStyle) {
    match value {
        Value::Null => rendered.push_str("null"),
        Value::Bool(flag) => rendered.push_str(if *flag { "true" } else { "false" }),
        Value::Number(number) => {
            if number.is_f64() {
                rendered.push_str(&repr_float(number.as_f64().unwrap_or(f64::NAN)));
            } else {
                rendered.push_str(&number.to_string());
            }
        }
        Value::String(text) => write_string(rendered, text, style),
        Value::Array(items) => {
            rendered.push('[');
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    rendered.push_str(style.item);
                }
                write_json(rendered, item, style);
            }
            rendered.push(']');
        }
        Value::Object(entries) => {
            rendered.push('{');
            for (index, (key, item)) in entries.iter().enumerate() {
                if index > 0 {
                    rendered.push_str(style.item);
                }
                write_string(rendered, key, style);
                rendered.push_str(style.key);
                write_json(rendered, item, style);
            }
            rendered.push('}');
        }
    }
}

/// Python's `float(text)`: surrounding whitespace, a sign, `inf`,
/// `infinity` and `nan` in any case, and `_` between two digits.
#[cfg(any(feature = "api", feature = "tasks", feature = "geo", feature = "http"))]
pub(crate) fn parse_float(text: &str) -> Option<f64> {
    let trimmed: &str = strip(text);
    let unsigned: String = trimmed
        .strip_prefix(['+', '-'])
        .unwrap_or(trimmed)
        .to_ascii_lowercase();
    let negative: bool = trimmed.starts_with('-');
    let special: Option<f64> = match unsigned.as_str() {
        "inf" | "infinity" => Some(f64::INFINITY),
        "nan" => Some(f64::NAN),
        _ => None,
    };
    if let Some(value) = special {
        return Some(if negative { -value } else { value });
    }
    let bytes: &[u8] = trimmed.as_bytes();
    let mut digits: String = String::with_capacity(bytes.len());
    for (index, &byte) in bytes.iter().enumerate() {
        if byte == b'_' {
            let between: bool = index > 0
                && bytes[index - 1].is_ascii_digit()
                && bytes.get(index + 1).is_some_and(u8::is_ascii_digit);
            if !between {
                return None;
            }
            continue;
        }
        if !(byte.is_ascii_digit() || matches!(byte, b'.' | b'e' | b'E' | b'+' | b'-')) {
            return None;
        }
        digits.push(char::from(byte));
    }
    let mantissa: &str = digits.split(['e', 'E']).next().unwrap_or_default();
    if !mantissa.bytes().any(|byte| byte.is_ascii_digit()) {
        return None;
    }
    digits.parse::<f64>().ok()
}

/// Python's `json.dumps(value)` with `ensure_ascii` on, as the cache and
/// the Redis stores write it.
///
/// `compact` picks `separators=(",", ":")`; otherwise the defaults, `", "`
/// and `": "`. A string escapes `"`, `\\`, the five short escapes, and
/// every other character outside printable ASCII (`DEL` included) as
/// `\uXXXX` in lowercase hex, UTF-16 surrogates for the astral planes.
/// Floats use [`repr_float`], Python's `float.__repr__`.
pub(crate) fn dumps_ascii(value: &Value, compact: bool) -> String {
    let (item, key): (&'static str, &'static str) = if compact { (",", ":") } else { (", ", ": ") };
    let mut rendered: String = String::new();
    write_json(
        &mut rendered,
        value,
        JsonStyle {
            item,
            key,
            ensure_ascii: true,
        },
    );
    rendered
}

/// A JSON string as Python's encoder writes it with `ensure_ascii` on:
/// `"`, `\\` and the five short escapes, every other character outside
/// printable ASCII (`DEL` included) as lowercase `\\uXXXX`.
fn write_ascii_string(rendered: &mut String, text: &str) {
    rendered.push('"');
    for character in text.chars() {
        match character {
            '"' => rendered.push_str("\\\""),
            '\\' => rendered.push_str("\\\\"),
            '\n' => rendered.push_str("\\n"),
            '\r' => rendered.push_str("\\r"),
            '\t' => rendered.push_str("\\t"),
            '\u{8}' => rendered.push_str("\\b"),
            '\u{c}' => rendered.push_str("\\f"),
            ' '..='~' => rendered.push(character),
            other => {
                let mut units: [u16; 2] = [0; 2];
                for unit in other.encode_utf16(&mut units) {
                    let _ = write!(rendered, "\\u{unit:04x}");
                }
            }
        }
    }
    rendered.push('"');
}

/// Python's `str.splitlines()`: the lines of `value` without their
/// terminators. A terminator is `\r\n` or any of `\n`, `\r`, `\x0b`,
/// `\x0c`, `\x1c`, `\x1d`, `\x1e`, `\x85`, U+2028 and U+2029; a trailing
/// one opens no empty line, and the empty string has no lines.
pub(crate) fn splitlines(value: &str) -> Vec<&str> {
    let mut lines: Vec<&str> = Vec::new();
    let mut start: usize = 0;
    let mut characters = value.char_indices().peekable();
    while let Some((index, character)) = characters.next() {
        let is_break: bool = matches!(
            character,
            '\n' | '\r'
                | '\x0b'
                | '\x0c'
                | '\x1c'
                | '\x1d'
                | '\x1e'
                | '\u{85}'
                | '\u{2028}'
                | '\u{2029}'
        );
        if !is_break {
            continue;
        }
        lines.push(&value[start..index]);
        start = index + character.len_utf8();
        if character == '\r' && characters.peek().is_some_and(|(_, next)| *next == '\n') {
            characters.next();
            start += 1;
        }
    }
    if start < value.len() {
        lines.push(&value[start..]);
    }
    lines
}

#[cfg(any(feature = "oidc", feature = "firebase"))]
/// Python's `int(value)` on a JSON value, as a float: a number truncated, a
/// `bool` as `0`/`1`, a string of decimal digits; `None` where `int`
/// raises.
pub(crate) fn python_int(value: &Value) -> Option<f64> {
    match value {
        Value::Bool(flag) => Some(f64::from(u8::from(*flag))),
        Value::Number(number) => number
            .as_f64()
            .filter(|float| float.is_finite())
            .map(f64::trunc),
        Value::String(text) => {
            let trimmed: &str = strip(text);
            let digits: &str = trimmed.strip_prefix(['+', '-']).unwrap_or(trimmed);
            let well_formed: bool = !digits.is_empty()
                && digits.split('_').all(|group| {
                    !group.is_empty() && group.bytes().all(|byte| byte.is_ascii_digit())
                });
            if !well_formed {
                return None;
            }
            trimmed.replace('_', "").parse::<f64>().ok()
        }
        _ => None,
    }
}

/// Python's `str()` of a JSON-decoded value: the text itself for a
/// string, `repr()` for everything else.
pub(crate) fn str_value(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        other => repr_value(other),
    }
}

/// Python's truthiness of a JSON-decoded value.
pub(crate) fn is_truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(flag) => *flag,
        Value::Number(number) => number.as_f64().is_some_and(|float| float != 0.0),
        Value::String(text) => !text.is_empty(),
        Value::Array(items) => !items.is_empty(),
        Value::Object(entries) => !entries.is_empty(),
    }
}

/// Python's `hmac.compare_digest` on bytes: equality in time that depends
/// only on the lengths, never on where the first difference is.
#[cfg(any(feature = "api", feature = "http", feature = "rooms"))]
pub(crate) fn compare_digest(left: &[u8], right: &[u8]) -> bool {
    if left.len() != right.len() {
        return false;
    }
    let difference: u8 = left
        .iter()
        .zip(right)
        .fold(0, |acc, (a, b)| acc | std::hint::black_box(a ^ b));
    std::hint::black_box(difference) == 0
}

#[cfg(any(
    feature = "mcp",
    feature = "mfa",
    feature = "sessions",
    feature = "s3",
    feature = "share",
    feature = "http",
    feature = "cache"
))]
/// Python's `urllib.parse.quote(value, safe=safe)`: `%XX` for every UTF-8
/// byte outside letters, digits, `_.-~` and `safe`.
pub(crate) fn quote(value: &str, safe: &[u8]) -> String {
    let mut quoted: String = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || b"_.-~".contains(&byte) || safe.contains(&byte) {
            quoted.push(char::from(byte));
        } else {
            let _ = write!(quoted, "%{byte:02X}");
        }
    }
    quoted
}

/// Header bytes decoded as Latin-1, as the ASGI server hands them over.
#[cfg(feature = "api")]
pub(crate) fn latin1(bytes: &[u8]) -> String {
    bytes.iter().copied().map(char::from).collect()
}

/// The cookie `name` of a request, as Starlette's `request.cookies`: every `Cookie`
/// header split on `;`, the last pair with the name wins, and a quoted
/// value is unquoted as `http.cookies._unquote` does.
#[cfg(feature = "api")]
pub(crate) fn request_cookie(headers: &HeaderMap, name: &str) -> Option<String> {
    let mut found: Option<String> = None;
    for header in headers.get_all(COOKIE) {
        for chunk in latin1(header.as_bytes()).split(';') {
            let (key, value): (&str, &str) = chunk.split_once('=').unwrap_or(("", chunk));
            let (key, value): (&str, &str) = (strip(key), strip(value));
            if (!key.is_empty() || !value.is_empty()) && key == name {
                found = Some(unquote_cookie(value));
            }
        }
    }
    found
}

/// Python's `http.cookies._unquote`: a value in double quotes loses them,
/// `\ooo` (octal, first digit 0-3) becomes that character and `\c` becomes
/// `c`.
#[cfg(feature = "api")]
fn unquote_cookie(value: &str) -> String {
    let Some(inner) = value
        .strip_prefix('"')
        .and_then(|rest| rest.strip_suffix('"'))
    else {
        return value.to_owned();
    };
    let characters: Vec<char> = inner.chars().collect();
    let mut unquoted: String = String::with_capacity(inner.len());
    let mut index: usize = 0;
    while index < characters.len() {
        let current: char = characters[index];
        if current != '\\' {
            unquoted.push(current);
            index += 1;
            continue;
        }
        let octal: Option<char> = characters
            .get(index + 1..index + 4)
            .filter(|digits| {
                ('0'..='3').contains(&digits[0])
                    && ('0'..='7').contains(&digits[1])
                    && ('0'..='7').contains(&digits[2])
            })
            .and_then(|digits| u32::from_str_radix(&digits.iter().collect::<String>(), 8).ok())
            .and_then(char::from_u32);
        if let Some(decoded) = octal {
            unquoted.push(decoded);
            index += 4;
        } else if let Some(&escaped) = characters.get(index + 1).filter(|next| **next != '\n') {
            unquoted.push(escaped);
            index += 2;
        } else {
            unquoted.push(current);
            index += 1;
        }
    }
    unquoted
}

/// Python's `uuid.UUID(text)`, `None` where it raises `ValueError`.
///
/// `urn:` and `uuid:` are removed wherever they appear, braces are
/// stripped from both ends and every hyphen is dropped; what is left must
/// be 32 characters that `int(text, 16)` reads: surrounding blanks, a `+`,
/// a `0x` prefix and single underscores between digits included. A `-`
/// sign never reaches `int`, since the hyphens are gone by then.
#[cfg(all(feature = "auth", feature = "api", feature = "http"))]
pub(crate) fn parse_uuid(text: &str) -> Option<uuid::Uuid> {
    let unwrapped: String = text.replace("urn:", "").replace("uuid:", "");
    let hex: String = unwrapped
        .trim_matches(|character: char| character == '{' || character == '}')
        .replace('-', "");
    if hex.chars().count() != 32 {
        return None;
    }
    let body: &str = strip(&hex);
    let unsigned: &str = body.strip_prefix('+').unwrap_or(body);
    let digits: &str = unsigned
        .strip_prefix("0x")
        .or_else(|| unsigned.strip_prefix("0X"))
        .map_or(unsigned, |rest| rest.strip_prefix('_').unwrap_or(rest));
    if digits.is_empty()
        || digits.starts_with('_')
        || digits.ends_with('_')
        || digits.contains("__")
    {
        return None;
    }
    u128::from_str_radix(&digits.replace('_', ""), 16)
        .ok()
        .map(uuid::Uuid::from_u128)
}

/// Python's `datetime.fromisoformat` for the shapes a machine writes:
/// date, `T` or space, time with optional fraction, optional `Z` or
/// `±HH:MM`. A naive time is UTC.
#[cfg(any(feature = "tasks", feature = "openpix"))]
pub(crate) fn parse_isoformat(text: &str) -> Option<chrono::DateTime<chrono::Utc>> {
    use chrono::{DateTime, NaiveDate, NaiveDateTime, Utc};

    let normalized: String = text.replace('Z', "+00:00");
    if let Ok(aware) = DateTime::parse_from_str(&normalized, "%Y-%m-%dT%H:%M:%S%.f%:z")
        .or_else(|_| DateTime::parse_from_str(&normalized, "%Y-%m-%d %H:%M:%S%.f%:z"))
    {
        return Some(aware.with_timezone(&Utc));
    }
    for format in [
        "%Y-%m-%dT%H:%M:%S%.f",
        "%Y-%m-%d %H:%M:%S%.f",
        "%Y-%m-%dT%H:%M",
        "%Y-%m-%d %H:%M",
    ] {
        if let Ok(naive) = NaiveDateTime::parse_from_str(&normalized, format) {
            return Some(naive.and_utc());
        }
    }
    NaiveDate::parse_from_str(&normalized, "%Y-%m-%d")
        .ok()
        .and_then(|date| date.and_hms_opt(0, 0, 0))
        .map(|naive| naive.and_utc())
}

/// Python's `json.loads(body)`, which also reads half of a surrogate pair.
///
/// A comment cut in the middle of an emoji carries a lone `\ud83d`. Python
/// keeps the lone surrogate, which a Rust string cannot hold, and
/// `serde_json` refuses the whole document. When the parse fails, each
/// `\ud800` to `\udfff` escape without its other half is read as U+FFFD, the
/// replacement character; everything else arrives as it was sent.
#[cfg(any(feature = "openpix", feature = "mercado-pago"))]
pub(crate) fn loads(body: &[u8]) -> Result<Value, serde_json::Error> {
    serde_json::from_slice(body).or_else(|error| match replace_lone_surrogates(body) {
        Some(repaired) => serde_json::from_slice(&repaired),
        None => Err(error),
    })
}

/// `body` with every unpaired surrogate escape turned into `\ufffd`, or
/// `None` when it has none.
#[cfg(any(feature = "openpix", feature = "mercado-pago"))]
fn replace_lone_surrogates(body: &[u8]) -> Option<Vec<u8>> {
    let mut repaired: Vec<u8> = Vec::with_capacity(body.len());
    let mut replaced: bool = false;
    let mut rest: &[u8] = body;
    while let Some(&byte) = rest.first() {
        let taken: usize = match utf16_escape(rest) {
            Some(0xD800..=0xDBFF)
                if matches!(rest.get(6..).and_then(utf16_escape), Some(0xDC00..=0xDFFF)) =>
            {
                12
            }
            Some(0xD800..=0xDFFF) => {
                repaired.extend_from_slice(b"\\ufffd");
                replaced = true;
                rest = &rest[6..];
                continue;
            }
            Some(_) => 6,
            None if byte == b'\\' => rest.len().min(2),
            None => 1,
        };
        repaired.extend_from_slice(&rest[..taken]);
        rest = &rest[taken..];
    }
    replaced.then_some(repaired)
}

/// The code unit of the `\uXXXX` escape `text` starts with.
#[cfg(any(feature = "openpix", feature = "mercado-pago"))]
fn utf16_escape(text: &[u8]) -> Option<u16> {
    let digits: &[u8] = text.strip_prefix(b"\\u")?.get(..4)?;
    digits.iter().try_fold(0, |unit: u16, digit| {
        let digit: u32 = char::from(*digit).to_digit(16)?;
        Some(unit << 4 | u16::try_from(digit).ok()?)
    })
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    #[cfg(any(feature = "openpix", feature = "mercado-pago"))]
    use super::loads;
    #[cfg(all(feature = "auth", feature = "api", feature = "http"))]
    use super::parse_uuid;
    #[cfg(any(feature = "oidc", feature = "firebase"))]
    use super::python_int;
    use super::{dumps, is_truthy, repr_float, repr_str, repr_value, str_value, strip};

    #[cfg(any(feature = "oidc", feature = "firebase"))]
    #[test]
    fn values_convert_like_python_int() {
        assert_eq!(python_int(&json!(" -1_000 ")), Some(-1000.0));
        assert_eq!(python_int(&json!("1__0")), None);
        assert_eq!(python_int(&json!("1.5")), None);
        assert_eq!(python_int(&json!(2.9)), Some(2.0));
        assert_eq!(python_int(&json!(-2.9)), Some(-2.0));
        assert_eq!(python_int(&json!(true)), Some(1.0));
        assert_eq!(python_int(&json!(null)), None);
        assert_eq!(python_int(&json!([1])), None);
    }

    #[test]
    fn value_repr_matches_python() {
        assert_eq!(
            repr_value(&json!([1, "a", null, true, 1.5])),
            "[1, 'a', None, True, 1.5]"
        );
        assert_eq!(repr_value(&json!({"lo": 1})), "{'lo': 1}");
        assert_eq!(repr_float(1.0), "1.0");
        assert_eq!(repr_float(1e20), "1e+20");
        assert_eq!(repr_float(1.5e-5), "1.5e-05");
        assert_eq!(repr_float(0.0001), "0.0001");
        assert_eq!(repr_float(-2.5e16), "-2.5e+16");
    }

    #[test]
    fn str_and_truthiness_match_python() {
        assert_eq!(str_value(&json!("a_b")), "a_b");
        assert_eq!(str_value(&json!(false)), "False");
        for falsy in [
            json!(null),
            json!(false),
            json!(0),
            json!(0.0),
            json!(""),
            json!([]),
            json!({}),
        ] {
            assert!(!is_truthy(&falsy), "{falsy}");
        }
        for truthy in [
            json!(true),
            json!(-1),
            json!("0"),
            json!([0]),
            json!({"a": null}),
        ] {
            assert!(is_truthy(&truthy), "{truthy}");
        }
    }

    #[test]
    fn repr_matches_python() {
        assert_eq!(repr_str("price"), "'price'");
        assert_eq!(repr_str("it's"), "\"it's\"");
        assert_eq!(repr_str("a'b\"c"), "'a\\'b\"c'");
        assert_eq!(repr_str("tab\there\\"), "'tab\\there\\\\'");
        assert_eq!(repr_str("\u{1}"), "'\\x01'");
        assert_eq!(repr_str("ção"), "'ção'");
    }

    #[test]
    fn dumps_uses_the_python_separators() {
        assert_eq!(
            dumps(&json!({"a": [1, 1e-05, null, true], "b": "ç\n"})),
            r#"{"a": [1, 1e-05, null, true], "b": "ç\n"}"#
        );
    }

    #[cfg(any(feature = "openpix", feature = "mercado-pago"))]
    #[test]
    fn half_a_surrogate_pair_is_read_as_the_replacement_character() {
        for (body, expected) in [
            (r#"{"a": "cut \ud83d"}"#, json!({"a": "cut \u{fffd}"})),
            (r#"{"a": "\ude00 cut"}"#, json!({"a": "\u{fffd} cut"})),
            (r#""\uD83D\ud83d\ude00""#, json!("\u{fffd}\u{1f600}")),
            (r#""\ude00\ud83d""#, json!("\u{fffd}\u{fffd}")),
            (r#""\ud83d\u0041""#, json!("\u{fffd}A")),
            (r#""\ud83d\n""#, json!("\u{fffd}\n")),
            (r#""\\ud83d \ud83d""#, json!("\\ud83d \u{fffd}")),
            (r#""\\\ud83d""#, json!("\\\u{fffd}")),
            (r#"{"\ud83d": "é \u00e9"}"#, json!({"\u{fffd}": "é é"})),
        ] {
            assert!(serde_json::from_str::<serde_json::Value>(body).is_err());
            assert_eq!(loads(body.as_bytes()).ok(), Some(expected), "{body}");
        }
    }

    #[cfg(any(feature = "openpix", feature = "mercado-pago"))]
    #[test]
    fn a_body_without_half_a_pair_is_left_alone() {
        for body in [r#""\ud83d\ude00""#, r#""\\ud83d""#, r#""\\\\ud83d""#, "1"] {
            assert_eq!(super::replace_lone_surrogates(body.as_bytes()), None);
            assert_eq!(
                loads(body.as_bytes()).ok(),
                serde_json::from_str(body).ok(),
                "{body}"
            );
        }
        for body in [
            "",
            "{",
            r#""\ud83""#,
            r#""\ud83d"#,
            r#""\ud83d\"#,
            "\"\\",
            "\\u",
        ] {
            assert!(loads(body.as_bytes()).is_err(), "{body}");
        }
    }

    #[test]
    fn strip_matches_python() {
        assert_eq!(strip("\u{1c} a \u{a0}\n"), "a");
        assert_eq!(strip("   "), "");
    }

    #[cfg(all(feature = "auth", feature = "api", feature = "http"))]
    #[test]
    fn uuid_parsing_matches_python() {
        let expected: Option<uuid::Uuid> =
            uuid::Uuid::parse_str("12345678-1234-5678-1234-567812345678").ok();
        for text in [
            "12345678-1234-5678-1234-567812345678",
            "12345678123456781234567812345678",
            "{12345678-1234-5678-1234-567812345678}",
            "urn:uuid:12345678-1234-5678-1234-567812345678",
            "1-2345678123456781234567812345678",
            "}{12345678123456781234567812345678{",
        ] {
            assert_eq!(parse_uuid(text), expected, "{text}");
        }
        for (text, value) in [
            ("000_0000000000000000000000000001", 1),
            ("0x_0000000000000000000000000000a", 10),
            ("0x00000000000000000000000000000a", 10),
            (" 000000000000000000000000000000f", 15),
            ("+0000000000000000000000000000001", 1),
        ] {
            assert_eq!(
                parse_uuid(text),
                Some(uuid::Uuid::from_u128(value)),
                "{text}"
            );
        }
        for text in [
            "",
            "None",
            "-0000000000000000000000000000000",
            "000__000000000000000000000000001",
            "0_00000000000000000000000000000_",
            "g2345678123456781234567812345678",
        ] {
            assert_eq!(parse_uuid(text), None, "{text}");
        }
    }
}
