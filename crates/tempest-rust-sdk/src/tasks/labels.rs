//! Task labels: `TaskIQ`'s `taskiq.labels`, the typed metadata a message
//! carries next to its arguments.
//!
//! A label crosses the broker as text plus a type number
//! ([`prepare_label`]); the worker turns it back into a typed value
//! ([`parse_label`]). The numbers and the text are `TaskIQ`'s, so a Python
//! worker reads the labels a Rust producer wrote and the other way round.

use indexmap::IndexMap;
use serde_json::{Number, Value};

use crate::encoding::{decode_base64_lenient, encode_base64_standard};
use crate::python::{repr_float, repr_value};

/// The labels of a task or a message, in insertion order.
pub type Labels = IndexMap<String, LabelValue>;

/// The type number a label travels with: `TaskIQ`'s `LabelType`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LabelType {
    /// `1`: anything else, sent as Python's `str()` of it and read back as
    /// the raw text.
    Any = 1,
    /// `2`: an integer.
    Int = 2,
    /// `3`: a string.
    Str = 3,
    /// `4`: a float.
    Float = 4,
    /// `5`: a boolean, sent as `True` / `False`.
    Bool = 5,
    /// `6`: bytes, sent as standard base64.
    Bytes = 6,
}

impl LabelType {
    /// The type for a wire number; `None` for one `TaskIQ` does not know,
    /// which makes the worker skip the message.
    #[must_use]
    pub fn from_number(number: i64) -> Option<Self> {
        match number {
            1 => Some(Self::Any),
            2 => Some(Self::Int),
            3 => Some(Self::Str),
            4 => Some(Self::Float),
            5 => Some(Self::Bool),
            6 => Some(Self::Bytes),
            _ => None,
        }
    }

    /// The wire number.
    #[must_use]
    pub fn number(self) -> i64 {
        self as i64
    }
}

/// A label value, typed as the Python value it stands for.
#[derive(Debug, Clone, PartialEq)]
pub enum LabelValue {
    /// A Python `int`.
    Int(i64),
    /// A Python `float`.
    Float(f64),
    /// A Python `bool`.
    Bool(bool),
    /// A Python `str`.
    Str(String),
    /// Python `bytes`.
    Bytes(Vec<u8>),
    /// A JSON `null`, list or object: sent as its Python `repr`.
    Json(Value),
    /// An object only its Python `repr` describes (the `schedule` label of
    /// a periodic task): sent as that text.
    Repr(String),
}

impl LabelValue {
    /// The value as JSON, the way `model_dump(mode="json")` writes it in a
    /// stored result: bytes as UTF-8 text, a `Repr` as its text.
    #[must_use]
    pub fn to_json(&self) -> Value {
        match self {
            Self::Int(value) => Value::from(*value),
            Self::Float(value) => Number::from_f64(*value).map_or(Value::Null, Value::Number),
            Self::Bool(value) => Value::Bool(*value),
            Self::Str(value) | Self::Repr(value) => Value::String(value.clone()),
            Self::Bytes(value) => Value::String(String::from_utf8_lossy(value).into_owned()),
            Self::Json(value) => value.clone(),
        }
    }

    /// Python's `int(value)` on a label, as the retry middleware reads
    /// `_retries` and `max_retries`. `None` where Python raises.
    #[must_use]
    pub fn as_int(&self) -> Option<i64> {
        match self {
            Self::Int(value) => Some(*value),
            #[expect(
                clippy::cast_possible_truncation,
                reason = "Python's int() truncates a float toward zero"
            )]
            Self::Float(value) if value.is_finite() => Some(value.trunc() as i64),
            Self::Bool(value) => Some(i64::from(*value)),
            Self::Str(text) | Self::Repr(text) => parse_python_int(text),
            Self::Float(_) | Self::Bytes(_) | Self::Json(_) => None,
        }
    }
}

impl From<i64> for LabelValue {
    fn from(value: i64) -> Self {
        Self::Int(value)
    }
}

impl From<i32> for LabelValue {
    fn from(value: i32) -> Self {
        Self::Int(i64::from(value))
    }
}

impl From<f64> for LabelValue {
    fn from(value: f64) -> Self {
        Self::Float(value)
    }
}

impl From<bool> for LabelValue {
    fn from(value: bool) -> Self {
        Self::Bool(value)
    }
}

impl From<&str> for LabelValue {
    fn from(value: &str) -> Self {
        Self::Str(value.to_owned())
    }
}

impl From<String> for LabelValue {
    fn from(value: String) -> Self {
        Self::Str(value)
    }
}

impl From<Vec<u8>> for LabelValue {
    fn from(value: Vec<u8>) -> Self {
        Self::Bytes(value)
    }
}

impl From<Value> for LabelValue {
    /// The Python value a decoded JSON value is: a string stays a `str`, a
    /// number an `int` or a `float`, `null`, lists and objects stay JSON.
    fn from(value: Value) -> Self {
        match value {
            Value::String(text) => Self::Str(text),
            Value::Bool(flag) => Self::Bool(flag),
            Value::Number(number) => number.as_i64().map_or_else(
                || Self::Float(number.as_f64().unwrap_or(f64::NAN)),
                Self::Int,
            ),
            other => Self::Json(other),
        }
    }
}

/// Python's `int(text)`: surrounding whitespace, a sign and `_` between
/// digits.
pub(crate) fn parse_python_int(text: &str) -> Option<i64> {
    let trimmed: &str = crate::python::strip(text);
    let (sign, digits): (&str, &str) = match trimmed.strip_prefix(['+', '-']) {
        Some(rest) => (&trimmed[..1], rest),
        None => ("", trimmed),
    };
    if digits.is_empty()
        || digits.starts_with('_')
        || digits.ends_with('_')
        || digits.contains("__")
        || !digits
            .chars()
            .all(|character| character.is_ascii_digit() || character == '_')
    {
        return None;
    }
    format!("{sign}{}", digits.replace('_', ""))
        .parse::<i64>()
        .ok()
}

/// Python's `float(text)` for a label: whitespace, sign, `inf`, `nan`.
fn parse_python_float(text: &str) -> Option<f64> {
    let trimmed: &str = crate::python::strip(text);
    let lowered: String = trimmed.to_ascii_lowercase();
    let unsigned: &str = lowered.trim_start_matches(['+', '-']);
    if matches!(unsigned, "inf" | "infinity" | "nan") {
        let value: f64 = if unsigned == "nan" {
            f64::NAN
        } else {
            f64::INFINITY
        };
        return Some(if lowered.starts_with('-') {
            -value
        } else {
            value
        });
    }
    if !trimmed
        .bytes()
        .all(|byte| byte.is_ascii_digit() || matches!(byte, b'.' | b'e' | b'E' | b'+' | b'-'))
    {
        return None;
    }
    trimmed.parse::<f64>().ok()
}

/// What `TaskIQ`'s `prepare_label` writes for a label: its text and type.
#[must_use]
pub fn prepare_label(value: &LabelValue) -> (String, LabelType) {
    match value {
        LabelValue::Int(number) => (number.to_string(), LabelType::Int),
        LabelValue::Float(number) => (repr_float(*number), LabelType::Float),
        LabelValue::Bool(flag) => (
            if *flag { "True" } else { "False" }.to_owned(),
            LabelType::Bool,
        ),
        LabelValue::Str(text) => (text.clone(), LabelType::Str),
        LabelValue::Bytes(bytes) => (encode_base64_standard(bytes), LabelType::Bytes),
        LabelValue::Json(json) => (repr_value(json), LabelType::Any),
        LabelValue::Repr(text) => (text.clone(), LabelType::Any),
    }
}

/// Python's `str()` of a decoded JSON value, as `parse_label` applies it
/// to a `STR` label that arrived as something else.
fn python_str(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        other => repr_value(other),
    }
}

/// Read a label back as `TaskIQ`'s `parse_label` does; `None` where Python
/// raises, which makes the worker skip the message.
#[must_use]
pub fn parse_label(value: &Value, kind: LabelType) -> Option<LabelValue> {
    match kind {
        LabelType::Any => Some(LabelValue::from(value.clone())),
        LabelType::Str => Some(LabelValue::Str(python_str(value))),
        LabelType::Bool => Some(LabelValue::Bool(python_str(value).to_lowercase() == "true")),
        LabelType::Int => match value {
            Value::Number(number) => number.as_i64().map(LabelValue::Int).or_else(|| {
                LabelValue::Float(number.as_f64().unwrap_or(f64::NAN))
                    .as_int()
                    .map(LabelValue::Int)
            }),
            Value::Bool(flag) => Some(LabelValue::Int(i64::from(*flag))),
            Value::String(text) => parse_python_int(text).map(LabelValue::Int),
            _ => None,
        },
        LabelType::Float => match value {
            Value::Number(number) => number.as_f64().map(LabelValue::Float),
            Value::Bool(flag) => Some(LabelValue::Float(f64::from(u8::from(*flag)))),
            Value::String(text) => parse_python_float(text).map(LabelValue::Float),
            _ => None,
        },
        LabelType::Bytes => match value {
            Value::String(text) => decode_base64_lenient(text.as_bytes()).map(LabelValue::Bytes),
            _ => None,
        },
    }
}

/// The text of every label and the type map, as a message carries them.
pub(crate) fn prepare_labels(labels: &Labels) -> (IndexMap<String, String>, IndexMap<String, i64>) {
    let mut texts: IndexMap<String, String> = IndexMap::with_capacity(labels.len());
    let mut types: IndexMap<String, i64> = IndexMap::with_capacity(labels.len());
    for (name, value) in labels {
        if name == "types_of_exceptions" {
            continue;
        }
        let (text, kind) = prepare_label(value);
        texts.insert(name.clone(), text);
        types.insert(name.clone(), kind.number());
    }
    (texts, types)
}

/// `{**registered, **message}`: the registered labels first, the message's
/// own values winning, as `make_registered_labels_middleware` merges them.
pub(crate) fn merge_under(registered: &Labels, message: &Labels) -> Labels {
    let mut merged: Labels = registered.clone();
    for (name, value) in message {
        merged.insert(name.clone(), value.clone());
    }
    merged
}

/// Python's truthiness check of `retry_on_error`: a string compares to
/// `"true"` without case, anything else by `bool()`.
pub(crate) fn label_flag(value: Option<&LabelValue>) -> Option<bool> {
    value.map(|value| match value {
        LabelValue::Str(text) => text.to_lowercase() == "true",
        LabelValue::Bool(flag) => *flag,
        LabelValue::Int(number) => *number != 0,
        LabelValue::Float(number) => *number != 0.0,
        LabelValue::Bytes(bytes) => !bytes.is_empty(),
        LabelValue::Repr(text) => !text.is_empty(),
        LabelValue::Json(json) => match json {
            Value::Null => false,
            Value::Array(items) => !items.is_empty(),
            Value::Object(entries) => !entries.is_empty(),
            _ => true,
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn python_int_accepts_what_int_accepts() {
        assert_eq!(parse_python_int(" 7 "), Some(7));
        assert_eq!(parse_python_int("-1_000"), Some(-1000));
        assert_eq!(parse_python_int("1__0"), None);
        assert_eq!(parse_python_int("x"), None);
        assert_eq!(parse_python_int(""), None);
    }

    #[test]
    fn flag_reads_like_python() {
        assert_eq!(label_flag(None), None);
        assert_eq!(label_flag(Some(&LabelValue::from("TRUE"))), Some(true));
        assert_eq!(label_flag(Some(&LabelValue::from(0))), Some(false));
        assert_eq!(
            label_flag(Some(&LabelValue::Json(Value::Null))),
            Some(false)
        );
    }
}
