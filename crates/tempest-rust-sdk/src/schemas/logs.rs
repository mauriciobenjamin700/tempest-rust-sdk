//! Schemas of the structured log-reading endpoint.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// One structured record of a JSON log file.
///
/// The core fields of the formatter, whitespace-stripped, plus every other
/// key of the record in `extra` (Pydantic's `extra="allow"`), serialized
/// after them in the record's order.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LogEntrySchema {
    /// ISO-8601 UTC timestamp (`...Z`).
    pub timestamp: String,
    /// Level name (`INFO`, `ERROR`).
    pub level: String,
    /// Name of the logger that emitted the record.
    pub logger: String,
    /// The formatted message.
    pub message: String,
    /// Correlation id, when the record carries one.
    pub request_id: Option<String>,
    /// Formatted traceback, when the record carried `exc_info`.
    pub exception: Option<String>,
    /// Every other key of the record, verbatim.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

fn required(record: &Map<String, Value>, key: &str) -> Option<String> {
    match record.get(key)? {
        Value::String(text) => Some(text.trim().to_owned()),
        _ => None,
    }
}

fn optional(record: &Map<String, Value>, key: &str) -> Result<Option<String>, ()> {
    match record.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(text)) => Ok(Some(text.trim().to_owned())),
        Some(_) => Err(()),
    }
}

impl LogEntrySchema {
    /// Validate a record as Pydantic validates `LogEntrySchema`: the four
    /// core fields must be strings and `request_id` / `exception` strings or
    /// absent. `None` for a record that does not fit.
    #[must_use]
    pub fn from_record(record: &Map<String, Value>) -> Option<Self> {
        const FIELDS: [&str; 6] = [
            "timestamp",
            "level",
            "logger",
            "message",
            "request_id",
            "exception",
        ];
        Some(Self {
            timestamp: required(record, "timestamp")?,
            level: required(record, "level")?,
            logger: required(record, "logger")?,
            message: required(record, "message")?,
            request_id: optional(record, "request_id").ok()?,
            exception: optional(record, "exception").ok()?,
            extra: record
                .iter()
                .filter(|(key, _)| !FIELDS.contains(&key.as_str()))
                .map(|(key, value)| (key.clone(), value.clone()))
                .collect(),
        })
    }
}

/// What a truncate request emptied: the file names, in the order they were
/// processed, each followed by the backups deleted next to it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LogFilesClearedSchema {
    /// Names of the files truncated (or deleted, for backups).
    #[serde(default)]
    pub cleared: Vec<String>,
}
