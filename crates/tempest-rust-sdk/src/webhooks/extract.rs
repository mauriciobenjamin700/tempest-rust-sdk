//! The inbound side: Python's `verifier.dependency(...)` as an axum
//! extractor.

use std::fmt;
use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::{FromRequest, Request};
use axum::http::HeaderMap;
use axum::response::{IntoResponse, Response};

use super::WebhookSignatureVerifier;
use crate::core::{Clock, unix_clock};
use crate::exceptions::{AppError, UnauthorizedException, missing_extension};
use crate::python::{latin1, parse_float};

/// `detail` of the `401` for a refused delivery.
pub const INVALID_SIGNATURE_MESSAGE: &str = "Invalid webhook signature";

/// How old a timestamped delivery may be, in seconds, by default.
pub const DEFAULT_MAX_AGE_SECONDS: u64 = 300;

/// The keyword arguments of `verifier.dependency(...)`, plus the wall
/// clock of the freshness check.
#[derive(Clone)]
pub struct WebhookVerificationOptions {
    /// `detail` of the `401 UNAUTHORIZED`.
    pub error_message: String,
    /// Header carrying the delivery's unix timestamp (seconds). `None`
    /// skips the freshness check.
    ///
    /// The signature covers the body only, so a captured delivery stays
    /// valid forever; the timestamp bounds the window it can be replayed
    /// in. It is not signed either, so this stops opportunistic replay,
    /// not an attacker who rewrites the header. A provider that signs
    /// `timestamp.body` (Stripe) is verified with
    /// [`WebhookSignatureVerifier::verify`] over those bytes.
    pub timestamp_header: Option<String>,
    /// Allowed distance between the timestamp and now, in either
    /// direction (it absorbs clock skew).
    pub max_age_seconds: u64,
    /// The wall clock, seconds since the epoch ([`unix_time`](crate::core::unix_time)).
    pub clock: Clock,
}

impl Default for WebhookVerificationOptions {
    fn default() -> Self {
        Self {
            error_message: INVALID_SIGNATURE_MESSAGE.to_owned(),
            timestamp_header: None,
            max_age_seconds: DEFAULT_MAX_AGE_SECONDS,
            clock: unix_clock(),
        }
    }
}

impl fmt::Debug for WebhookVerificationOptions {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("WebhookVerificationOptions")
            .field("error_message", &self.error_message)
            .field("timestamp_header", &self.timestamp_header)
            .field("max_age_seconds", &self.max_age_seconds)
            .finish_non_exhaustive()
    }
}

/// The configuration [`VerifiedWebhook`] reads from the request
/// extensions (D15): the verifier and the dependency's options. Cheap to
/// clone.
///
/// ```
/// use axum::{Extension, Router, routing::post};
/// use tempest_rust_sdk::webhooks::{
///     VerifiedWebhook, WebhookSignatureVerifier, WebhookSignatureVerifierOptions,
///     WebhookVerification, WebhookVerificationOptions,
/// };
///
/// async fn paid(VerifiedWebhook(body): VerifiedWebhook) -> String {
///     format!("{} bytes", body.len())
/// }
///
/// let verifier = WebhookSignatureVerifier::new("whsec", WebhookSignatureVerifierOptions::default()).unwrap();
/// let verification = WebhookVerification::new(
///     verifier,
///     WebhookVerificationOptions {
///         timestamp_header: Some("X-Webhook-Timestamp".to_owned()),
///         ..WebhookVerificationOptions::default()
///     },
/// );
/// let app: Router = Router::new()
///     .route("/hooks/payments", post(paid))
///     .layer(Extension(verification));
/// ```
#[derive(Debug, Clone)]
pub struct WebhookVerification {
    inner: Arc<(WebhookSignatureVerifier, WebhookVerificationOptions)>,
}

impl WebhookVerification {
    /// Verify with `verifier`, configured by `options`.
    #[must_use]
    pub fn new(verifier: WebhookSignatureVerifier, options: WebhookVerificationOptions) -> Self {
        Self {
            inner: Arc::new((verifier, options)),
        }
    }

    /// The verifier.
    #[must_use]
    pub fn verifier(&self) -> &WebhookSignatureVerifier {
        &self.inner.0
    }

    /// The options in use.
    #[must_use]
    pub fn options(&self) -> &WebhookVerificationOptions {
        &self.inner.1
    }

    /// Check a delivery: the signature header, then the timestamp when one
    /// is required.
    ///
    /// # Errors
    ///
    /// `401 UNAUTHORIZED` with [`WebhookVerificationOptions::error_message`]
    /// when the signature is missing, empty or wrong, or the timestamp is
    /// missing, unparseable or out of the window.
    pub fn check(&self, headers: &HeaderMap, body: &[u8]) -> Result<(), AppError> {
        let (verifier, options) = &*self.inner;
        let signature: String = header(headers, verifier.header_name());
        let fresh = || {
            options.timestamp_header.as_deref().is_none_or(|name| {
                timestamp_is_fresh(
                    &header(headers, name),
                    options.max_age_seconds,
                    (options.clock)(),
                )
            })
        };
        if signature.is_empty() || !verifier.verify(body, &signature) || !fresh() {
            return Err(UnauthorizedException {
                message: Some(options.error_message.clone()),
                ..UnauthorizedException::default()
            }
            .into());
        }
        Ok(())
    }
}

/// The first value of `name`, read as Latin-1, or `""`: FastAPI's
/// `Header(default="")`.
fn header(headers: &HeaderMap, name: &str) -> String {
    headers
        .get(name)
        .map(|value| latin1(value.as_bytes()))
        .unwrap_or_default()
}

/// Whether `raw` is a unix timestamp within `max_age_seconds` of `now`, in
/// either direction. Missing, unparseable, `nan` and `inf` are not fresh;
/// the parse is Python's `float()`.
fn timestamp_is_fresh(raw: &str, max_age_seconds: u64, now: f64) -> bool {
    if raw.is_empty() {
        return false;
    }
    #[expect(
        clippy::cast_precision_loss,
        reason = "a window of more than 2^53 seconds is not a window"
    )]
    let window: f64 = max_age_seconds as f64;
    parse_float(raw).is_some_and(|sent_at| (now - sent_at).abs() <= window)
}

/// The raw body of a delivery whose signature (and, when required,
/// timestamp) checked out: the bytes Python's dependency returns, for the
/// handler to parse itself.
///
/// Reads the configuration from a [`WebhookVerification`] extension;
/// without one the request fails with `500`. The body goes through axum's
/// `Bytes` extractor, so the router's `DefaultBodyLimit` applies.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedWebhook(pub Bytes);

impl<S: Send + Sync> FromRequest<S> for VerifiedWebhook {
    type Rejection = Response;

    async fn from_request(request: Request, state: &S) -> Result<Self, Self::Rejection> {
        let Some(verification) = request.extensions().get::<WebhookVerification>().cloned() else {
            return Err(missing_extension("WebhookVerification").into_response());
        };
        let headers: HeaderMap = request.headers().clone();
        let body: Bytes = Bytes::from_request(request, state)
            .await
            .map_err(IntoResponse::into_response)?;
        verification
            .check(&headers, &body)
            .map_err(IntoResponse::into_response)?;
        Ok(Self(body))
    }
}
