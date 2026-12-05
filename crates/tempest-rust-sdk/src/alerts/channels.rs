//! The SDK's alert channel: a plain-text e-mail.

use std::fmt;
use std::sync::Arc;

use super::protocols::{AdminMailer, AlertChannel};
use super::schemas::AlertSchema;
use crate::core::{BoxError, BoxFuture, DEFAULT_ALERT_SUBJECT_PREFIX};

/// The keyword arguments of [`EmailAlertChannel::new`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EmailAlertChannelOptions {
    /// Prepended to every subject (`ALERT_SUBJECT_PREFIX`). Default:
    /// [`DEFAULT_ALERT_SUBJECT_PREFIX`].
    pub subject_prefix: String,
}

impl Default for EmailAlertChannelOptions {
    fn default() -> Self {
        Self {
            subject_prefix: DEFAULT_ALERT_SUBJECT_PREFIX.to_owned(),
        }
    }
}

/// Send each alert as one plain-text e-mail through an [`AdminMailer`].
///
/// Plain text on purpose: the body carries an exception message, and
/// rendering it as HTML would turn an attacker-shaped message into markup
/// in an admin's inbox.
///
/// ```
/// use std::sync::Arc;
/// use tempest_rust_sdk::alerts::{
///     AdminMailer, AlertSchema, AlertSourceEnum, EmailAlertChannel, EmailAlertChannelOptions,
/// };
/// use tempest_rust_sdk::core::{BoxError, BoxFuture};
///
/// struct Discard;
///
/// impl AdminMailer for Discard {
///     fn send<'a>(&'a self, _to: &'a [String], _subject: &'a str, _body: &'a str) -> BoxFuture<'a, Result<(), BoxError>> {
///         Box::pin(async { Ok(()) })
///     }
/// }
///
/// let channel = EmailAlertChannel::new(Arc::new(Discard), EmailAlertChannelOptions::default());
/// let mut alert = AlertSchema::new(AlertSourceEnum::ApiServerError, "f", "500 GET /x: panic", "boom").unwrap();
/// alert.environment = Some("production".to_owned());
/// assert_eq!(channel.subject(&alert), "[ALERT] [production] 500 GET /x: panic");
/// ```
#[derive(Clone)]
pub struct EmailAlertChannel {
    mailer: Arc<dyn AdminMailer>,
    /// Prepended to every subject.
    pub subject_prefix: String,
}

impl fmt::Debug for EmailAlertChannel {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("EmailAlertChannel")
            .field("subject_prefix", &self.subject_prefix)
            .finish_non_exhaustive()
    }
}

impl EmailAlertChannel {
    /// A channel that sends through `mailer`.
    #[must_use]
    pub fn new(mailer: Arc<dyn AdminMailer>, options: EmailAlertChannelOptions) -> Self {
        Self {
            mailer,
            subject_prefix: options.subject_prefix,
        }
    }

    /// The subject line: `<prefix> [<environment>] <title>`, empty parts
    /// left out, every `\n` turned into a space.
    #[must_use]
    pub fn subject(&self, alert: &AlertSchema) -> String {
        let environment: Option<String> = alert
            .environment
            .as_deref()
            .filter(|environment| !environment.is_empty())
            .map(|environment| format!("[{environment}]"));
        [
            Some(self.subject_prefix.as_str()),
            environment.as_deref(),
            Some(alert.title.as_str()),
        ]
        .into_iter()
        .flatten()
        .filter(|part| !part.is_empty())
        .collect::<Vec<&str>>()
        .join(" ")
        .replace('\n', " ")
    }

    /// The plain-text body: summary, labelled details, held-back count and
    /// frames.
    #[must_use]
    pub fn body(&self, alert: &AlertSchema) -> String {
        let mut lines: Vec<String> = vec![
            alert.title.clone(),
            String::new(),
            alert.summary.clone(),
            String::new(),
            format!("source: {}", alert.source),
        ];
        if let Some(environment) = alert
            .environment
            .as_deref()
            .filter(|value| !value.is_empty())
        {
            lines.push(format!("environment: {environment}"));
        }
        lines.push(format!(
            "occurred_at: {}",
            python_isoformat(&alert.occurred_at)
        ));
        lines.extend(
            alert
                .details
                .iter()
                .map(|(label, value)| format!("{label}: {value}")),
        );
        lines.push(format!("fingerprint: {}", alert.fingerprint));
        if alert.suppressed > 0 {
            lines.push(format!(
                "suppressed: {} earlier occurrence(s) of this fingerprint were not e-mailed",
                alert.suppressed
            ));
        }
        if !alert.traceback.is_empty() {
            lines.extend([String::new(), "traceback (innermost last):".to_owned()]);
            lines.extend(alert.traceback.iter().map(|frame| format!("  {frame}")));
        }
        lines.join("\n") + "\n"
    }
}

/// A UTC datetime as Python's `datetime.isoformat()` writes an aware one:
/// `+00:00`, and six fraction digits only when there is a fraction.
fn python_isoformat(value: &chrono::DateTime<chrono::Utc>) -> String {
    let formatted: String = crate::schemas::format_utc(value);
    format!("{}+00:00", formatted.trim_end_matches('Z'))
}

impl AlertChannel for EmailAlertChannel {
    fn send<'a>(
        &'a self,
        alert: &'a AlertSchema,
        recipients: &'a [String],
    ) -> BoxFuture<'a, Result<(), BoxError>> {
        Box::pin(async move {
            let subject: String = self.subject(alert);
            let body: String = self.body(alert);
            self.mailer.send(recipients, &subject, &body).await
        })
    }
}
