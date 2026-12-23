//! Verify an `OpenPix` delivery and hand the route a typed event.

use std::fmt;
#[cfg(feature = "api")]
use std::sync::Arc;

use axum::body::Bytes;
#[cfg(feature = "api")]
use axum::extract::{FromRequest, Request};
#[cfg(feature = "api")]
use axum::response::{IntoResponse, Response};
use serde_json::{Map, Value};

use super::OpenPixEventEnum;
use crate::encoding::decode_base64_validated;
#[cfg(feature = "api")]
use crate::exceptions::{AppError, UnauthorizedException, missing_extension};
#[cfg(feature = "api")]
use crate::python::latin1;
use crate::python::{loads, str_value};
use crate::webhooks::{
    RsaWebhookAlgorithm, RsaWebhookSignatureVerifier, RsaWebhookSignatureVerifierOptions,
    WebhookConfigError,
};

/// Header carrying the base64 RSA signature over the raw request body.
pub const OPENPIX_WEBHOOK_SIGNATURE_HEADER: &str = "x-webhook-signature";

/// `OpenPix`'s published webhook public key, the same for every account.
///
/// **It is RSA-1024**, below the 2048 bits recommended since 2013. Read a
/// valid signature as evidence of where the delivery came from, not as an
/// order to move money: read the charge again from the API first.
pub const OPENPIX_WEBHOOK_PUBLIC_KEY: &str = "\
-----BEGIN PUBLIC KEY-----
MIGfMA0GCSqGSIb3DQEBAQUAA4GNADCBiQKBgQC/+NtIkjzevvqD+I3MMv3bLXDt
pvxBjY4BsRrSdca3rtAwMcRYYvxSnd7jagVLpctMiOxQO8ieUCKLSWHpsMAjO/zZ
WMKbqoG8MNpi/u3fp6zz0mcHCOSqYsPUUG19buW8bis5ZZ2IZgBObWSpTvJ0cnj6
HKBAA82Jln+lGwS1MwIDAQAB
-----END PUBLIC KEY-----
";

/// A verified `OpenPix` delivery.
///
/// Behind `api`, a handler takes it as an argument: the extractor checks the
/// signature with the `OpenPixWebhookVerification` layered on the route.
#[derive(Clone, PartialEq)]
pub struct OpenPixWebhookEvent {
    /// The `event` field exactly as delivered.
    pub event_name: String,
    /// The typed event; `None` for one added after this release.
    pub event: Option<OpenPixEventEnum>,
    /// The decoded body, empty when it is not a JSON object.
    pub payload: Map<String, Value>,
    /// The raw body, byte for byte.
    pub body: Bytes,
}

impl fmt::Debug for OpenPixWebhookEvent {
    /// The event: the payload carries the payer's data.
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("OpenPixWebhookEvent")
            .field("event_name", &self.event_name)
            .field("event", &self.event)
            .finish_non_exhaustive()
    }
}

/// The keyword arguments of [`webhook_verifier`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenPixWebhookVerifierOptions {
    /// The PEM public key. Set it to pin a rotated key without waiting for a
    /// release of this crate.
    pub public_key_pem: String,
    /// Header carrying the signature.
    pub header_name: String,
}

impl Default for OpenPixWebhookVerifierOptions {
    fn default() -> Self {
        Self {
            public_key_pem: OPENPIX_WEBHOOK_PUBLIC_KEY.to_owned(),
            header_name: OPENPIX_WEBHOOK_SIGNATURE_HEADER.to_owned(),
        }
    }
}

/// Build a verifier configured for `OpenPix`: RSA over SHA-256, what the
/// provider documents.
///
/// # Errors
///
/// [`WebhookConfigError`] when the key is not a PEM RSA public key.
pub fn webhook_verifier(
    options: OpenPixWebhookVerifierOptions,
) -> Result<RsaWebhookSignatureVerifier, WebhookConfigError> {
    RsaWebhookSignatureVerifier::new(
        &options.public_key_pem,
        RsaWebhookSignatureVerifierOptions {
            algorithm: RsaWebhookAlgorithm::Sha256,
            header_name: options.header_name,
        },
    )
}

/// Decode a body that was already verified.
///
/// An unknown event keeps its name, with [`event`](OpenPixWebhookEvent::event)
/// at `None`. A body that is not a JSON object gives an empty payload: it
/// verified, so it came from `OpenPix`, and refusing it would discard a
/// delivery the provider considers sent.
///
/// Half of an emoji, left by a text the provider cut, is read as U+FFFD.
/// [`body`](OpenPixWebhookEvent::body) keeps the bytes as they came.
#[must_use]
pub fn parse_event(body: &[u8]) -> OpenPixWebhookEvent {
    let payload: Map<String, Value> = match loads(body) {
        Ok(Value::Object(payload)) => payload,
        _ => Map::new(),
    };
    let event_name: String = payload
        .get("event")
        .filter(|event| !event.is_null())
        .map(str_value)
        .unwrap_or_default();
    OpenPixWebhookEvent {
        event: OpenPixEventEnum::from_value(&event_name),
        event_name,
        payload,
        body: Bytes::copy_from_slice(body),
    }
}

/// Decode the public key as `OpenPix` publishes it, a PEM inside base64, into
/// the PEM [`webhook_verifier`] takes.
///
/// # Errors
///
/// [`WebhookConfigError`] when the text is not base64 or does not hold a PEM
/// public key: a truncated paste would otherwise fail much later, as a
/// signature that does not match.
pub fn decode_public_key(encoded: &str) -> Result<String, WebhookConfigError> {
    let pem: String = decode_base64_validated(encoded)
        .and_then(|bytes| String::from_utf8(bytes).ok())
        .ok_or_else(|| WebhookConfigError("not a base64-encoded PEM key".to_owned()))?;
    if !pem.contains("-----BEGIN PUBLIC KEY-----") {
        return Err(WebhookConfigError(
            "decoded value is not a PEM public key".to_owned(),
        ));
    }
    Ok(pem)
}

/// What the [`OpenPixWebhookEvent`] extractor verifies with, layered on the
/// route as an `Extension`: Python's `make_openpix_webhook_dependency`.
#[cfg(feature = "api")]
#[derive(Debug, Clone)]
pub struct OpenPixWebhookVerification {
    inner: Arc<(RsaWebhookSignatureVerifier, String)>,
}

#[cfg(feature = "api")]
impl OpenPixWebhookVerification {
    /// The message of the `401`, unless [`error_message`](Self::error_message)
    /// sets another.
    pub const DEFAULT_ERROR_MESSAGE: &'static str = "Invalid OpenPix webhook signature";

    /// Verify with `verifier`, from [`webhook_verifier`].
    #[must_use]
    pub fn new(verifier: RsaWebhookSignatureVerifier) -> Self {
        Self {
            inner: Arc::new((verifier, Self::DEFAULT_ERROR_MESSAGE.to_owned())),
        }
    }

    /// Answer a refused delivery with `message`.
    #[must_use]
    pub fn error_message(self, message: &str) -> Self {
        Self {
            inner: Arc::new((self.inner.0.clone(), message.to_owned())),
        }
    }

    /// Verify and decode a delivery whose signature header is `signature`,
    /// empty when it was not sent.
    ///
    /// # Errors
    ///
    /// `401 UNAUTHORIZED` when the signature is missing or does not verify.
    pub fn verify(&self, body: &[u8], signature: &str) -> Result<OpenPixWebhookEvent, AppError> {
        let (verifier, message) = &*self.inner;
        if verifier.verify(body, signature) {
            return Ok(parse_event(body));
        }
        Err(UnauthorizedException {
            message: Some(message.clone()),
            ..UnauthorizedException::default()
        }
        .into())
    }
}

#[cfg(feature = "api")]
impl<S: Send + Sync> FromRequest<S> for OpenPixWebhookEvent {
    type Rejection = Response;

    async fn from_request(request: Request, state: &S) -> Result<Self, Self::Rejection> {
        let Some(verification) = request
            .extensions()
            .get::<OpenPixWebhookVerification>()
            .cloned()
        else {
            return Err(missing_extension("OpenPixWebhookVerification").into_response());
        };
        let signature: String = request
            .headers()
            .get(verification.inner.0.header_name())
            .map(|value| latin1(value.as_bytes()))
            .unwrap_or_default();
        let body: Bytes = Bytes::from_request(request, state)
            .await
            .map_err(IntoResponse::into_response)?;
        verification
            .verify(&body, &signature)
            .map_err(IntoResponse::into_response)
    }
}
