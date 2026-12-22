//! The errors of an integration that is switched off, cannot be reached or
//! refuses a call.
//!
//! Port of `tempest_fastapi_sdk.exceptions.integration`: e-mail and places.
//! The exceptions of the other integrations (`WhatsApp`, Google Drive, Apify,
//! `LinkedIn`) arrive with the integration that raises them.

use crate::exceptions::{AppException, Details, MessageParams};

/// 503: code used an integration its `<NAME>_ENABLED` flag turned off.
///
/// A deployment that ships in phases boots with some integrations not
/// configured yet (`EMAIL_ENABLED=false`). Every SDK client built from
/// those settings answers each operation with this exception instead of
/// talking to a server that was never set up, so the failure is the same
/// `503` with the same `code` everywhere, never a silent no-op.
///
/// `details.integration` is the name `disabled_integrations()` lists
/// (`"email"`), also passed to the message catalog as `{integration}`.
///
/// ```
/// use tempest_rust_sdk::{AppError, IntegrationDisabledException};
///
/// let error: AppError = IntegrationDisabledException::new("email").into();
/// assert_eq!(error.status_code, 503);
/// assert_eq!(
///     error.envelope(),
///     r#"{"detail":"The email integration is disabled in this environment","code":"INTEGRATION_DISABLED","details":{"integration":"email"}}"#,
/// );
/// ```
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct IntegrationDisabledException {
    /// The integration that refused the call.
    pub integration: String,
    /// Overrides the message. `None` or empty names the integration.
    pub message: Option<String>,
}

impl IntegrationDisabledException {
    /// The exception for `integration`, with the default message.
    #[must_use]
    pub fn new(integration: impl Into<String>) -> Self {
        Self {
            integration: integration.into(),
            message: None,
        }
    }
}

impl AppException for IntegrationDisabledException {
    const STATUS_CODE: u16 = 503;
    const CODE: &'static str = "INTEGRATION_DISABLED";
    const MESSAGE: &'static str = "This integration is disabled in this environment";
    const SUMMARY: &'static str =
        "Raised when code uses an integration its ``<NAME>_ENABLED`` turned off.";

    fn details_example() -> Details {
        let mut details: Details = Details::new();
        details.insert("integration".to_owned(), "email".into());
        details
    }

    fn message(&self) -> String {
        match &self.message {
            Some(message) if !message.is_empty() => message.clone(),
            _ => format!(
                "The {} integration is disabled in this environment",
                self.integration
            ),
        }
    }

    fn details(&self) -> Details {
        let mut details: Details = Details::new();
        details.insert("integration".to_owned(), self.integration.clone().into());
        details
    }

    fn message_params(&self) -> MessageParams {
        MessageParams::from([("integration".to_owned(), self.integration.clone())])
    }
}

impl std::fmt::Display for IntegrationDisabledException {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&AppException::message(self))
    }
}

impl std::error::Error for IntegrationDisabledException {}

impl axum::response::IntoResponse for IntegrationDisabledException {
    fn into_response(self) -> axum::response::Response {
        crate::exceptions::AppError::from(self).into_response()
    }
}

/// 503: the SMTP server could not take a message.
///
/// Raised by `email::EmailUtils` for every transport failure: the host
/// does not resolve, the connection is refused or times out, the TLS
/// handshake fails, the server rejects the login or refuses the message.
/// The response carries no `details`: the host, the port and the recipient
/// are server-side facts, and the client can only retry later. The mailer
/// logs them once, with `tracing::error!`.
///
/// It is not [`IntegrationDisabledException`]: that one means the
/// deployment chose to run without e-mail, this one means e-mail is
/// configured and failed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, crate::AppException)]
#[app_exception(
    code = "EMAIL_UNAVAILABLE",
    status = 503,
    message = "The e-mail server could not be reached; try again later",
    summary = "Raised when the SMTP server could not take a message."
)]
pub struct EmailDeliveryException;

/// 502: the Google Places API refused a request or could not be reached.
///
/// Raised by `integrations::places::google_places::GooglePlacesClient` for
/// every answer that is not `2xx` (except the `404` of a lookup by id), a
/// transport failure, an open circuit and a body that is not a JSON object.
/// The API key is in neither the message nor the details, and Google's own
/// text is redacted before it is quoted.
///
/// ```
/// use tempest_rust_sdk::{AppError, GooglePlacesException};
///
/// let error: AppError = GooglePlacesException {
///     upstream_status: Some(403),
///     reason: Some("PERMISSION_DENIED".to_owned()),
///     message: None,
/// }
/// .into();
/// assert_eq!(
///     error.envelope(),
///     r#"{"detail":"Google Places refused the request","code":"GOOGLE_PLACES_ERROR","details":{"status":403,"reason":"PERMISSION_DENIED"}}"#,
/// );
/// ```
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GooglePlacesException {
    /// Google's HTTP status, `None` when no response arrived.
    pub upstream_status: Option<u16>,
    /// Google's error status or reason, or the kind of transport failure.
    pub reason: Option<String>,
    /// Overrides the default message. `None` keeps it.
    pub message: Option<String>,
}

impl AppException for GooglePlacesException {
    const STATUS_CODE: u16 = 502;
    const CODE: &'static str = "GOOGLE_PLACES_ERROR";
    const MESSAGE: &'static str = "Google Places refused the request";
    const SUMMARY: &'static str =
        "Raised when the Google Places API (New) v1 refuses a request or fails.";

    fn details_example() -> Details {
        Details::from_iter([
            ("status".to_owned(), 403.into()),
            ("reason".to_owned(), "PERMISSION_DENIED".into()),
        ])
    }

    fn message(&self) -> String {
        self.message
            .clone()
            .unwrap_or_else(|| Self::MESSAGE.to_owned())
    }

    fn details(&self) -> Details {
        Details::from_iter([
            ("status".to_owned(), self.upstream_status.into()),
            ("reason".to_owned(), self.reason.clone().into()),
        ])
    }
}

impl std::fmt::Display for GooglePlacesException {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&AppException::message(self))
    }
}

impl std::error::Error for GooglePlacesException {}

impl axum::response::IntoResponse for GooglePlacesException {
    fn into_response(self) -> axum::response::Response {
        crate::exceptions::AppError::from(self).into_response()
    }
}

/// 502: a job of the `gosom/google-maps-scraper` sidecar failed or timed out.
///
/// Raised by `integrations::places::gmaps_scraper::GmapsScraperClient` when
/// the sidecar reports `failed`, answers a job without its `id`, or does not
/// finish within `wait_seconds`.
///
/// ```
/// use tempest_rust_sdk::{AppError, GmapsScraperJobError};
///
/// let error: AppError = GmapsScraperJobError {
///     job_id: Some("job-1".to_owned()),
///     status: Some("pending".to_owned()),
///     ..GmapsScraperJobError::default()
/// }
/// .into();
/// assert_eq!(
///     error.envelope(),
///     r#"{"detail":"The Google Maps scraper job failed","code":"GMAPS_SCRAPER_JOB_ERROR","details":{"job_id":"job-1","status":"pending"}}"#,
/// );
/// ```
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GmapsScraperJobError {
    /// The sidecar's job id, when known.
    pub job_id: Option<String>,
    /// The last job status seen (`"failed"`, or `"pending"` on a timeout).
    pub status: Option<String>,
    /// What the sidecar said, or `"timeout"`. Left out of `details` when
    /// `None`.
    pub reason: Option<String>,
    /// Overrides the default message. `None` keeps it.
    pub message: Option<String>,
}

impl AppException for GmapsScraperJobError {
    const STATUS_CODE: u16 = 502;
    const CODE: &'static str = "GMAPS_SCRAPER_JOB_ERROR";
    const MESSAGE: &'static str = "The Google Maps scraper job failed";
    const SUMMARY: &'static str =
        "Raised when a ``gosom/google-maps-scraper`` job fails or times out.";

    fn details_example() -> Details {
        Details::from_iter([
            (
                "job_id".to_owned(),
                "550e8400-e29b-41d4-a716-446655440000".into(),
            ),
            ("status".to_owned(), "failed".into()),
            ("reason".to_owned(), "timeout".into()),
        ])
    }

    fn message(&self) -> String {
        self.message
            .clone()
            .unwrap_or_else(|| Self::MESSAGE.to_owned())
    }

    fn details(&self) -> Details {
        let mut details: Details = Details::from_iter([
            ("job_id".to_owned(), self.job_id.clone().into()),
            ("status".to_owned(), self.status.clone().into()),
        ]);
        if let Some(reason) = &self.reason {
            details.insert("reason".to_owned(), reason.clone().into());
        }
        details
    }
}

impl std::fmt::Display for GmapsScraperJobError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&AppException::message(self))
    }
}

impl std::error::Error for GmapsScraperJobError {}

impl axum::response::IntoResponse for GmapsScraperJobError {
    fn into_response(self) -> axum::response::Response {
        crate::exceptions::AppError::from(self).into_response()
    }
}
