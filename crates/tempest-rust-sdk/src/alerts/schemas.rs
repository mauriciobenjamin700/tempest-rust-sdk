//! What an alert carries from the place that failed to the channel.

use std::fmt;

use chrono::{DateTime, Utc};
use indexmap::IndexMap;
use serde::Serialize;
use serde_json::Value;

use crate::schemas::input::{InputErrors, min_length};
use crate::schemas::{Loc, ValidateError};

/// Where a critical failure came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AlertSourceEnum {
    /// `api_server_error`: a `5xx` the API answered.
    ApiServerError,
    /// `app_error`: a report the client application sent.
    AppError,
}

impl AlertSourceEnum {
    /// The member's value, as Python's `str()` writes it.
    #[must_use]
    pub const fn value(self) -> &'static str {
        match self {
            Self::ApiServerError => "api_server_error",
            Self::AppError => "app_error",
        }
    }
}

impl fmt::Display for AlertSourceEnum {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.value())
    }
}

/// One critical failure, already redacted, ready for a channel.
///
/// Built by [`server_error_alert`](super::server_error_alert); a service
/// may build its own with [`new`](Self::new) for a failure the SDK does not
/// see (a task, a consumer).
///
/// Nothing here is redacted by the schema itself: whoever builds one
/// decides what goes in, and the SDK's builder leaves out headers, query
/// string, body and client address.
///
/// Serializes as Python's `model_dump(mode="json")`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AlertSchema {
    /// Where it came from.
    pub source: AlertSourceEnum,
    /// Deduplication key. Two alerts with the same fingerprint inside one
    /// window produce one delivery. Never empty.
    pub fingerprint: String,
    /// One line, used as the e-mail subject.
    pub title: String,
    /// The redacted error message.
    pub summary: String,
    /// Labelled context lines (route, status, request id...), in order.
    pub details: IndexMap<String, String>,
    /// `file:line in function` frames, innermost last; never source lines
    /// nor locals.
    pub traceback: Vec<String>,
    /// The deployment the failure happened in; filled from the notifier
    /// when `None`.
    pub environment: Option<String>,
    /// When the alert was built, UTC.
    #[serde(with = "crate::schemas::utc_datetime")]
    pub occurred_at: DateTime<Utc>,
    /// Occurrences of the same fingerprint that were not delivered since
    /// the previous delivery. Set by the notifier.
    pub suppressed: u64,
}

impl AlertSchema {
    /// An alert built now, with no details, traceback or environment.
    ///
    /// ```
    /// use tempest_rust_sdk::alerts::{AlertSchema, AlertSourceEnum};
    ///
    /// let alert: AlertSchema = AlertSchema::new(
    ///     AlertSourceEnum::ApiServerError,
    ///     "nightly-import",
    ///     "Nightly import failed",
    ///     "3 files rejected",
    /// )
    /// .unwrap();
    /// assert_eq!(alert.suppressed, 0);
    /// assert!(AlertSchema::new(AlertSourceEnum::AppError, "", "t", "s").is_err());
    /// ```
    ///
    /// # Errors
    ///
    /// Pydantic's `string_too_short` at `fingerprint` when it is empty.
    pub fn new(
        source: AlertSourceEnum,
        fingerprint: impl Into<String>,
        title: impl Into<String>,
        summary: impl Into<String>,
    ) -> Result<Self, ValidateError> {
        let fingerprint: String = fingerprint.into();
        let mut errors: InputErrors = InputErrors::default();
        let valid: bool = min_length(
            &fingerprint,
            1,
            &[Loc::Key("fingerprint".to_owned())],
            &Value::from(fingerprint.as_str()),
            &mut errors,
        );
        errors.finish(valid.then(|| Self {
            source,
            fingerprint,
            title: title.into(),
            summary: summary.into(),
            details: IndexMap::new(),
            traceback: Vec::new(),
            environment: None,
            occurred_at: Utc::now(),
            suppressed: 0,
        }))
    }
}
