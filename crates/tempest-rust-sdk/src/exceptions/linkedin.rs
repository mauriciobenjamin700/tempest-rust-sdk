//! What LinkedIn's refusals answer: the `LinkedIn*Exception` classes of
//! `tempest_fastapi_sdk.exceptions.integration`.
//!
//! A `401` or `403` from LinkedIn is a `502` here: the caller of this
//! service is authenticated, it is the LinkedIn token that is not, and a
//! `401` would make a client drop its own session. Tokens and secrets are
//! never in the message or `details`.

use serde_json::Value;

use crate::exceptions::{AppException, Details};

/// `Display`, `Error` and `IntoResponse` of an exception written by hand.
macro_rules! exception_glue {
    ($($name:ident),+) => {$(
        impl std::fmt::Display for $name {
            fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str(&AppException::message(self))
            }
        }

        impl std::error::Error for $name {}

        impl axum::response::IntoResponse for $name {
            fn into_response(self) -> axum::response::Response {
                crate::exceptions::AppError::from(self).into_response()
            }
        }
    )+};
}

exception_glue!(
    LinkedInApiException,
    LinkedInUnauthorizedException,
    LinkedInForbiddenException,
    LinkedInRateLimitException
);

/// The `details` every class of the family sends.
fn details_of(
    status: Option<u16>,
    reason: Option<&str>,
    service_error_code: Option<i64>,
    retry_after: Option<f64>,
) -> Details {
    let mut details: Details = Details::new();
    details.insert("status".to_owned(), Value::from(status));
    details.insert("reason".to_owned(), Value::from(reason));
    if let Some(code) = service_error_code {
        details.insert("service_error_code".to_owned(), Value::from(code));
    }
    if let Some(seconds) = retry_after {
        details.insert("retry_after".to_owned(), Value::from(seconds));
    }
    details
}

/// `reason`, or the class's own when it is absent or empty.
fn reason_or<'a>(reason: Option<&'a str>, default: &'a str) -> Option<&'a str> {
    reason.filter(|reason| !reason.is_empty()).or(Some(default))
}

/// 502: LinkedIn refused a call, or could not be reached.
///
/// ```
/// use tempest_rust_sdk::exceptions::{AppError, LinkedInApiException};
///
/// let error: AppError = LinkedInApiException {
///     upstream_status: Some(500),
///     reason: Some("upstream_error".to_owned()),
///     ..LinkedInApiException::default()
/// }
/// .into();
/// assert_eq!(
///     error.envelope(),
///     r#"{"detail":"LinkedIn refused the request","code":"LINKEDIN_API_ERROR","details":{"status":500,"reason":"upstream_error"}}"#,
/// );
/// ```
#[derive(Debug, Clone, Default, PartialEq)]
pub struct LinkedInApiException {
    /// LinkedIn's HTTP status, `None` when no response arrived. Sent as
    /// `details.status`, `null` included.
    pub upstream_status: Option<u16>,
    /// LinkedIn's error code, or the SDK's name for the failure. Sent as
    /// `details.reason`, `null` included.
    pub reason: Option<String>,
    /// LinkedIn's `serviceErrorCode`.
    pub service_error_code: Option<i64>,
    /// Seconds of the `Retry-After` header.
    pub retry_after: Option<f64>,
    /// Overrides the message.
    pub message: Option<String>,
}

impl AppException for LinkedInApiException {
    const STATUS_CODE: u16 = 502;
    const CODE: &'static str = "LINKEDIN_API_ERROR";
    const MESSAGE: &'static str = "LinkedIn refused the request";
    const SUMMARY: &'static str = "Raised when LinkedIn's API or OAuth endpoint refuses a call.";

    fn details_example() -> Details {
        details_of(Some(500), Some("upstream_error"), None, None)
    }

    fn message(&self) -> String {
        self.message
            .clone()
            .unwrap_or_else(|| Self::MESSAGE.to_owned())
    }

    fn details(&self) -> Details {
        details_of(
            self.upstream_status,
            self.reason.as_deref(),
            self.service_error_code,
            self.retry_after,
        )
    }
}

/// 502: LinkedIn answered `401`, the token is invalid or expired.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LinkedInUnauthorizedException {
    /// LinkedIn's error code. `None` sends `"unauthorized"`.
    pub reason: Option<String>,
    /// LinkedIn's `serviceErrorCode`.
    pub service_error_code: Option<i64>,
    /// Overrides the message.
    pub message: Option<String>,
}

impl AppException for LinkedInUnauthorizedException {
    const STATUS_CODE: u16 = 502;
    const CODE: &'static str = "LINKEDIN_UNAUTHORIZED";
    const MESSAGE: &'static str = "LinkedIn rejected or expired the access token";
    const SUMMARY: &'static str =
        "Raised when LinkedIn answers ``401`` (invalid or expired token).";

    fn details_example() -> Details {
        Self::default().details()
    }

    fn message(&self) -> String {
        self.message
            .clone()
            .unwrap_or_else(|| Self::MESSAGE.to_owned())
    }

    fn details(&self) -> Details {
        details_of(
            Some(401),
            reason_or(self.reason.as_deref(), "unauthorized"),
            self.service_error_code,
            None,
        )
    }
}

/// 502: LinkedIn answered `403`, a scope or a permission is missing.
///
/// Usually a company page without `w_organization_social` approved, or an
/// author the token's owner cannot post as.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LinkedInForbiddenException {
    /// LinkedIn's error code. `None` sends `"forbidden"`.
    pub reason: Option<String>,
    /// LinkedIn's `serviceErrorCode`.
    pub service_error_code: Option<i64>,
    /// Overrides the message.
    pub message: Option<String>,
}

impl AppException for LinkedInForbiddenException {
    const STATUS_CODE: u16 = 502;
    const CODE: &'static str = "LINKEDIN_FORBIDDEN";
    const MESSAGE: &'static str =
        "LinkedIn denied the request due to missing permissions or scopes";
    const SUMMARY: &'static str =
        "Raised when LinkedIn answers ``403`` (missing scope or permission).";

    fn details_example() -> Details {
        Self::default().details()
    }

    fn message(&self) -> String {
        self.message
            .clone()
            .unwrap_or_else(|| Self::MESSAGE.to_owned())
    }

    fn details(&self) -> Details {
        details_of(
            Some(403),
            reason_or(self.reason.as_deref(), "forbidden"),
            self.service_error_code,
            None,
        )
    }
}

/// 503: LinkedIn answered `429`, its rate limit was reached.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct LinkedInRateLimitException {
    /// LinkedIn's error code. `None` sends `"rate_limited"`.
    pub reason: Option<String>,
    /// LinkedIn's `serviceErrorCode`.
    pub service_error_code: Option<i64>,
    /// Seconds LinkedIn asked to wait, when its `Retry-After` is a number.
    pub retry_after: Option<f64>,
    /// Overrides the message.
    pub message: Option<String>,
}

impl AppException for LinkedInRateLimitException {
    const STATUS_CODE: u16 = 503;
    const CODE: &'static str = "LINKEDIN_RATE_LIMITED";
    const MESSAGE: &'static str = "LinkedIn rate limit reached; try again later";
    const SUMMARY: &'static str = "Raised when LinkedIn answers ``429`` (rate limit exceeded).";

    fn details_example() -> Details {
        Self {
            retry_after: Some(60.0),
            ..Self::default()
        }
        .details()
    }

    fn message(&self) -> String {
        self.message
            .clone()
            .unwrap_or_else(|| Self::MESSAGE.to_owned())
    }

    fn details(&self) -> Details {
        details_of(
            Some(429),
            reason_or(self.reason.as_deref(), "rate_limited"),
            self.service_error_code,
            self.retry_after,
        )
    }
}
