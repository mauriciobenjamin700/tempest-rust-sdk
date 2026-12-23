//! Verify that a notification really came from Mercado Pago.
//!
//! ```text
//! x-signature: ts=1742505638,v1=ced36ab6d33566bb1e16c125819b8d84...
//! ```
//!
//! What is signed is a **manifest**, `id:<data.id>;request-id:<x-request-id>;ts:<ts>;`,
//! with these rules:
//!
//! - the `data.id` of the query enters it in **lowercase**: a live Orders
//!   delivery carries `ORD01...` and signs `ord01...`;
//! - an absent or blank value drops its whole pair;
//! - the header's keys are case-insensitive, and it may carry several hash
//!   versions;
//! - the timestamp is all digits, in seconds or milliseconds.
//!
//! The body is not covered. QR Code notifications carry no signature at all
//! and never verify: gate them some other way.

use std::fmt;
#[cfg(feature = "api")]
use std::sync::Arc;

use axum::body::Bytes;
#[cfg(feature = "api")]
use axum::extract::{FromRequest, Request};
#[cfg(feature = "api")]
use axum::response::{IntoResponse, Response};
use indexmap::IndexMap;
use serde_json::{Map, Value};

use super::events::MercadoPagoEventEnum;
#[cfg(feature = "api")]
use crate::api::locale::query_value;
use crate::core::unix_time;
#[cfg(feature = "api")]
use crate::core::{Clock, unix_clock};
#[cfg(feature = "api")]
use crate::exceptions::{AppError, UnauthorizedException, missing_extension};
#[cfg(feature = "api")]
use crate::python::latin1;
use crate::python::{compare_digest, is_truthy, loads, str_value, strip};
use crate::webhooks::{
    WebhookConfigError, WebhookSignatureVerifier, WebhookSignatureVerifierOptions,
};

/// Header carrying the timestamp and the HMAC, as `ts=...,v1=...`.
pub const MERCADO_PAGO_SIGNATURE_HEADER: &str = "x-signature";

/// Header whose value is part of the signed manifest.
pub const MERCADO_PAGO_REQUEST_ID_HEADER: &str = "x-request-id";

/// Query parameter carrying the resource id, part of the manifest.
pub const MERCADO_PAGO_DATA_ID_QUERY: &str = "data.id";

/// Hash versions accepted by default, in preference order.
pub const DEFAULT_SIGNATURE_VERSIONS: [&str; 1] = ["v1"];

/// Maximum drift, in seconds, between a delivery's `ts` and the clock: five
/// minutes.
pub const DEFAULT_TOLERANCE_SECONDS: f64 = 300.0;

/// From here on, a `ts` is milliseconds: `10^12` seconds is the year 33658.
const MILLISECOND_FLOOR: f64 = 1e12;

/// The two identifiers the signature covers, as delivered.
///
/// Named fields and not two `&str` arguments: swapped, they would only show
/// as a signature that never matches.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SignedIds<'a> {
    /// The `data.id` query parameter, in the case it arrived. `""` when the
    /// delivery carries none.
    pub data_id: &'a str,
    /// The `x-request-id` header. `""` when absent.
    pub request_id: &'a str,
}

/// The parsed `x-signature` value.
#[derive(Clone, PartialEq, Eq, Default)]
pub struct SignatureHeader {
    /// The `ts` component, `""` when the header carried none.
    pub timestamp: String,
    /// Every `vN` component, keyed by the lowercase version.
    pub hashes: IndexMap<String, String>,
}

impl fmt::Debug for SignatureHeader {
    /// The timestamp and the versions: a digest is valid until the window
    /// closes.
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("SignatureHeader")
            .field("timestamp", &self.timestamp)
            .field("versions", &self.hashes.keys().collect::<Vec<&String>>())
            .finish_non_exhaustive()
    }
}

impl SignatureHeader {
    /// The digest of the first of `versions` the header carries, `None` when
    /// it carries none of them.
    #[must_use]
    pub fn digest(&self, versions: &[impl AsRef<str>]) -> Option<&str> {
        versions.iter().find_map(|version| {
            self.hashes
                .get(&version.as_ref().to_lowercase())
                .filter(|digest| !digest.is_empty())
                .map(String::as_str)
        })
    }
}

/// Split `ts=...,v1=...` into its components.
///
/// Keys are lowercased and values trimmed; an unknown or empty component is
/// skipped, and a repeated one keeps the last value. A malformed header gives
/// empty components: it means an untrusted caller, not a bug.
#[must_use]
pub fn parse_signature_header(header: &str) -> SignatureHeader {
    let mut parsed: SignatureHeader = SignatureHeader::default();
    for part in header.split(',') {
        let Some((key, value)) = part.split_once('=') else {
            continue;
        };
        let (name, found): (String, &str) = (strip(key).to_lowercase(), strip(value));
        if found.is_empty() {
            continue;
        }
        if name == "ts" {
            found.clone_into(&mut parsed.timestamp);
        } else if name.strip_prefix('v').is_some_and(is_digits) {
            parsed.hashes.insert(name, found.to_owned());
        }
    }
    parsed
}

fn is_digits(text: &str) -> bool {
    !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit())
}

/// Build the string Mercado Pago signs, without the pairs it omits.
///
/// ```
/// use tempest_rust_sdk::integrations::payment::mercado_pago::{SignedIds, build_manifest};
///
/// let ids = SignedIds { data_id: "ORD01", request_id: "r-1" };
/// assert_eq!(build_manifest(ids, "1742505638"), "id:ord01;request-id:r-1;ts:1742505638;");
/// assert_eq!(build_manifest(SignedIds::default(), "1742505638"), "ts:1742505638;");
/// ```
#[must_use]
pub fn build_manifest(ids: SignedIds<'_>, timestamp: &str) -> String {
    let (data_id, request_id): (&str, &str) = (strip(ids.data_id), strip(ids.request_id));
    let resource: String = if data_id.is_empty() {
        String::new()
    } else {
        format!("id:{};", data_id.to_lowercase())
    };
    let request: String = if request_id.is_empty() {
        String::new()
    } else {
        format!("request-id:{request_id};")
    };
    format!("{resource}{request}ts:{timestamp};")
}

/// The lowercase hex HMAC-SHA256 of one delivery's manifest: what a test
/// puts in `v1`.
///
/// # Errors
///
/// [`WebhookConfigError`] when the secret is blank: anyone can compute that
/// digest.
pub fn sign_manifest(
    secret: &str,
    ids: SignedIds<'_>,
    timestamp: &str,
) -> Result<String, WebhookConfigError> {
    let signer: WebhookSignatureVerifier =
        WebhookSignatureVerifier::new(secret, WebhookSignatureVerifierOptions::default())?;
    Ok(signer.expected(build_manifest(ids, timestamp).as_bytes()))
}

/// The keyword arguments of [`verify_signature`].
#[derive(Debug, Clone, PartialEq)]
pub struct VerifySignatureOptions {
    /// Hash versions to accept, in preference order: only the first one the
    /// header carries is compared.
    pub versions: Vec<String>,
    /// Maximum drift between `ts` and the clock, in seconds. `Some(0.0)` is
    /// the tightest window; only `None` skips the check, and then a captured
    /// delivery verifies forever.
    pub tolerance_seconds: Option<f64>,
    /// Current epoch seconds; `None` reads the wall clock.
    pub now: Option<f64>,
}

impl Default for VerifySignatureOptions {
    fn default() -> Self {
        Self {
            versions: DEFAULT_SIGNATURE_VERSIONS.map(str::to_owned).to_vec(),
            tolerance_seconds: Some(DEFAULT_TOLERANCE_SECONDS),
            now: None,
        }
    }
}

/// Whether `data_id` can only be read one way in a manifest.
///
/// The provider's ids are ASCII and have no `;`. One with a `;` could carry
/// the next pair of the manifest inside it, and a non-ASCII letter can
/// lowercase into an ASCII one (`K`, U+212A, into `k`): either would verify
/// with a captured signature and hand the route an id nobody signed.
fn is_unambiguous(data_id: &str) -> bool {
    strip(data_id).is_ascii() && !data_id.contains(';')
}

/// Whether `timestamp`, all digits, is within `tolerance` seconds of `now`.
fn is_fresh(timestamp: &str, tolerance: f64, now: f64) -> bool {
    timestamp.parse::<f64>().is_ok_and(|value| {
        let seconds: f64 = if value >= MILLISECOND_FLOOR {
            value / 1000.0
        } else {
            value
        };
        (now - seconds).abs() <= tolerance
    })
}

/// Check a delivery's signature, in constant time.
///
/// `false` covers every refusal: a blank secret, a malformed header, a
/// timestamp that is not all digits, no hash for an accepted version, a digest
/// that does not match, a drift past the window. The reason is not returned on
/// purpose: a route that branches on it tends to grow a path that accepts one
/// of them.
///
/// ```
/// use tempest_rust_sdk::integrations::payment::mercado_pago::{
///     SignedIds, VerifySignatureOptions, sign_manifest, verify_signature,
/// };
///
/// let ids = SignedIds { data_id: "ORD01", request_id: "r-1" };
/// let digest: String = sign_manifest("secret", ids, "1742505638").unwrap();
/// let header: String = format!("ts=1742505638,v1={digest}");
/// let at_delivery = VerifySignatureOptions {
///     now: Some(1_742_505_640.0),
///     ..VerifySignatureOptions::default()
/// };
/// assert!(verify_signature("secret", &header, ids, &at_delivery));
/// assert!(!verify_signature("secret", &header, ids, &VerifySignatureOptions::default()));
/// ```
#[must_use]
pub fn verify_signature(
    secret: &str,
    signature_header: &str,
    ids: SignedIds<'_>,
    options: &VerifySignatureOptions,
) -> bool {
    let parsed: SignatureHeader = parse_signature_header(signature_header);
    if !is_digits(&parsed.timestamp) || !is_unambiguous(ids.data_id) {
        return false;
    }
    let Some(digest) = parsed.digest(&options.versions) else {
        return false;
    };
    let Ok(expected) = sign_manifest(secret, ids, &parsed.timestamp) else {
        return false;
    };
    compare_digest(expected.as_bytes(), digest.as_bytes())
        && options.tolerance_seconds.is_none_or(|tolerance| {
            let now: f64 = options.now.unwrap_or_else(unix_time);
            is_fresh(&parsed.timestamp, tolerance, now)
        })
}

/// A verified Mercado Pago notification.
///
/// Behind `api`, a handler takes it as an argument: the extractor checks the
/// signature with the `MercadoPagoWebhookVerification` layered on the route.
///
/// Only [`data_id`](Self::data_id) is vouched for by the signature. The topic
/// and the payload came along unsigned: read the resource again by its id
/// before acting on it.
#[derive(Clone, PartialEq)]
pub struct MercadoPagoWebhookEvent {
    /// The notification type exactly as delivered.
    pub topic: String,
    /// The parsed topic: [`MercadoPagoEventEnum::Unknown`] for one this
    /// version does not name, `None` when the delivery carried none.
    pub event: Option<MercadoPagoEventEnum>,
    /// The `data.id` of the query, in the case it arrived: `GET
    /// /v1/orders/{id}` answers to the delivered spelling. `""` when absent.
    pub data_id: String,
    /// The decoded body, empty when it is not a JSON object. **Not signed.**
    pub payload: Map<String, Value>,
    /// The raw body, byte for byte.
    pub body: Bytes,
}

impl fmt::Debug for MercadoPagoWebhookEvent {
    /// The topic and the id: the payload describes a payer.
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("MercadoPagoWebhookEvent")
            .field("topic", &self.topic)
            .field("event", &self.event)
            .field("data_id", &self.data_id)
            .finish_non_exhaustive()
    }
}

/// Decode a notification that already verified.
///
/// `data_id` and `query_type` are the `data.id` and `type` query parameters.
/// The topic is the body's `type`, or `query_type` when the body has none. A
/// body that is not a JSON object leaves the payload empty: the delivery
/// verified, and refusing it would only make the provider send it again.
///
/// Half of an emoji, left by a text the provider cut, is read as U+FFFD.
/// [`body`](MercadoPagoWebhookEvent::body) keeps the bytes as they came.
#[must_use]
pub fn parse_notification(data_id: &str, query_type: &str, body: Bytes) -> MercadoPagoWebhookEvent {
    let payload: Map<String, Value> = match loads(&body) {
        Ok(Value::Object(payload)) => payload,
        _ => Map::new(),
    };
    let named: String = payload
        .get("type")
        .filter(|value| is_truthy(value))
        .map_or_else(|| query_type.to_owned(), str_value);
    let topic: String = strip(&named).to_owned();
    let event: Option<MercadoPagoEventEnum> = (!topic.is_empty())
        .then(|| MercadoPagoEventEnum::from_value(&topic).unwrap_or(MercadoPagoEventEnum::Unknown));
    MercadoPagoWebhookEvent {
        topic,
        event,
        data_id: strip(data_id).to_owned(),
        payload,
        body,
    }
}

/// The keyword arguments of [`MercadoPagoWebhookVerification::new`].
#[cfg(feature = "api")]
#[derive(Clone)]
pub struct MercadoPagoWebhookVerificationOptions {
    /// Maximum drift between `ts` and the clock, in seconds; only `None`
    /// skips the check.
    pub tolerance_seconds: Option<f64>,
    /// Hash versions to accept, in preference order.
    pub versions: Vec<String>,
    /// Message of the `401`.
    pub error_message: String,
    /// Wall clock for the window, in seconds since the epoch.
    pub clock: Clock,
}

#[cfg(feature = "api")]
impl Default for MercadoPagoWebhookVerificationOptions {
    fn default() -> Self {
        Self {
            tolerance_seconds: Some(DEFAULT_TOLERANCE_SECONDS),
            versions: DEFAULT_SIGNATURE_VERSIONS.map(str::to_owned).to_vec(),
            error_message: "Invalid Mercado Pago webhook signature".to_owned(),
            clock: unix_clock(),
        }
    }
}

#[cfg(feature = "api")]
impl fmt::Debug for MercadoPagoWebhookVerificationOptions {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("MercadoPagoWebhookVerificationOptions")
            .field("tolerance_seconds", &self.tolerance_seconds)
            .field("versions", &self.versions)
            .field("error_message", &self.error_message)
            .finish_non_exhaustive()
    }
}

/// What the [`MercadoPagoWebhookEvent`] extractor verifies with, layered on
/// the route as an `Extension`: Python's
/// `make_mercado_pago_webhook_dependency`.
#[cfg(feature = "api")]
#[derive(Clone)]
pub struct MercadoPagoWebhookVerification {
    inner: Arc<(String, MercadoPagoWebhookVerificationOptions)>,
}

#[cfg(feature = "api")]
impl fmt::Debug for MercadoPagoWebhookVerification {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("MercadoPagoWebhookVerification")
            .field("secret", &"***")
            .field("options", &self.inner.1)
            .finish()
    }
}

#[cfg(feature = "api")]
impl MercadoPagoWebhookVerification {
    /// Verify with the webhook secret of the Mercado Pago dashboard. As in
    /// Python, a blank secret is accepted here and refuses every delivery.
    #[must_use]
    pub fn new(secret: &str, options: MercadoPagoWebhookVerificationOptions) -> Self {
        Self {
            inner: Arc::new((secret.to_owned(), options)),
        }
    }

    /// Verify a delivery whose [`MERCADO_PAGO_SIGNATURE_HEADER`] is
    /// `signature_header`, `""` when it was not sent.
    ///
    /// # Errors
    ///
    /// `401 UNAUTHORIZED`, always with the same message, when
    /// [`verify_signature`] is `false`.
    pub fn verify(&self, signature_header: &str, ids: SignedIds<'_>) -> Result<(), AppError> {
        let (secret, options) = &*self.inner;
        let window: VerifySignatureOptions = VerifySignatureOptions {
            versions: options.versions.clone(),
            tolerance_seconds: options.tolerance_seconds,
            now: Some((options.clock)()),
        };
        if verify_signature(secret, signature_header, ids, &window) {
            return Ok(());
        }
        Err(UnauthorizedException {
            message: Some(options.error_message.clone()),
            ..UnauthorizedException::default()
        }
        .into())
    }
}

/// The first value of a header, as Starlette's `headers.get`; `""` when
/// absent.
#[cfg(feature = "api")]
fn header_text(request: &Request, name: &str) -> String {
    request
        .headers()
        .get(name)
        .map(|value| latin1(value.as_bytes()))
        .unwrap_or_default()
}

#[cfg(feature = "api")]
impl<S: Send + Sync> FromRequest<S> for MercadoPagoWebhookEvent {
    type Rejection = Response;

    /// The signature is checked before the body is read. A repeated header
    /// counts by its first value and a repeated query parameter by its last,
    /// as in Starlette.
    async fn from_request(request: Request, state: &S) -> Result<Self, Self::Rejection> {
        let Some(verification) = request
            .extensions()
            .get::<MercadoPagoWebhookVerification>()
            .cloned()
        else {
            return Err(missing_extension("MercadoPagoWebhookVerification").into_response());
        };
        let signature_header: String = header_text(&request, MERCADO_PAGO_SIGNATURE_HEADER);
        let request_id: String = header_text(&request, MERCADO_PAGO_REQUEST_ID_HEADER);
        let data_id: String =
            query_value(request.uri(), MERCADO_PAGO_DATA_ID_QUERY).unwrap_or_default();
        let query_type: String = query_value(request.uri(), "type").unwrap_or_default();
        let ids: SignedIds<'_> = SignedIds {
            data_id: &data_id,
            request_id: &request_id,
        };
        verification
            .verify(&signature_header, ids)
            .map_err(IntoResponse::into_response)?;
        let body: Bytes = Bytes::from_request(request, state)
            .await
            .map_err(IntoResponse::into_response)?;
        Ok(parse_notification(&data_id, &query_type, body))
    }
}
