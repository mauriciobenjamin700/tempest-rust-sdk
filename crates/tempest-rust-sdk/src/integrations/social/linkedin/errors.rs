//! What a LinkedIn call fails with, and the reading of LinkedIn's error
//! bodies: the port of `linkedin/_errors.py`.

use std::fmt;

use serde_json::Value;

use crate::exceptions::{
    AppError, IntegrationDisabledException, LinkedInApiException, LinkedInForbiddenException,
    LinkedInRateLimitException, LinkedInUnauthorizedException,
};
use crate::http_client::HttpResponse;
use crate::python::{is_truthy, parse_float, strip};
use crate::schemas::ValidateError;

/// Why a LinkedIn call failed.
///
/// Python raises subclasses of `LinkedInApiException`; here each one is a
/// variant, so a `match` tells them apart.
#[derive(Debug, Clone, PartialEq)]
pub enum LinkedInError {
    /// A refused argument: Python's `ValueError`, with its message. Nothing
    /// was sent. A `500` if it reaches a response.
    Invalid(String),
    /// The integration is off (`LINKEDIN_ENABLED=false`): a `503`.
    Disabled(IntegrationDisabledException),
    /// LinkedIn answered `401`: a `502`. Send the member through the consent
    /// screen again.
    Unauthorized(LinkedInUnauthorizedException),
    /// LinkedIn answered `403`: a `502`.
    Forbidden(LinkedInForbiddenException),
    /// LinkedIn answered `429`: a `503`.
    RateLimit(LinkedInRateLimitException),
    /// Any other refusal, a network failure or an unreadable answer: a
    /// `502`.
    Api(LinkedInApiException),
}

impl fmt::Display for LinkedInError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid(message) => formatter.write_str(message),
            Self::Disabled(error) => error.fmt(formatter),
            Self::Unauthorized(error) => error.fmt(formatter),
            Self::Forbidden(error) => error.fmt(formatter),
            Self::RateLimit(error) => error.fmt(formatter),
            Self::Api(error) => error.fmt(formatter),
        }
    }
}

impl std::error::Error for LinkedInError {}

impl From<LinkedInError> for AppError {
    /// The exception as it is; a refused argument as a logged `500`, as an
    /// unhandled Python exception.
    fn from(error: LinkedInError) -> Self {
        match error {
            LinkedInError::Invalid(message) => {
                tracing::error!(error = %message, "LinkedIn call refused");
                Self::default()
            }
            LinkedInError::Disabled(error) => error.into(),
            LinkedInError::Unauthorized(error) => error.into(),
            LinkedInError::Forbidden(error) => error.into(),
            LinkedInError::RateLimit(error) => error.into(),
            LinkedInError::Api(error) => error.into(),
        }
    }
}

impl axum::response::IntoResponse for LinkedInError {
    fn into_response(self) -> axum::response::Response {
        AppError::from(self).into_response()
    }
}

impl From<ValidateError> for LinkedInError {
    /// The first message, without Pydantic's prefix.
    fn from(error: ValidateError) -> Self {
        Self::Invalid(match error {
            ValidateError::Fields(items) => items
                .into_iter()
                .next()
                .map(|item| item.msg)
                .map(|msg| msg.strip_prefix("Value error, ").unwrap_or(&msg).to_owned())
                .unwrap_or_default(),
            ValidateError::App(error) => error.message,
        })
    }
}

/// A refused argument.
pub(super) fn invalid(message: &str) -> LinkedInError {
    LinkedInError::Invalid(message.to_owned())
}

/// Refuse the call when the integration is off.
pub(super) fn ensure_enabled(enabled: bool) -> Result<(), LinkedInError> {
    if enabled {
        Ok(())
    } else {
        Err(LinkedInError::Disabled(IntegrationDisabledException::new(
            "linkedin",
        )))
    }
}

/// A failure the SDK names itself. `status` is `None` when no response
/// arrived.
pub(super) fn api_error(status: Option<u16>, reason: &str, message: &str) -> LinkedInError {
    LinkedInError::Api(LinkedInApiException {
        upstream_status: status,
        reason: Some(reason.to_owned()),
        message: Some(message.to_owned()),
        ..LinkedInApiException::default()
    })
}

/// The first of `keys` Python would take in `body.get(a) or body.get(b)`,
/// when it is a string that is not blank.
fn text_of(body: &Value, keys: [&str; 2]) -> Option<String> {
    let first: Option<&Value> = body.get(keys[0]).filter(|value| is_truthy(value));
    first
        .or_else(|| body.get(keys[1]))
        .and_then(Value::as_str)
        .map(strip)
        .filter(|text| !text.is_empty())
        .map(str::to_owned)
}

/// The `Retry-After` header as seconds. A date, a negative or a
/// non-finite number is `None`.
fn retry_after(response: &HttpResponse) -> Option<f64> {
    parse_float(response.headers.get("retry-after")?.to_str().ok()?)
        .filter(|seconds| seconds.is_finite() && *seconds >= 0.0)
}

/// `response` when its status is `2xx`, otherwise the exception for it:
/// Python's `raise_for_linkedin_response`.
///
/// Reads both of LinkedIn's error bodies, the REST one (`code`,
/// `serviceErrorCode`, `message`) and the OAuth one (`error`,
/// `error_description`).
pub(super) fn checked(response: HttpResponse) -> Result<HttpResponse, LinkedInError> {
    if response.is_success() {
        return Ok(response);
    }
    let body: Value = response.json().unwrap_or_default();
    let reason: Option<String> = text_of(&body, ["code", "error"]);
    let service_error_code: Option<i64> = body.get("serviceErrorCode").and_then(Value::as_i64);
    let message: Option<String> = text_of(&body, ["message", "error_description"]);
    Err(match response.status {
        401 => LinkedInError::Unauthorized(LinkedInUnauthorizedException {
            reason,
            service_error_code,
            message,
        }),
        403 => LinkedInError::Forbidden(LinkedInForbiddenException {
            reason,
            service_error_code,
            message,
        }),
        429 => LinkedInError::RateLimit(LinkedInRateLimitException {
            reason,
            service_error_code,
            retry_after: retry_after(&response),
            message,
        }),
        status => LinkedInError::Api(LinkedInApiException {
            upstream_status: Some(status),
            reason: reason.or_else(|| Some("upstream_error".to_owned())),
            service_error_code,
            retry_after: None,
            message,
        }),
    })
}
