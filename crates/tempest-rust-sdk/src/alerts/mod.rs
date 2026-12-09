//! E-mail the admins when the API answers a `5xx`.
//!
//! Three pieces, each replaceable:
//!
//! - [`AlertNotifier`] decides whether an alert goes out: one delivery per
//!   fingerprint per window, a per-source ceiling per window, never
//!   failing.
//! - [`EmailAlertChannel`] delivers it as plain text through any
//!   [`AdminMailer`]. Another [`AlertChannel`] (push, chat webhook) plugs in
//!   the same place.
//! - [`static_recipients`] (`ALERT_EMAILS`) or your own
//!   [`AlertRecipientsProvider`] says who.
//!
//! Wiring: [`make_server_error_alert`] (with the `api` feature) is the
//! `on_server_error` of
//! [`register_exception_handlers`](crate::api::register_exception_handlers).
//!
//! Always compiled, as the Python `alerts` package ships with the base
//! install; the part that reads a failed request needs `api`.

mod builders;
mod channels;
mod notifier;
mod protocols;
mod recipients;
mod schemas;

pub use builders::{
    ALERT_SUMMARY_MAX_LENGTH, AppErrorAlertOptions, UNMATCHED_ROUTE, app_error_alert,
    fingerprint_of,
};
#[cfg(feature = "api")]
pub use builders::{
    MakeServerErrorAlertOptions, ServerErrorAlertOptions, make_server_error_alert,
    server_error_alert,
};
pub use channels::{EmailAlertChannel, EmailAlertChannelOptions};
pub use notifier::{
    AlertConfigError, AlertNotifier, AlertNotifierOptions, SUPPRESSED_COUNT_TTL_SECONDS,
};
pub use protocols::{AdminMailer, AlertChannel, AlertRecipientsProvider};
#[cfg(feature = "db")]
pub use recipients::admin_recipients;
pub use recipients::static_recipients;
pub use schemas::{AlertSchema, AlertSourceEnum};

pub use crate::core::{
    DEFAULT_ALERT_MAX_PER_WINDOW, DEFAULT_ALERT_SUBJECT_PREFIX, DEFAULT_ALERT_WINDOW_SECONDS,
};
