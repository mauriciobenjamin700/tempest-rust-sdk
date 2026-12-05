//! The seams an alert travels through: who sends it and who receives it.
//!
//! Traits and a closure type, so a service plugs in its own channel (push,
//! a chat webhook) or its own recipient source without touching the
//! notifier.

use std::sync::Arc;

use super::schemas::AlertSchema;
use crate::core::{BoxError, BoxFuture};

/// What an SDK component needs from a mailer to write to an admin.
///
/// The SDK's e-mail utility implements it; so does a fake in a test.
pub trait AdminMailer: Send + Sync {
    /// Send one plain-text message to `to`.
    fn send<'a>(
        &'a self,
        to: &'a [String],
        subject: &'a str,
        body: &'a str,
    ) -> BoxFuture<'a, Result<(), BoxError>>;
}

/// Delivers one alert to a list of recipients.
///
/// [`EmailAlertChannel`](super::EmailAlertChannel) is the SDK's
/// implementation. An `Err` here is logged and swallowed by
/// [`AlertNotifier`](super::AlertNotifier): the alert is the side effect of
/// an error, and must never become a second one.
pub trait AlertChannel: Send + Sync {
    /// Deliver `alert` to `recipients`, never empty: the notifier skips
    /// the call when nobody is configured.
    fn send<'a>(
        &'a self,
        alert: &'a AlertSchema,
        recipients: &'a [String],
    ) -> BoxFuture<'a, Result<(), BoxError>>;
}

/// Resolves who receives an alert, at the moment one is sent.
///
/// Called only after deduplication admitted the alert, so a source that
/// reads the database is queried once per delivery, not once per error.
/// An empty list means "nobody": the alert is dropped with a warning in
/// the log. See [`static_recipients`](super::static_recipients).
pub type AlertRecipientsProvider =
    Arc<dyn Fn() -> BoxFuture<'static, Result<Vec<String>, BoxError>> + Send + Sync>;
