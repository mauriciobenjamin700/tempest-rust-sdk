//! The 503s of an integration that is switched off or cannot be reached.
//!
//! Port of the e-mail half of `tempest_fastapi_sdk.exceptions.integration`.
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
