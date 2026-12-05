//! Turn a failed request into an [`AlertSchema`].
//!
//! What goes in is decided here, and so is what stays out. Never in an
//! alert: request headers, query string, body, client address and the
//! concrete path. The error message goes through a [`RedactionPolicy`].

use crate::encoding::sha256_hex;

#[cfg(feature = "api")]
use std::collections::HashSet;
#[cfg(feature = "api")]
use std::sync::{Arc, LazyLock};

#[cfg(feature = "api")]
use chrono::Utc;
#[cfg(feature = "api")]
use indexmap::IndexMap;

#[cfg(feature = "api")]
use super::notifier::AlertNotifier;
#[cfg(feature = "api")]
use super::schemas::{AlertSchema, AlertSourceEnum};
#[cfg(feature = "api")]
use crate::api::{ServerError, ServerErrorCallback};
#[cfg(feature = "api")]
use crate::core::{BoxError, RedactionPolicy};

/// Longest summary an alert carries, in characters; a stack trace sent as
/// message is cut.
pub const ALERT_SUMMARY_MAX_LENGTH: usize = 2000;

/// Route label when the request matched no route (a middleware failed, or
/// nothing was routed).
pub const UNMATCHED_ROUTE: &str = "<unmatched>";

/// Hash `parts` into a short, stable deduplication key: the first 16 hex
/// digits of the SHA-256 of the parts joined by `\x1f`.
///
/// ```
/// use tempest_rust_sdk::alerts::fingerprint_of;
///
/// assert_eq!(fingerprint_of(&["app", "android", "E42", "1.2.3"]).len(), 16);
/// ```
#[must_use]
pub fn fingerprint_of(parts: &[&str]) -> String {
    let mut digest: String = sha256_hex(&parts.join("\x1f"));
    digest.truncate(16);
    digest
}

/// Shorten `text` to `limit` characters, marking the cut.
#[cfg(feature = "api")]
fn cut(text: &str, limit: usize) -> String {
    match text.char_indices().nth(limit) {
        None => text.to_owned(),
        Some((index, _)) => format!("{}...[truncated]", &text[..index]),
    }
}

#[cfg(feature = "api")]
static DEFAULT_POLICY: LazyLock<RedactionPolicy> = LazyLock::new(RedactionPolicy::default);

/// The keyword arguments of [`server_error_alert`].
#[cfg(feature = "api")]
#[derive(Debug, Clone, Default)]
pub struct ServerErrorAlertOptions {
    /// Scrubs the message; `None` uses the SDK defaults (e-mail, bearer,
    /// JWT, `key=value` secrets).
    pub policy: Option<RedactionPolicy>,
}

/// Build the alert for a `5xx` the API answered.
///
/// The fingerprint is error kind + method + route template, so the same
/// bug on the same route deduplicates, while the same error on a different
/// route is a different alert. The concrete path stays out: it holds
/// identifiers, and it would split one defect into one fingerprint per id.
///
/// ```
/// use tempest_rust_sdk::alerts::{AlertSchema, ServerErrorAlertOptions, server_error_alert};
/// use tempest_rust_sdk::api::ServerError;
///
/// let error = ServerError {
///     method: "GET".to_owned(),
///     path: "/users/42".to_owned(),
///     route: Some("/users/{user_id}".to_owned()),
///     status: 500,
///     kind: "panic".to_owned(),
///     message: "token=abc leaked".to_owned(),
///     request_id: None,
/// };
/// let alert: AlertSchema = server_error_alert(&error, &ServerErrorAlertOptions::default());
/// assert_eq!(alert.title, "500 GET /users/{user_id}: panic");
/// assert_eq!(alert.summary, "token=[REDACTED] leaked");
/// ```
#[cfg(feature = "api")]
#[must_use]
pub fn server_error_alert(error: &ServerError, options: &ServerErrorAlertOptions) -> AlertSchema {
    let scrub: &RedactionPolicy = options.policy.as_ref().unwrap_or(&DEFAULT_POLICY);
    let route: &str = error
        .route
        .as_deref()
        .filter(|route| !route.is_empty())
        .unwrap_or(UNMATCHED_ROUTE);
    let method: &str = &error.method;
    let kind: &str = &error.kind;
    let message: String = scrub.redact_text(&error.message);
    let mut details: IndexMap<String, String> = IndexMap::from([
        ("status".to_owned(), error.status.to_string()),
        ("method".to_owned(), method.to_owned()),
        ("route".to_owned(), route.to_owned()),
        ("exception".to_owned(), kind.to_owned()),
    ]);
    if let Some(request_id) = error.request_id.as_deref().filter(|id| !id.is_empty()) {
        details.insert("request_id".to_owned(), request_id.to_owned());
    }
    AlertSchema {
        source: AlertSourceEnum::ApiServerError,
        fingerprint: fingerprint_of(&["api", kind, method, route]),
        title: format!("{} {method} {route}: {kind}", error.status),
        summary: cut(
            if message.is_empty() { kind } else { &message },
            ALERT_SUMMARY_MAX_LENGTH,
        ),
        details,
        traceback: Vec::new(),
        environment: None,
        occurred_at: Utc::now(),
        suppressed: 0,
    }
}

/// The keyword arguments of [`make_server_error_alert`].
#[cfg(feature = "api")]
#[derive(Debug, Clone, Default)]
pub struct MakeServerErrorAlertOptions {
    /// Statuses that alert; `None` (default) alerts on every `5xx` the
    /// handlers report.
    pub statuses: Option<HashSet<u16>>,
    /// Scrubs the message.
    pub policy: Option<RedactionPolicy>,
}

/// Build the `on_server_error` callback that alerts on a `5xx`.
///
/// Pass the result as
/// [`ExceptionHandlerOptions::on_server_error`](crate::api::ExceptionHandlerOptions::on_server_error).
/// It runs after the response was built, on its own task, and never fails:
/// the notifier logs what goes wrong.
#[cfg(feature = "api")]
#[must_use]
pub fn make_server_error_alert(
    notifier: AlertNotifier,
    options: MakeServerErrorAlertOptions,
) -> ServerErrorCallback {
    let alert_options: Arc<ServerErrorAlertOptions> = Arc::new(ServerErrorAlertOptions {
        policy: options.policy,
    });
    let statuses: Option<Arc<HashSet<u16>>> = options.statuses.map(Arc::new);
    Arc::new(move |error: ServerError| {
        let notifier: AlertNotifier = notifier.clone();
        let alert_options: Arc<ServerErrorAlertOptions> = Arc::clone(&alert_options);
        let statuses: Option<Arc<HashSet<u16>>> = statuses.clone();
        Box::pin(async move {
            if statuses
                .as_ref()
                .is_some_and(|allowed| !allowed.contains(&error.status))
            {
                return Ok::<(), BoxError>(());
            }
            notifier
                .notify(server_error_alert(&error, &alert_options))
                .await;
            Ok(())
        })
    })
}
