//! Authenticate a `RevenueCat` webhook and record it in the inbox.
//!
//! Port of `tempest_fastapi_sdk.integrations.subscriptions.revenuecat.webhooks`.
//!
//! Supports both `RevenueCat` authentication mechanisms:
//!
//! - The `Authorization` header value configured in the dashboard
//!   ([`verify_authorization`]);
//! - The opt-in `X-RevenueCat-Webhook-Signature: t=<ts>,v1=<hex>` HMAC-SHA256
//!   signature over `"<timestamp>.<raw_json_body>"` ([`verify_signature`]).
//!
//! With the `api` feature, [`RevenueCatWebhookVerification`] is layered as an
//! `Extension` and [`RevenueCatWebhookDelivery`] extracts and verifies the
//! request (D15). With `api` and `db`, [`make_revenuecat_webhook_router`]
//! authenticates, records the redacted event in a
//! [`WebhookInbox`](crate::db::WebhookInbox) keyed by `event.id`, and answers
//! `200` before any business logic runs.

#[cfg(feature = "api")]
use std::fmt;
#[cfg(feature = "api")]
use std::sync::Arc;

use axum::body::Bytes;
#[cfg(feature = "api")]
use axum::extract::{FromRequest, Request};
#[cfg(all(feature = "api", feature = "db"))]
use axum::http::StatusCode;
#[cfg(feature = "api")]
use axum::http::request::Parts;
#[cfg(feature = "api")]
use axum::response::{IntoResponse, Response};
#[cfg(all(feature = "api", feature = "db"))]
use axum::{Extension, Json, Router, extract::State, routing::post};
#[cfg(all(feature = "api", feature = "db"))]
use sea_orm::{ActiveModelBehavior, ActiveModelTrait, IntoActiveModel};
use serde::{Deserialize, Serialize};
#[cfg(all(feature = "api", feature = "db"))]
use uuid::Uuid;

use super::events::RevenueCatEventTypeEnum;
use super::schemas::RevenueCatWebhook;
use crate::core::unix_time;
#[cfg(all(feature = "api", feature = "db"))]
use crate::core::{BoxError, BoxFuture};
#[cfg(feature = "api")]
use crate::core::{Clock, unix_clock};
#[cfg(all(feature = "api", feature = "db"))]
use crate::db::{BaseWebhookEventModel, WebhookInbox};
use crate::exceptions::ValidationException;
#[cfg(feature = "api")]
use crate::exceptions::{AppError, UnauthorizedException, missing_extension};
#[cfg(feature = "api")]
use crate::python::latin1;
use crate::python::{compare_digest, is_python_whitespace, strip};
use crate::webhooks::{
    WebhookConfigError, WebhookSignatureVerifier, WebhookSignatureVerifierOptions,
};

/// `provider` value the router records events under in the inbox.
pub const REVENUECAT_PROVIDER: &str = "revenuecat";

/// Header carrying the value configured in the `RevenueCat` dashboard.
pub const REVENUECAT_AUTHORIZATION_HEADER: &str = "Authorization";

/// Header carrying `t=<timestamp>,v1=<hex>` when HMAC signing is enabled.
pub const REVENUECAT_SIGNATURE_HEADER: &str = "X-RevenueCat-Webhook-Signature";

/// Accepted distance between `t` and now, in seconds (`RevenueCat`'s 5 minutes).
pub const DEFAULT_SIGNATURE_TOLERANCE_SECONDS: u64 = 300;

/// Default `detail` of the `401 UNAUTHORIZED` response when credentials fail.
#[cfg(feature = "api")]
pub const INVALID_REVENUECAT_CREDENTIALS_MESSAGE: &str = "Invalid RevenueCat webhook credentials";

/// Strip whitespace and one leading `Bearer ` (any ASCII case), matching
/// Python's `_without_bearer`.
fn without_bearer(value: &str) -> &str {
    let trimmed: &str = strip(value);
    let Some(split_at) = trimmed.find(is_python_whitespace) else {
        if trimmed.eq_ignore_ascii_case("bearer") {
            return "";
        }
        return trimmed;
    };
    let head: &str = &trimmed[..split_at];
    if head.eq_ignore_ascii_case("bearer") {
        strip(&trimmed[split_at..])
    } else {
        trimmed
    }
}

/// Whether a resolved secret holds a value after removing whitespace and an
/// optional `Bearer ` prefix.
#[cfg(feature = "api")]
fn is_configured(secret: &str) -> bool {
    !without_bearer(secret).is_empty()
}

/// Check the `Authorization` header against the configured dashboard value.
///
/// Accepts the value with or without a `Bearer ` prefix on either side.
/// Returns `true` only when `secret` is non-empty and the header matches it
/// in constant time.
#[must_use]
pub fn verify_authorization(header: &str, secret: &str) -> bool {
    let expected: &str = without_bearer(secret);
    if expected.is_empty() {
        return false;
    }
    compare_digest(without_bearer(header).as_bytes(), expected.as_bytes())
}

/// Parse a decimal integer as Python's `int(text)` does for a header field.
fn parse_python_i64(value: &str) -> Option<i64> {
    let trimmed: &str = strip(value);
    let (sign, rest): (&str, &str) = match trimmed.as_bytes().first() {
        Some(b'+') => ("", &trimmed[1..]),
        Some(b'-') => ("-", &trimmed[1..]),
        _ => ("", trimmed),
    };
    if rest.is_empty()
        || rest.starts_with('_')
        || rest.ends_with('_')
        || rest.contains("__")
        || !rest
            .bytes()
            .all(|byte| byte.is_ascii_digit() || byte == b'_')
    {
        return None;
    }
    let normalized: String = format!("{sign}{}", rest.replace('_', ""));
    normalized.parse::<i64>().ok()
}

/// Split `X-RevenueCat-Webhook-Signature` into its timestamp and `v1` values.
///
/// Returns `(timestamp, signatures)`: `t` as an integer (`None` when absent
/// or not an integer) and every non-empty `v1` value in header order.
#[must_use]
pub fn parse_signature_header(header: &str) -> (Option<i64>, Vec<String>) {
    let mut timestamp: Option<i64> = None;
    let mut signatures: Vec<String> = Vec::new();
    for part in header.split(',') {
        let trimmed: &str = strip(part);
        let (key, value): (&str, &str) = trimmed.split_once('=').unwrap_or((trimmed, ""));
        if key == "t" {
            timestamp = parse_python_i64(value);
        } else if key == "v1" && !value.is_empty() {
            signatures.push(value.to_owned());
        }
    }
    (timestamp, signatures)
}

/// Build the `X-RevenueCat-Webhook-Signature` header `RevenueCat` would send
/// for `body` at `timestamp`.
///
/// # Errors
///
/// [`WebhookConfigError`] when `secret` is empty or whitespace-only, matching
/// [`WebhookSignatureVerifier::new`].
pub fn sign_payload(
    body: &[u8],
    secret: &str,
    timestamp: i64,
) -> Result<String, WebhookConfigError> {
    let verifier: WebhookSignatureVerifier =
        WebhookSignatureVerifier::new(secret, WebhookSignatureVerifierOptions::default())?;
    let mut signed: Vec<u8> = format!("{timestamp}.").into_bytes();
    signed.extend_from_slice(body);
    Ok(format!("t={timestamp},v1={}", verifier.expected(&signed)))
}

/// Options for [`verify_signature`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct VerifySignatureOptions {
    /// Maximum `|now - t|` in seconds. `0` disables the replay window.
    pub tolerance_seconds: u64,
    /// Current epoch seconds; `None` reads the wall clock ([`unix_time`]).
    pub now: Option<f64>,
}

impl Default for VerifySignatureOptions {
    fn default() -> Self {
        Self {
            tolerance_seconds: DEFAULT_SIGNATURE_TOLERANCE_SECONDS,
            now: None,
        }
    }
}

/// Check an HMAC-signed `RevenueCat` delivery against `body` (raw bytes).
///
/// Returns `true` only when `secret` is non-empty, `t` is inside the window
/// (when `tolerance_seconds > 0`), and at least one `v1` matches in constant
/// time.
#[must_use]
pub fn verify_signature(
    body: &[u8],
    header: &str,
    secret: &str,
    options: VerifySignatureOptions,
) -> bool {
    if strip(secret).is_empty() {
        return false;
    }
    let (timestamp, signatures): (Option<i64>, Vec<String>) = parse_signature_header(header);
    let Some(timestamp) = timestamp else {
        return false;
    };
    if signatures.is_empty() {
        return false;
    }
    if options.tolerance_seconds > 0 {
        let current: f64 = options.now.unwrap_or_else(unix_time);
        #[expect(
            clippy::cast_precision_loss,
            reason = "timestamps and tolerance windows fit well within f64 mantissa precision"
        )]
        let distance: f64 = (current - timestamp as f64).abs();
        #[expect(
            clippy::cast_precision_loss,
            reason = "a tolerance window of more than 2^53 seconds is not a window"
        )]
        let limit: f64 = options.tolerance_seconds as f64;
        if !distance.is_finite() || distance > limit {
            return false;
        }
    }
    let Ok(verifier) =
        WebhookSignatureVerifier::new(secret, WebhookSignatureVerifierOptions::default())
    else {
        return false;
    };
    let mut signed: Vec<u8> = format!("{timestamp}.").into_bytes();
    signed.extend_from_slice(body);
    let expected: String = verifier.expected(&signed);
    signatures
        .iter()
        .any(|candidate| compare_digest(expected.as_bytes(), candidate.as_bytes()))
}

/// Decode an authenticated body into [`RevenueCatWebhook`].
///
/// # Errors
///
/// [`ValidationException`] (`422`) when the body is not valid JSON or lacks a
/// non-empty `event.id` or `event.type`.
pub fn parse_webhook(body: &[u8]) -> Result<RevenueCatWebhook, ValidationException> {
    serde_json::from_slice::<RevenueCatWebhook>(body).map_err(|_| ValidationException {
        message: Some("RevenueCat webhook body is not a valid event".to_owned()),
        ..ValidationException::default()
    })
}

/// An authenticated, parsed `RevenueCat` webhook delivery.
///
/// With the `api` feature, implements [`FromRequest`] reading
/// [`RevenueCatWebhookVerification`] from the request extensions (D15).
#[derive(Debug, Clone, PartialEq)]
pub struct RevenueCatWebhookDelivery {
    /// The parsed webhook body.
    pub webhook: RevenueCatWebhook,
    /// The event type as a documented enum member, or `None` for an unknown
    /// type.
    pub event_type: Option<RevenueCatEventTypeEnum>,
    /// The raw request body, byte for byte.
    pub body: Bytes,
}

/// What [`make_revenuecat_webhook_router`] answers `RevenueCat`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RevenueCatWebhookAck {
    /// `true` for the first delivery of this event, `false` for a repeat.
    pub recorded: bool,
    /// `RevenueCat`'s event id.
    pub event_id: String,
}

/// Configuration error when building [`RevenueCatWebhookVerification`] or
/// [`make_revenuecat_webhook_router`] with neither `secret` nor
/// `signing_secret`.
#[cfg(feature = "api")]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RevenueCatWebhookConfigError(pub String);

#[cfg(feature = "api")]
impl fmt::Display for RevenueCatWebhookConfigError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

#[cfg(feature = "api")]
impl std::error::Error for RevenueCatWebhookConfigError {}

/// A webhook secret, or a function reading it per request (rotation,
/// multi-tenant): Python's `SecretSource`.
#[cfg(feature = "api")]
#[derive(Clone)]
pub enum SecretSource {
    /// A fixed secret string.
    Static(String),
    /// A closure resolving the secret from the inbound request parts.
    Dynamic(Arc<dyn Fn(&Parts) -> String + Send + Sync>),
}

#[cfg(feature = "api")]
impl SecretSource {
    /// Build a per-request secret reader.
    #[must_use]
    pub fn dynamic(reader: impl Fn(&Parts) -> String + Send + Sync + 'static) -> Self {
        Self::Dynamic(Arc::new(reader))
    }

    /// Resolve the secret for this request.
    #[must_use]
    pub fn resolve(&self, parts: &Parts) -> String {
        match self {
            Self::Static(value) => value.clone(),
            Self::Dynamic(reader) => reader(parts),
        }
    }
}

#[cfg(feature = "api")]
impl fmt::Debug for SecretSource {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Static(_) => formatter.write_str("SecretSource::Static(\"***\")"),
            Self::Dynamic(_) => formatter.write_str("SecretSource::Dynamic(<fn>)"),
        }
    }
}

#[cfg(feature = "api")]
impl From<String> for SecretSource {
    fn from(value: String) -> Self {
        Self::Static(value)
    }
}

#[cfg(feature = "api")]
impl From<&str> for SecretSource {
    fn from(value: &str) -> Self {
        Self::Static(value.to_owned())
    }
}

/// Options for [`RevenueCatWebhookVerification::new`].
#[cfg(feature = "api")]
#[derive(Clone)]
pub struct RevenueCatWebhookVerificationOptions {
    /// The HMAC signing secret, when signing is enabled. `None` or a value
    /// resolving to empty skips the signature check.
    pub signing_secret: Option<SecretSource>,
    /// Signature timestamp window in seconds (`0` disables replay protection).
    pub tolerance_seconds: u64,
    /// `detail` of the `401 UNAUTHORIZED` response.
    pub error_message: String,
    /// Wall clock for the timestamp check, in seconds since the epoch.
    pub clock: Clock,
}

#[cfg(feature = "api")]
impl Default for RevenueCatWebhookVerificationOptions {
    fn default() -> Self {
        Self {
            signing_secret: None,
            tolerance_seconds: DEFAULT_SIGNATURE_TOLERANCE_SECONDS,
            error_message: INVALID_REVENUECAT_CREDENTIALS_MESSAGE.to_owned(),
            clock: unix_clock(),
        }
    }
}

#[cfg(feature = "api")]
impl fmt::Debug for RevenueCatWebhookVerificationOptions {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("RevenueCatWebhookVerificationOptions")
            .field("signing_secret", &self.signing_secret)
            .field("tolerance_seconds", &self.tolerance_seconds)
            .field("error_message", &self.error_message)
            .finish_non_exhaustive()
    }
}

/// Shared verification configuration placed in a route's `Extension` for the
/// [`RevenueCatWebhookDelivery`] extractor (D15): the Rust translation of
/// `make_revenuecat_webhook_dependency`.
#[cfg(feature = "api")]
#[derive(Debug, Clone)]
pub struct RevenueCatWebhookVerification {
    inner: Arc<(Option<SecretSource>, RevenueCatWebhookVerificationOptions)>,
}

#[cfg(feature = "api")]
impl RevenueCatWebhookVerification {
    /// Build a verifier requiring `secret`, `options.signing_secret`, or both.
    ///
    /// Each secret is resolved per request and every secret that resolves to a
    /// non-empty value must pass. When neither resolves to a value, the request
    /// is refused with `401`.
    ///
    /// # Errors
    ///
    /// [`RevenueCatWebhookConfigError`] when both `secret` and
    /// `options.signing_secret` are `None`.
    pub fn new(
        secret: Option<SecretSource>,
        options: RevenueCatWebhookVerificationOptions,
    ) -> Result<Self, RevenueCatWebhookConfigError> {
        if secret.is_none() && options.signing_secret.is_none() {
            return Err(RevenueCatWebhookConfigError(
                "make_revenuecat_webhook_dependency needs secret, signing_secret or both; with neither, the endpoint would accept any request"
                    .to_owned(),
            ));
        }
        Ok(Self {
            inner: Arc::new((secret, options)),
        })
    }

    /// Authenticate `parts` + `body` and parse the webhook event.
    ///
    /// # Errors
    ///
    /// - `401 UNAUTHORIZED` when a configured check fails or when neither
    ///   secret resolves to a non-empty value for this request.
    /// - `422 VALIDATION_ERROR` when an authenticated body is not a valid
    ///   `RevenueCat` event.
    pub fn verify(
        &self,
        parts: &Parts,
        body: &[u8],
    ) -> Result<RevenueCatWebhookDelivery, AppError> {
        let (secret, options) = &*self.inner;
        let authorization: String = secret
            .as_ref()
            .map(|source| source.resolve(parts))
            .unwrap_or_default();
        let signing: String = options
            .signing_secret
            .as_ref()
            .map(|source| source.resolve(parts))
            .unwrap_or_default();
        let checks_authorization: bool = is_configured(&authorization);
        let checks_signature: bool = is_configured(&signing);
        let unauthorized = || -> AppError {
            UnauthorizedException {
                message: Some(options.error_message.clone()),
                ..UnauthorizedException::default()
            }
            .into()
        };
        if !checks_authorization && !checks_signature {
            return Err(unauthorized());
        }
        if checks_authorization {
            let header_value: String = header_latin1(parts, REVENUECAT_AUTHORIZATION_HEADER);
            if !verify_authorization(&header_value, &authorization) {
                return Err(unauthorized());
            }
        }
        if checks_signature {
            let signature_value: String = header_latin1(parts, REVENUECAT_SIGNATURE_HEADER);
            let verify_options: VerifySignatureOptions = VerifySignatureOptions {
                tolerance_seconds: options.tolerance_seconds,
                now: Some((options.clock)()),
            };
            if !verify_signature(body, &signature_value, &signing, verify_options) {
                return Err(unauthorized());
            }
        }
        let webhook: RevenueCatWebhook = parse_webhook(body)?;
        let event_type: Option<RevenueCatEventTypeEnum> =
            RevenueCatEventTypeEnum::from_value(&webhook.event.event_type);
        Ok(RevenueCatWebhookDelivery {
            webhook,
            event_type,
            body: Bytes::copy_from_slice(body),
        })
    }
}

/// Read the first header named `name` as Latin-1, or `""`.
#[cfg(feature = "api")]
fn header_latin1(parts: &Parts, name: &str) -> String {
    parts
        .headers
        .get(name)
        .map(|value| latin1(value.as_bytes()))
        .unwrap_or_default()
}

#[cfg(feature = "api")]
impl<S: Send + Sync> FromRequest<S> for RevenueCatWebhookDelivery {
    type Rejection = Response;

    async fn from_request(request: Request, state: &S) -> Result<Self, Self::Rejection> {
        let Some(verification) = request
            .extensions()
            .get::<RevenueCatWebhookVerification>()
            .cloned()
        else {
            return Err(missing_extension("RevenueCatWebhookVerification").into_response());
        };
        let (parts, body) = request.into_parts();
        let body: Bytes = Bytes::from_request(Request::from_parts(parts.clone(), body), state)
            .await
            .map_err(IntoResponse::into_response)?;
        verification
            .verify(&parts, &body)
            .map_err(IntoResponse::into_response)
    }
}

/// Callback awaited with the inbox row id of a newly recorded `RevenueCat`
/// event.
#[cfg(all(feature = "api", feature = "db"))]
pub type OnRecordedCallback =
    Arc<dyn Fn(Uuid) -> BoxFuture<'static, Result<(), BoxError>> + Send + Sync>;

/// Options for [`make_revenuecat_webhook_router`].
#[cfg(all(feature = "api", feature = "db"))]
#[derive(Clone)]
pub struct RevenueCatWebhookRouterOptions {
    /// The HMAC signing secret, when signing is enabled.
    pub signing_secret: Option<SecretSource>,
    /// Awaited with the inbox id of a newly recorded event (not called on
    /// repeats). Errors are logged and the route still answers `200`.
    pub on_recorded: Option<OnRecordedCallback>,
    /// Route path. Default `"/webhooks/revenuecat"`.
    pub path: String,
    /// Signature timestamp window in seconds. Default `300`.
    pub tolerance_seconds: u64,
    /// Wall clock for the timestamp check, in seconds since the epoch.
    pub clock: Clock,
}

#[cfg(all(feature = "api", feature = "db"))]
impl Default for RevenueCatWebhookRouterOptions {
    fn default() -> Self {
        Self {
            signing_secret: None,
            on_recorded: None,
            path: "/webhooks/revenuecat".to_owned(),
            tolerance_seconds: DEFAULT_SIGNATURE_TOLERANCE_SECONDS,
            clock: unix_clock(),
        }
    }
}

#[cfg(all(feature = "api", feature = "db"))]
impl fmt::Debug for RevenueCatWebhookRouterOptions {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("RevenueCatWebhookRouterOptions")
            .field("signing_secret", &self.signing_secret)
            .field("on_recorded", &self.on_recorded.as_ref().map(|_| "<fn>"))
            .field("path", &self.path)
            .field("tolerance_seconds", &self.tolerance_seconds)
            .finish_non_exhaustive()
    }
}

/// Shared state held by [`make_revenuecat_webhook_router`].
#[cfg(all(feature = "api", feature = "db"))]
struct RouterState<E: BaseWebhookEventModel> {
    inbox: WebhookInbox<E>,
    on_recorded: Option<OnRecordedCallback>,
}

/// Mount the `RevenueCat` webhook route: authenticate, record in `inbox`, and
/// answer `200`.
///
/// The route records the event under `(provider = "revenuecat", external_id =
/// event.id)` with `subscriber_attributes` excluded, answers `200` with
/// [`RevenueCatWebhookAck`], and invokes `options.on_recorded` only for newly
/// recorded events. If `on_recorded` fails, the error is logged and the route
/// still answers `200` so `RevenueCat` stops retrying while the inbox sweep
/// picks it up.
///
/// # Errors
///
/// [`RevenueCatWebhookConfigError`] when both `secret` and
/// `options.signing_secret` are `None`.
#[cfg(all(feature = "api", feature = "db"))]
pub fn make_revenuecat_webhook_router<E>(
    inbox: WebhookInbox<E>,
    secret: Option<SecretSource>,
    options: RevenueCatWebhookRouterOptions,
) -> Result<Router, RevenueCatWebhookConfigError>
where
    E: BaseWebhookEventModel + 'static,
    E::Model: IntoActiveModel<E::ActiveModel> + Send + Sync,
    E::ActiveModel: ActiveModelTrait<Entity = E> + ActiveModelBehavior + Send,
{
    let verification: RevenueCatWebhookVerification = RevenueCatWebhookVerification::new(
        secret,
        RevenueCatWebhookVerificationOptions {
            signing_secret: options.signing_secret,
            tolerance_seconds: options.tolerance_seconds,
            clock: options.clock,
            ..RevenueCatWebhookVerificationOptions::default()
        },
    )?;
    let state: Arc<RouterState<E>> = Arc::new(RouterState {
        inbox,
        on_recorded: options.on_recorded,
    });
    Ok(Router::new()
        .route(&options.path, post(receive_revenuecat_webhook::<E>))
        .layer(Extension(verification))
        .with_state(state))
}

/// Handle a verified `RevenueCat` webhook delivery and acknowledge it.
#[cfg(all(feature = "api", feature = "db"))]
async fn receive_revenuecat_webhook<E>(
    State(state): State<Arc<RouterState<E>>>,
    delivery: RevenueCatWebhookDelivery,
) -> Result<(StatusCode, Json<RevenueCatWebhookAck>), AppError>
where
    E: BaseWebhookEventModel + 'static,
    E::Model: IntoActiveModel<E::ActiveModel> + Send + Sync,
    E::ActiveModel: ActiveModelTrait<Entity = E> + ActiveModelBehavior + Send,
{
    let event = &delivery.webhook.event;
    let payload: serde_json::Value = delivery.webhook.redacted_inbox_payload(&delivery.body);
    let inbox_id: Option<Uuid> = state
        .inbox
        .record(REVENUECAT_PROVIDER, &event.id, &event.event_type, payload)
        .await?;
    if let (Some(id), Some(on_recorded)) = (inbox_id, &state.on_recorded)
        && let Err(error) = on_recorded(id).await
    {
        tracing::error!(
            event_id = %event.id,
            %error,
            "on_recorded failed for RevenueCat event; the inbox sweep will process it"
        );
    }
    Ok((
        StatusCode::OK,
        Json(RevenueCatWebhookAck {
            recorded: inbox_id.is_some(),
            event_id: event.id.clone(),
        }),
    ))
}
