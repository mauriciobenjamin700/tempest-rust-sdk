//! The 429 exception.

use crate::exceptions::{AppException, Details};

/// 429: the caller exceeded a rate limit.
///
/// With `retry_after_seconds`, the response carries the `Retry-After`
/// header and the same value under `details.retry_after_seconds`, so a
/// client can back off without parsing headers. A value already present in
/// `details` or `headers` wins.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TooManyRequestsException {
    /// Overrides the default message. `None` or empty keeps it.
    pub message: Option<String>,
    /// Cooldown in seconds.
    pub retry_after_seconds: Option<u64>,
    /// Structured context, sent as `details`.
    pub details: Details,
    /// Extra HTTP headers, in order.
    pub headers: Vec<(String, String)>,
}

impl AppException for TooManyRequestsException {
    const STATUS_CODE: u16 = 429;
    const CODE: &'static str = "TOO_MANY_REQUESTS";
    const MESSAGE: &'static str = "Too many requests";
    const SUMMARY: &'static str = "Raised when a client exceeds a rate limit or attempt budget.";

    fn message(&self) -> String {
        self.message
            .clone()
            .unwrap_or_else(|| Self::MESSAGE.to_owned())
    }

    fn details(&self) -> Details {
        let mut details: Details = self.details.clone();
        if let Some(seconds) = self.retry_after_seconds {
            details
                .entry("retry_after_seconds")
                .or_insert_with(|| seconds.into());
        }
        details
    }

    fn headers(&self) -> Vec<(String, String)> {
        let mut headers: Vec<(String, String)> = self.headers.clone();
        if let Some(seconds) = self.retry_after_seconds
            && !headers.iter().any(|(name, _)| name == "Retry-After")
        {
            headers.push(("Retry-After".to_owned(), seconds.to_string()));
        }
        headers
    }
}

impl std::fmt::Display for TooManyRequestsException {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&AppException::message(self))
    }
}

impl std::error::Error for TooManyRequestsException {}

impl axum::response::IntoResponse for TooManyRequestsException {
    fn into_response(self) -> axum::response::Response {
        crate::exceptions::AppError::from(self).into_response()
    }
}
