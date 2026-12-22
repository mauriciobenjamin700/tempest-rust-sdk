//! Verify a Stripe delivery and hand the route a typed event.
//!
//! ```text
//! Stripe-Signature: t=1737052800,v1=5257a869e7ecebeda32affa62cdca3fa...
//! ```
//!
//! The signed payload is **not** the body: it is `"{t}.{body}"`. And a
//! delivery older than the tolerance is refused even with a perfect
//! signature, or a captured one could be replayed forever.

use std::fmt;
#[cfg(feature = "api")]
use std::sync::Arc;

use axum::body::Bytes;
#[cfg(feature = "api")]
use axum::extract::{FromRequest, Request};
#[cfg(feature = "api")]
use axum::response::{IntoResponse, Response};
use serde_json::{Map, Value};

use super::events::StripeEvent;
#[cfg(feature = "api")]
use crate::core::{Clock, unix_clock};
#[cfg(feature = "api")]
use crate::exceptions::{AppError, UnauthorizedException, missing_extension};
use crate::integrations::timestamped;
pub use crate::integrations::timestamped::VerifySignatureOptions;
#[cfg(feature = "api")]
use crate::python::latin1;
use crate::python::str_value;
#[cfg(feature = "api")]
use crate::python::strip;
use crate::webhooks::WebhookConfigError;

/// Header carrying the timestamp and one signature per active secret.
pub const STRIPE_SIGNATURE_HEADER: &str = "Stripe-Signature";

/// How far from now a delivery's timestamp may be: five minutes, the value
/// Stripe's own libraries use.
pub const DEFAULT_TOLERANCE_SECONDS: u64 = timestamped::TOLERANCE_SECONDS;

/// A verified Stripe delivery.
///
/// Behind `api`, a handler takes it as an argument: the extractor checks the
/// signature with the [`StripeWebhookVerification`] layered on the route.
#[derive(Clone, PartialEq)]
pub struct StripeWebhookEvent {
    /// The `type` exactly as delivered.
    pub event_type: String,
    /// The typed event; `None` for a type added after this release.
    pub event: Option<StripeEvent>,
    /// Stripe's `evt_...` id. Deduplicate on it: Stripe repeats a delivery
    /// until it is answered `2xx`.
    pub event_id: String,
    /// The decoded body, empty when it is not a JSON object.
    pub payload: Map<String, Value>,
    /// `data.object`, the resource the event is about.
    pub data_object: Map<String, Value>,
    /// The raw body, byte for byte.
    pub body: Bytes,
}

impl fmt::Debug for StripeWebhookEvent {
    /// The type and the id: the payload can carry a client secret.
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("StripeWebhookEvent")
            .field("event_type", &self.event_type)
            .field("event", &self.event)
            .field("event_id", &self.event_id)
            .finish_non_exhaustive()
    }
}

/// Split a `Stripe-Signature` header into its timestamp and every `v1`
/// signature: there is more than one while a secret is being rotated.
#[must_use]
pub fn parse_signature_header(header: &str) -> (Option<i64>, Vec<String>) {
    timestamped::parse_header(header)
}

/// Check a delivery against the endpoint's signing secret (`whsec_...`).
///
/// `body` is the raw request body: re-serializing it breaks the signature.
/// True when the timestamp is inside the window and at least one signature
/// matches, compared in constant time. A blank secret never verifies.
#[must_use]
pub fn verify_signature(
    body: &[u8],
    header: &str,
    secret: &str,
    options: VerifySignatureOptions,
) -> bool {
    timestamped::verify(body, parse_signature_header(header), secret, options)
}

/// Build the header Stripe would send for `body` at `timestamp`, for tests.
///
/// # Errors
///
/// [`WebhookConfigError`] when the secret is blank.
pub fn sign_payload(
    body: &[u8],
    secret: &str,
    timestamp: i64,
) -> Result<String, WebhookConfigError> {
    timestamped::sign(body, secret, timestamp)
}

/// Decode a verified body.
///
/// A body that is not a JSON object gives an event with empty fields: it
/// verified, so it came from Stripe, and refusing what the provider
/// considers sent only makes it come back.
#[must_use]
pub fn parse_event(body: &[u8]) -> StripeWebhookEvent {
    let payload: Map<String, Value> = serde_json::from_slice(body).unwrap_or_default();
    let text = |name: &str| -> String {
        payload
            .get(name)
            .filter(|value| !value.is_null())
            .map(str_value)
            .unwrap_or_default()
    };
    let event_type: String = text("type");
    StripeWebhookEvent {
        event: StripeEvent::from_value(&event_type),
        event_type,
        event_id: text("id"),
        data_object: payload
            .get("data")
            .and_then(|data| data.get("object"))
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default(),
        payload,
        body: Bytes::copy_from_slice(body),
    }
}

/// The keyword arguments of [`StripeWebhookVerification::new`].
#[cfg(feature = "api")]
#[derive(Clone)]
pub struct StripeWebhookVerificationOptions {
    /// Replay window, in seconds; `0` disables it.
    pub tolerance_seconds: u64,
    /// Message of the `401`.
    pub error_message: String,
    /// Wall clock for the window, in seconds since the epoch.
    pub clock: Clock,
}

#[cfg(feature = "api")]
impl Default for StripeWebhookVerificationOptions {
    fn default() -> Self {
        Self {
            tolerance_seconds: DEFAULT_TOLERANCE_SECONDS,
            error_message: "Invalid Stripe webhook signature".to_owned(),
            clock: unix_clock(),
        }
    }
}

#[cfg(feature = "api")]
impl fmt::Debug for StripeWebhookVerificationOptions {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("StripeWebhookVerificationOptions")
            .field("tolerance_seconds", &self.tolerance_seconds)
            .field("error_message", &self.error_message)
            .finish_non_exhaustive()
    }
}

/// What the [`StripeWebhookEvent`] extractor verifies with, layered on the
/// route as an `Extension`: Python's `make_stripe_webhook_dependency`.
#[cfg(feature = "api")]
#[derive(Clone)]
pub struct StripeWebhookVerification {
    inner: Arc<(String, StripeWebhookVerificationOptions)>,
}

#[cfg(feature = "api")]
impl fmt::Debug for StripeWebhookVerification {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("StripeWebhookVerification")
            .field("secret", &"***")
            .field("options", &self.inner.1)
            .finish()
    }
}

#[cfg(feature = "api")]
impl StripeWebhookVerification {
    /// Verify with the endpoint's signing secret. It is **per endpoint**: a
    /// test and a live endpoint have two.
    ///
    /// # Errors
    ///
    /// [`WebhookConfigError`] when the secret is blank, so an unset variable
    /// fails at boot.
    pub fn new(
        secret: &str,
        options: StripeWebhookVerificationOptions,
    ) -> Result<Self, WebhookConfigError> {
        if strip(secret).is_empty() {
            return Err(WebhookConfigError(
                "a non-empty Stripe webhook signing secret is required".to_owned(),
            ));
        }
        Ok(Self {
            inner: Arc::new((secret.to_owned(), options)),
        })
    }

    /// Verify and decode a delivery whose [`STRIPE_SIGNATURE_HEADER`] is
    /// `header`, empty when it was not sent.
    ///
    /// # Errors
    ///
    /// `401 UNAUTHORIZED` when the signature is missing, malformed, outside
    /// the window or made with another secret.
    pub fn verify(&self, body: &[u8], header: &str) -> Result<StripeWebhookEvent, AppError> {
        let (secret, options) = &*self.inner;
        let window: VerifySignatureOptions = VerifySignatureOptions {
            tolerance_seconds: options.tolerance_seconds,
            now: Some((options.clock)()),
        };
        if verify_signature(body, header, secret, window) {
            return Ok(parse_event(body));
        }
        Err(UnauthorizedException {
            message: Some(options.error_message.clone()),
            ..UnauthorizedException::default()
        }
        .into())
    }
}

#[cfg(feature = "api")]
impl<S: Send + Sync> FromRequest<S> for StripeWebhookEvent {
    type Rejection = Response;

    async fn from_request(request: Request, state: &S) -> Result<Self, Self::Rejection> {
        let Some(verification) = request
            .extensions()
            .get::<StripeWebhookVerification>()
            .cloned()
        else {
            return Err(missing_extension("StripeWebhookVerification").into_response());
        };
        let header: String = request
            .headers()
            .get(STRIPE_SIGNATURE_HEADER)
            .map(|value| latin1(value.as_bytes()))
            .unwrap_or_default();
        let body: Bytes = Bytes::from_request(request, state)
            .await
            .map_err(IntoResponse::into_response)?;
        verification
            .verify(&body, &header)
            .map_err(IntoResponse::into_response)
    }
}
