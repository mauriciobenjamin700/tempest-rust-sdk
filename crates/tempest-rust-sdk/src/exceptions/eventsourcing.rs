//! The event store's optimistic-concurrency failure: the port of
//! `tempest_fastapi_sdk.exceptions.eventsourcing`.

use serde_json::{Value, json};

use crate::exceptions::{AppException, ConflictException, Details};
use crate::python::repr_str;

/// 409: an append's `expected_version` does not match the stream.
///
/// Someone else appended to the stream between the read that produced
/// `expected_version` and this append. The usual reaction is to reload the
/// aggregate and decide again; retrying the same append blindly would
/// discard the other writer's decision.
///
/// The message is the Python one, with the values as Python's `repr`
/// writes them: `Stream 'order-42' expected version 3, actual 4`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WrongExpectedVersionException {
    /// The stream the append targeted.
    pub stream_id: String,
    /// What the caller expected: a version number, or a
    /// `StreamStateEnum` value (`"no_stream"`, `"exists"`).
    pub expected_version: ExpectedVersionLabel,
    /// The stream's last version when the append was refused, or `None`
    /// when the stream does not exist.
    pub actual_version: Option<i64>,
}

/// An expected version as the error reports it: Python's `int | str`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExpectedVersionLabel {
    /// An exact version number.
    Version(i64),
    /// A stream state, by its plain value.
    State(&'static str),
}

impl ExpectedVersionLabel {
    /// The JSON value of `details.expected_version`.
    fn json(&self) -> Value {
        match self {
            Self::Version(version) => Value::from(*version),
            Self::State(state) => Value::from(*state),
        }
    }

    /// Python's `repr` of the value.
    fn repr(&self) -> String {
        match self {
            Self::Version(version) => version.to_string(),
            Self::State(state) => repr_str(state),
        }
    }
}

impl AppException for WrongExpectedVersionException {
    const STATUS_CODE: u16 = <ConflictException as AppException>::STATUS_CODE;
    const CODE: &'static str = "EVENTSOURCING_WRONG_EXPECTED_VERSION";
    const MESSAGE: &'static str = "The stream was changed by another writer";
    const SUMMARY: &'static str =
        "Raised when an append's `expected_version` does not match the stream.";

    fn details_example() -> Details {
        let mut details: Details = Details::new();
        details.insert("stream_id".to_owned(), json!("order-42"));
        details.insert("expected_version".to_owned(), json!(3));
        details.insert("actual_version".to_owned(), json!(4));
        details
    }

    fn message(&self) -> String {
        let actual: String = self
            .actual_version
            .map_or_else(|| "None".to_owned(), |version| version.to_string());
        format!(
            "Stream {} expected version {}, actual {actual}",
            repr_str(&self.stream_id),
            self.expected_version.repr()
        )
    }

    fn details(&self) -> Details {
        let mut details: Details = Details::new();
        details.insert("stream_id".to_owned(), json!(self.stream_id));
        details.insert("expected_version".to_owned(), self.expected_version.json());
        details.insert("actual_version".to_owned(), json!(self.actual_version));
        details
    }
}

impl std::fmt::Display for WrongExpectedVersionException {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&AppException::message(self))
    }
}

impl std::error::Error for WrongExpectedVersionException {}

impl axum::response::IntoResponse for WrongExpectedVersionException {
    fn into_response(self) -> axum::response::Response {
        crate::exceptions::AppError::from(self).into_response()
    }
}
