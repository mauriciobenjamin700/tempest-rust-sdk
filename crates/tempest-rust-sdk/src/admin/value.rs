//! One column value as the panel reads, shows and writes it: the Python
//! object a mapped attribute holds.

use chrono::{DateTime, NaiveDate, NaiveTime, Utc};
use serde_json::Value as Json;
use uuid::Uuid;

use crate::python::{isoformat, repr_float, str_value};

/// A column value, typed as the Python attribute that holds it.
///
/// [`python_str`](Self::python_str) is Python's `str()` of that attribute,
/// what Jinja prints for `{{ value }}`.
#[derive(Debug, Clone, PartialEq)]
pub enum AdminValue {
    /// SQL `NULL`: Python's `None`.
    None,
    /// A boolean column.
    Bool(bool),
    /// An integer column.
    Int(i64),
    /// A floating point column.
    Float(f64),
    /// A text column.
    Text(String),
    /// A UUID column.
    Uuid(Uuid),
    /// A timezone-aware timestamp, in UTC.
    DateTime(DateTime<Utc>),
    /// A date column.
    Date(NaiveDate),
    /// A time column.
    Time(NaiveTime),
    /// A JSON column: the decoded document.
    Json(Json),
}

/// Python's `time.isoformat()`: microseconds only when non-zero.
pub(crate) fn time_isoformat(value: NaiveTime) -> String {
    let text: String = value.format("%H:%M:%S%.6f").to_string();
    text.strip_suffix(".000000")
        .map_or(text.clone(), str::to_owned)
}

impl AdminValue {
    /// Whether the value is `None`.
    #[must_use]
    pub const fn is_none(&self) -> bool {
        matches!(self, Self::None)
    }

    /// Python's `str(value)`.
    ///
    /// ```
    /// use tempest_rust_sdk::admin::AdminValue;
    ///
    /// assert_eq!(AdminValue::Bool(true).python_str(), "True");
    /// assert_eq!(AdminValue::Float(10.0).python_str(), "10.0");
    /// assert_eq!(AdminValue::Json(serde_json::json!({"a": [1, "b"]})).python_str(), "{'a': [1, 'b']}");
    /// ```
    #[must_use]
    pub fn python_str(&self) -> String {
        match self {
            Self::None => "None".to_owned(),
            Self::Bool(true) => "True".to_owned(),
            Self::Bool(false) => "False".to_owned(),
            Self::Int(value) => value.to_string(),
            Self::Float(value) => repr_float(*value),
            Self::Text(value) => value.clone(),
            Self::Uuid(value) => value.hyphenated().to_string(),
            Self::DateTime(value) => isoformat(value).replacen('T', " ", 1),
            Self::Date(value) => value.format("%Y-%m-%d").to_string(),
            Self::Time(value) => time_isoformat(*value),
            Self::Json(value) => str_value(value),
        }
    }

    /// Python's truthiness of the value.
    #[must_use]
    pub fn is_truthy(&self) -> bool {
        match self {
            Self::None => false,
            Self::Bool(value) => *value,
            Self::Int(value) => *value != 0,
            Self::Float(value) => *value != 0.0,
            Self::Text(value) => !value.is_empty(),
            Self::Json(value) => crate::python::is_truthy(value),
            Self::Uuid(_) | Self::DateTime(_) | Self::Date(_) | Self::Time(_) => true,
        }
    }
}
