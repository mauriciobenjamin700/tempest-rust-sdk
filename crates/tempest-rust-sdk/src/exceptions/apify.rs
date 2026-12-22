//! The 502 of the Apify integration: `ApifyRequestException` of
//! `tempest_fastapi_sdk.exceptions.integration`.

use serde_json::Value;

use crate::exceptions::{AppException, Details};

/// 502: an Apify actor run failed, over HTTP or by answering invalid data.
///
/// Every failure of `ApifyClient` is this exception, never an empty list,
/// so the caller chooses between retrying, recording the item's error and
/// stopping the batch. The API token is never in the message or `details`.
///
/// ```
/// use tempest_rust_sdk::exceptions::{ApifyRequestException, AppError};
///
/// let error: AppError = ApifyRequestException {
///     upstream_status: Some(401),
///     actor_id: Some("apify~instagram-scraper".to_owned()),
///     ..ApifyRequestException::default()
/// }
/// .into();
/// assert_eq!(
///     error.envelope(),
///     r#"{"detail":"Apify refused the request","code":"APIFY_REQUEST_FAILED","details":{"status":401,"actor_id":"apify~instagram-scraper"}}"#,
/// );
/// ```
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ApifyRequestException {
    /// Apify's HTTP status, `None` when no response arrived. Sent as
    /// `details.status`, `null` included.
    pub upstream_status: Option<u16>,
    /// The normalized actor that was called.
    pub actor_id: Option<String>,
    /// Short detail of the response or of the transport failure. Sent as
    /// `details.detail`.
    pub upstream_detail: Option<String>,
    /// Overrides the message.
    pub message: Option<String>,
}

impl AppException for ApifyRequestException {
    const STATUS_CODE: u16 = 502;
    const CODE: &'static str = "APIFY_REQUEST_FAILED";
    const MESSAGE: &'static str = "Apify refused the request";
    const SUMMARY: &'static str =
        "Raised when an Apify actor request fails over HTTP or returns invalid data.";

    fn details_example() -> Details {
        Self {
            upstream_status: Some(401),
            actor_id: Some("apify~instagram-scraper".to_owned()),
            upstream_detail: Some("user-or-token-not-found".to_owned()),
            message: None,
        }
        .details()
    }

    fn message(&self) -> String {
        self.message
            .clone()
            .unwrap_or_else(|| Self::MESSAGE.to_owned())
    }

    fn details(&self) -> Details {
        let mut details: Details = Details::new();
        details.insert("status".to_owned(), Value::from(self.upstream_status));
        if let Some(actor_id) = &self.actor_id {
            details.insert("actor_id".to_owned(), Value::from(actor_id.as_str()));
        }
        if let Some(detail) = &self.upstream_detail {
            details.insert("detail".to_owned(), Value::from(detail.as_str()));
        }
        details
    }
}

impl std::fmt::Display for ApifyRequestException {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&AppException::message(self))
    }
}

impl std::error::Error for ApifyRequestException {}

impl axum::response::IntoResponse for ApifyRequestException {
    fn into_response(self) -> axum::response::Response {
        crate::exceptions::AppError::from(self).into_response()
    }
}
