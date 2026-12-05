//! A Sentry `before_send` that redacts credentials by value.
//!
//! Sentry's scrubber hides a value by the **name of its key**. A credential
//! that has no key of its own passes through: with stack-frame variables
//! on, a request's headers show up in a frame's `vars` as a list of pairs,
//! and the bearer token reaches Sentry in clear text.
//! [`make_sentry_before_send`] builds a callback that runs a
//! [`RedactionPolicy`] over every string of the event, at any depth, in
//! place, so the event keeps its shape.
//!
//! Nothing here depends on the `sentry` crate, as the Python module does
//! not import `sentry_sdk`: the callback works on the event's JSON shape,
//! and [`SentryBeforeSend::redact`] round-trips any `serde` type, the
//! `sentry` crate's `Event` included.

use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

use super::redaction::{RedactionPolicy, RedactionPolicyOptions, SECRET_KEY_PATTERN};

/// The marker the default Sentry policy writes in place of a secret.
///
/// It is the text Sentry's own scrubber writes, so a value hidden by key
/// name and one hidden by value read the same in the Sentry UI.
pub const SENTRY_FILTERED: &str = "[Filtered]";

/// The top-level event key [`SentryBeforeSend`] leaves alone.
///
/// The Sentry SDKs put their annotations there, keyed by the path of the
/// annotated value. It carries no event data, and redacting it by key
/// would turn an annotation into a string.
pub const SENTRY_META_KEY: &str = "_meta";

/// What [`make_sentry_before_send`] returns: the policy a Sentry event goes
/// through before it leaves the process.
///
/// Redaction never drops an event: every method gives the event back.
#[derive(Debug, Clone)]
pub struct SentryBeforeSend {
    policy: RedactionPolicy,
}

impl SentryBeforeSend {
    /// The policy this callback applies.
    #[must_use]
    pub fn policy(&self) -> &RedactionPolicy {
        &self.policy
    }

    /// Redact `event` in place, leaving its top-level [`SENTRY_META_KEY`]
    /// alone.
    ///
    /// The `_meta` entry is taken out before the walk and put back **last**,
    /// which is where Python's `pop` and reinsertion leave it. A `null`
    /// `_meta` is not put back, as Python reads it as "absent".
    pub fn apply(&self, event: &mut Value) {
        let Value::Object(entries) = event else {
            self.policy.redact_in_place(event);
            return;
        };
        let meta: Option<Value> = entries.shift_remove(SENTRY_META_KEY);
        self.policy.redact_in_place(event);
        if let (Some(meta), Value::Object(entries)) = (meta, event)
            && !meta.is_null()
        {
            entries.insert(SENTRY_META_KEY.to_owned(), meta);
        }
    }

    /// The Python callback's signature: take the event, give it back
    /// redacted.
    #[must_use]
    pub fn call(&self, mut event: Value) -> Value {
        self.apply(&mut event);
        event
    }

    /// Redact any event type that goes through `serde`, such as the
    /// `sentry` crate's `Event`.
    ///
    /// The event is serialized to JSON, redacted with
    /// [`apply`](Self::apply), and read back. In a `before_send`, drop the
    /// event when this fails rather than send it unredacted:
    /// `before_send.redact(event).ok()`.
    ///
    /// ```
    /// use serde::{Deserialize, Serialize};
    /// use tempest_rust_sdk::core::make_sentry_before_send;
    ///
    /// #[derive(Serialize, Deserialize)]
    /// struct Event {
    ///     message: String,
    /// }
    ///
    /// let before_send = make_sentry_before_send(None);
    /// let event: Event = before_send
    ///     .redact(Event { message: "Authorization: Bearer abc123".to_owned() })
    ///     .unwrap();
    /// assert_eq!(event.message, "Authorization: [Filtered]");
    /// ```
    ///
    /// # Errors
    ///
    /// The `serde_json` error when the event does not serialize, or when
    /// the redacted JSON no longer fits the type (a non-string field under
    /// a sensitive key now holds the replacement text).
    pub fn redact<E: Serialize + DeserializeOwned>(
        &self,
        event: E,
    ) -> Result<E, serde_json::Error> {
        let mut value: Value = serde_json::to_value(event)?;
        self.apply(&mut value);
        serde_json::from_value(value)
    }
}

/// Build a Sentry `before_send` that redacts credentials by value.
///
/// Every string of the event (exception messages, breadcrumb messages,
/// frame `vars` at any depth, request data) goes through the policy's text
/// patterns and `key=value` rule, and every object key the policy deems
/// sensitive has its value replaced, through
/// [`RedactionPolicy::redact_in_place`]: no depth limit, the event changed
/// where it stands. The top-level [`SENTRY_META_KEY`] annotations are
/// skipped.
///
/// It runs after Sentry's own scrubber and adds to it.
///
/// `None` uses the default keys and patterns (e-mail, `Bearer`, JWT, the
/// SDK's capability URLs) plus [`SECRET_KEY_PATTERN`], written as
/// [`SENTRY_FILTERED`].
///
/// ```
/// use serde_json::{Value, json};
/// use tempest_rust_sdk::core::make_sentry_before_send;
///
/// let before_send = make_sentry_before_send(None);
/// let event: Value = before_send.call(json!({"message": "Authorization: Bearer abc123"}));
/// assert_eq!(event["message"], "Authorization: [Filtered]");
/// ```
#[must_use]
pub fn make_sentry_before_send(policy: Option<RedactionPolicy>) -> SentryBeforeSend {
    let policy: RedactionPolicy = policy.unwrap_or_else(|| {
        RedactionPolicy::new(RedactionPolicyOptions {
            extra_patterns: vec![SECRET_KEY_PATTERN.clone()],
            replacement: SENTRY_FILTERED.to_owned(),
            ..RedactionPolicyOptions::default()
        })
    });
    SentryBeforeSend { policy }
}
