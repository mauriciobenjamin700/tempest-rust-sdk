//! The errors of an integration that is switched off, cannot be reached or
//! refuses a call.
//!
//! Port of `tempest_fastapi_sdk.exceptions.integration`: e-mail, places,
//! Google Drive and `WhatsApp`. Apify and `LinkedIn` have their own modules.

use crate::exceptions::{AppException, Details, MessageParams};
use crate::python::repr_str;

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

/// 502: Google Drive, or Google's token endpoint, refused a call.
///
/// The Google Drive upload backend raises it for every answer it does not
/// retry, and once its retries are spent. `details` carries the HTTP
/// `status` (`null` when the server was never reached) and Google's
/// `reason`. Neither the access token, the signed assertion nor the private
/// key ever appears in the message.
///
/// ```
/// use tempest_rust_sdk::{AppError, GoogleDriveException};
///
/// let error: AppError = GoogleDriveException {
///     upstream_status: Some(403),
///     reason: Some("insufficientFilePermissions".to_owned()),
///     message: None,
/// }
/// .into();
/// assert_eq!(error.status_code, 502);
/// assert_eq!(
///     error.envelope(),
///     r#"{"detail":"Google Drive refused the request","code":"GOOGLE_DRIVE_ERROR","details":{"status":403,"reason":"insufficientFilePermissions"}}"#,
/// );
/// ```
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GoogleDriveException {
    /// Google's HTTP status, or `None` when the request got no answer.
    pub upstream_status: Option<u16>,
    /// Google's machine-readable reason.
    pub reason: Option<String>,
    /// Overrides the message. Redact it first when it quotes an upstream
    /// body.
    pub message: Option<String>,
}

impl AppException for GoogleDriveException {
    const STATUS_CODE: u16 = 502;
    const CODE: &'static str = "GOOGLE_DRIVE_ERROR";
    const MESSAGE: &'static str = "Google Drive refused the request";
    const SUMMARY: &'static str =
        "Raised when Google Drive, or Google's token endpoint, refuses a call.";

    fn details_example() -> Details {
        drive_details(Some(403), Some("insufficientFilePermissions"))
    }

    fn message(&self) -> String {
        self.message
            .clone()
            .unwrap_or_else(|| Self::MESSAGE.to_owned())
    }

    fn details(&self) -> Details {
        drive_details(self.upstream_status, self.reason.as_deref())
    }
}

/// The `status` and `reason` every Google Drive error answers.
fn drive_details(status: Option<u16>, reason: Option<&str>) -> Details {
    let mut details: Details = Details::new();
    details.insert("status".to_owned(), status.into());
    details.insert("reason".to_owned(), reason.into());
    details
}

impl std::fmt::Display for GoogleDriveException {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&AppException::message(self))
    }
}

impl std::error::Error for GoogleDriveException {}

impl axum::response::IntoResponse for GoogleDriveException {
    fn into_response(self) -> axum::response::Response {
        crate::exceptions::AppError::from(self).into_response()
    }
}

/// 502: the configured Drive folder answered `404`.
///
/// Drive answers `404 notFound` both for a folder id that does not exist
/// and for one the service account cannot see, so the message says to share
/// the folder with the account. Python makes it a subclass of
/// [`GoogleDriveException`]; its `details` start with the same two keys.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GoogleDriveFolderNotFoundException {
    /// The configured folder id.
    pub folder_id: String,
    /// The service account's `client_email`, named in the message when
    /// known.
    pub principal_email: Option<String>,
}

impl AppException for GoogleDriveFolderNotFoundException {
    const STATUS_CODE: u16 = GoogleDriveException::STATUS_CODE;
    const CODE: &'static str = "GOOGLE_DRIVE_FOLDER_NOT_FOUND";
    const MESSAGE: &'static str = "The configured Google Drive folder was not found";
    const SUMMARY: &'static str = "Raised when the configured Drive folder answers ``404``.";

    fn details_example() -> Details {
        Self {
            folder_id: "1AbC...".to_owned(),
            principal_email: None,
        }
        .details()
    }

    fn message(&self) -> String {
        let who: &str = self
            .principal_email
            .as_deref()
            .filter(|email| !email.is_empty())
            .unwrap_or("the service account");
        format!(
            "Google Drive folder {} was not found or is not shared with {who}. Share the folder (or add the account as a member of the Shared Drive) with {who}, and check GOOGLE_DRIVE_FOLDER_ID.",
            repr_str(&self.folder_id)
        )
    }

    fn details(&self) -> Details {
        let mut details: Details = drive_details(Some(404), Some("notFound"));
        details.insert("folder_id".to_owned(), self.folder_id.clone().into());
        details
    }
}

impl std::fmt::Display for GoogleDriveFolderNotFoundException {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&AppException::message(self))
    }
}

impl std::error::Error for GoogleDriveFolderNotFoundException {}

impl axum::response::IntoResponse for GoogleDriveFolderNotFoundException {
    fn into_response(self) -> axum::response::Response {
        crate::exceptions::AppError::from(self).into_response()
    }
}

/// 502: the zap-api `202` answered a key whose send had already failed.
///
/// `ZapInbox::send_text` raises it when the `202` carries `status =
/// "failed"`: the `deduped` answer to a key whose outbox row the gateway
/// already gave up on. `details.idempotency_key` names that send. Reusing the
/// key returns the same failed row, so a real retry needs a fresh key.
#[derive(Debug, Clone, Default, PartialEq, Eq, crate::AppException)]
#[app_exception(
    code = "ZAP_SEND_FAILED",
    status = 502,
    message = "The WhatsApp gateway refused the message",
    summary = "Raised when the zap-api ``202`` answers a key whose send already failed.",
    details_example = r#"{"idempotency_key": "reply-ABCD1234"}"#
)]
pub struct ZapSendFailedException {
    /// The key the refused send went out with.
    pub idempotency_key: String,
}
