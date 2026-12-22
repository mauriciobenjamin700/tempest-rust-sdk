//! Verify a zap-api webhook and hand the route a typed delivery: the port of
//! `tempest_fastapi_sdk.integrations.messaging.zap.webhooks`.
//!
//! Incoming messages and status callbacks reach the same URL, signed the same
//! way, and are told apart by `event`. The gateway's OpenAPI document does not
//! describe them; the contract comes from the gateway's code.

#[cfg(feature = "api")]
use std::sync::Arc;

use axum::body::Bytes;
#[cfg(feature = "api")]
use axum::extract::{FromRequest, Request};
#[cfg(feature = "api")]
use axum::http::HeaderMap;
#[cfg(feature = "api")]
use axum::response::{IntoResponse, Response};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use super::schemas::AcceptedResponseStatus;
#[cfg(feature = "api")]
use crate::exceptions::{AppError, UnauthorizedException, missing_extension};
use crate::integrations::messaging::wire::{lax, wire_enum};
#[cfg(feature = "api")]
use crate::python::latin1;
use crate::python::str_value;
use crate::schemas::utc_datetime;
use crate::webhooks::{
    SignatureEncoding, WebhookAlgorithm, WebhookConfigError, WebhookSignatureVerifier,
    WebhookSignatureVerifierOptions,
};

/// Header carrying the HMAC-SHA256 of the raw body.
///
/// Ported from zap-api's `SIGNATURE_HEADER`.
pub const ZAP_WEBHOOK_SIGNATURE_HEADER: &str = "x-zap-signature";

/// Prefix of the hex digest in the signature header.
///
/// Ported from zap-api's `signPayload`.
pub const ZAP_WEBHOOK_SIGNATURE_PREFIX: &str = "sha256=";

/// `event` of an incoming message.
///
/// Ported from zap-api's `INBOUND_EVENT`.
pub const ZAP_INBOUND_EVENT: &str = "message.received";

/// Default `detail` of the `401` for a delivery that does not verify.
#[cfg(feature = "api")]
pub const INVALID_ZAP_SIGNATURE_MESSAGE: &str = "Invalid zap-api webhook signature";

wire_enum! {
    /// The `event` of a delivery.
    ZapWebhookEventEnum {
        /// `message.received`: a message arrived; carries a
        /// [`ZapInboundMessage`].
        MessageReceived => "message.received",
        /// `message.sent`: `WhatsApp` accepted an outbound message.
        MessageSent => "message.sent",
        /// `message.delivered`: the recipient's device received it.
        MessageDelivered => "message.delivered",
        /// `message.read`: the recipient opened it.
        MessageRead => "message.read",
        /// `message.failed`: the gateway gave up sending it.
        MessageFailed => "message.failed",
    }
}

wire_enum! {
    /// The media category of an incoming message. A plain text has none.
    ZapInboundMediaTypeEnum {
        /// `image`: a photo.
        Image => "image",
        /// `video`: a video.
        Video => "video",
        /// `audio`: a voice note or audio file.
        Audio => "audio",
        /// `document`: any file sent as a document.
        Document => "document",
        /// `sticker`: a sticker.
        Sticker => "sticker",
    }
}

wire_enum! {
    /// The sends a status callback is about, to compare
    /// [`ZapStatusCallback::kind`] with.
    ZapOutboundKindEnum {
        /// `text`: `send_text`.
        Text => "text",
        /// `image`: `send_image` and its variants.
        Image => "image",
        /// `video`: `send_video` and its variants.
        Video => "video",
        /// `audio`: `send_audio` and its variants.
        Audio => "audio",
        /// `document`: `send_document` and its variants.
        Document => "document",
        /// `reaction`: `react`.
        Reaction => "reaction",
    }
}

wire_enum! {
    /// The server part of a `WhatsApp` JID: what kind of address it is.
    ///
    /// The gateway forwards every message with content, so a status story or
    /// a channel post can reach the webhook too.
    ZapJidServerEnum {
        /// `s.whatsapp.net`: a phone number.
        User => "s.whatsapp.net",
        /// `lid`: the number-hiding address.
        Lid => "lid",
        /// `g.us`: a group.
        Group => "g.us",
        /// `broadcast`: a broadcast list or a status story.
        Broadcast => "broadcast",
        /// `newsletter`: a channel.
        Newsletter => "newsletter",
        /// `c.us`: the legacy phone address.
        LegacyUser => "c.us",
        /// `call`: a call address.
        Call => "call",
        /// `bot`: a bot account.
        Bot => "bot",
        /// `hosted`: a hosted phone number.
        Hosted => "hosted",
        /// `hosted.lid`: the LID of a hosted phone number.
        HostedLid => "hosted.lid",
    }
}

/// One incoming message: the body of `message.received`.
///
/// Texts are kept as typed, surrounding whitespace included.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ZapInboundMessage {
    /// Always [`ZapWebhookEventEnum::MessageReceived`].
    pub event: ZapWebhookEventEnum,
    /// The `WhatsApp` message id. Dedupe on it: the gateway retries a
    /// delivery until a `2xx`. It is also what
    /// [`ZapClient::get_message_media`](super::ZapClient::get_message_media)
    /// takes.
    #[serde(rename = "messageId", alias = "message_id")]
    pub message_id: String,
    /// The raw remote JID. An address, not a conversation key.
    #[serde(rename = "from", alias = "from_")]
    pub from_: String,
    /// The phone digits of the conversation, resolved from a LID. Group by
    /// this. `None` for a group, a broadcast, a channel or an unmapped LID.
    #[serde(rename = "chatKey", alias = "chat_key", default)]
    pub chat_key: Option<String>,
    /// The name on the sender's profile. Not a verified identity.
    #[serde(rename = "pushName", alias = "push_name", default)]
    pub push_name: Option<String>,
    /// The text, or the caption of the media.
    #[serde(default)]
    pub text: Option<String>,
    /// The media category, `None` for a plain text.
    #[serde(rename = "mediaType", alias = "media_type", default)]
    pub media_type: Option<ZapInboundMediaTypeEnum>,
    /// Link to the media on the gateway. `None` with a
    /// [`media_type`](Self::media_type) means the media was lost.
    #[serde(rename = "mediaUrl", alias = "media_url", default)]
    pub media_url: Option<String>,
    /// When the message was sent, per `WhatsApp`.
    #[serde(serialize_with = "utc_datetime::serialize", deserialize_with = "lax")]
    pub timestamp: DateTime<Utc>,
    /// Fields this release does not name.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl ZapInboundMessage {
    /// What kind of address [`from_`](Self::from_) is, or `None` without an
    /// `@` or for a server `WhatsApp` does not define.
    #[must_use]
    pub fn from_server(&self) -> Option<ZapJidServerEnum> {
        let (_, server) = self.from_.rsplit_once('@')?;
        ZapJidServerEnum::from_value(server)
    }
}

/// One step in the life of a message **you** sent: the body of
/// `message.sent`, `message.delivered`, `message.read` and `message.failed`.
///
/// The same callback can arrive twice, and callbacks can arrive out of order:
/// store one only when [`is_forward_transition`] says it advances the state.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ZapStatusCallback {
    /// The event.
    pub event: ZapWebhookEventEnum,
    /// The outbox row id the `202` of the send answered.
    #[serde(deserialize_with = "lax")]
    pub id: String,
    /// The consumer the message was sent under.
    #[serde(deserialize_with = "lax")]
    pub consumer: String,
    /// The recipient, as the send stored it.
    #[serde(deserialize_with = "lax")]
    pub to: String,
    /// Which send it was, one of [`ZapOutboundKindEnum`]. Text on purpose: a
    /// kind the gateway adds later must not lose the status.
    #[serde(deserialize_with = "lax")]
    pub kind: String,
    /// The status reported.
    pub status: AcceptedResponseStatus,
    /// The `WhatsApp` message id, when known.
    #[serde(
        rename = "waMessageId",
        alias = "wa_message_id",
        default,
        deserialize_with = "lax"
    )]
    pub wa_message_id: Option<String>,
    /// Why the send failed.
    #[serde(default, deserialize_with = "lax")]
    pub error: Option<String>,
    /// When the gateway built the callback.
    #[serde(serialize_with = "utc_datetime::serialize", deserialize_with = "lax")]
    pub timestamp: DateTime<Utc>,
    /// Fields this release does not name.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// What a delivery carries.
#[derive(Debug, Clone, PartialEq)]
pub enum ZapWebhookContent {
    /// `message.received`.
    Inbound(Box<ZapInboundMessage>),
    /// One of the four status events.
    Status(Box<ZapStatusCallback>),
    /// An event this SDK does not know, a known one whose body does not match
    /// its model, or a body that is not JSON. Answer `2xx` and log it: a
    /// refusal only makes the gateway retry the same bytes.
    Unmodeled,
}

/// A zap-api webhook delivery.
///
/// With the `api` feature it is an extractor: it verifies the signature with
/// the [`ZapWebhookVerification`] of the request extensions (D15).
#[derive(Debug, Clone, PartialEq)]
pub struct ZapWebhookDelivery {
    /// The `event` field as delivered, `""` when there is none.
    pub event_name: String,
    /// The typed body.
    pub content: ZapWebhookContent,
    /// The whole decoded body, empty when it is not a JSON object.
    pub payload: Map<String, Value>,
    /// The raw body, byte for byte.
    pub body: Bytes,
}

impl ZapWebhookDelivery {
    /// Read a body whose origin is already trusted: no signature is checked.
    #[must_use]
    pub fn from_body(body: Bytes) -> Self {
        let payload: Map<String, Value> = match serde_json::from_slice(&body) {
            Ok(Value::Object(payload)) => payload,
            _ => Map::new(),
        };
        let event_name: String = payload.get("event").map(str_value).unwrap_or_default();
        let content: Option<ZapWebhookContent> = ZapWebhookEventEnum::from_value(&event_name)
            .and_then(|event| {
                let body: Value = Value::Object(payload.clone());
                if event == ZapWebhookEventEnum::MessageReceived {
                    serde_json::from_value(body)
                        .ok()
                        .map(|message| ZapWebhookContent::Inbound(Box::new(message)))
                } else {
                    serde_json::from_value(body)
                        .ok()
                        .map(|callback| ZapWebhookContent::Status(Box::new(callback)))
                }
            });
        Self {
            event_name,
            content: content.unwrap_or(ZapWebhookContent::Unmodeled),
            payload,
            body,
        }
    }

    /// The event, or `None` for [`ZapWebhookContent::Unmodeled`].
    #[must_use]
    pub fn event(&self) -> Option<ZapWebhookEventEnum> {
        match &self.content {
            ZapWebhookContent::Inbound(message) => Some(message.event),
            ZapWebhookContent::Status(callback) => Some(callback.event),
            ZapWebhookContent::Unmodeled => None,
        }
    }

    /// The incoming message, when the delivery is one.
    #[must_use]
    pub fn inbound(&self) -> Option<&ZapInboundMessage> {
        match &self.content {
            ZapWebhookContent::Inbound(message) => Some(message),
            _ => None,
        }
    }

    /// The status callback, when the delivery is one.
    #[must_use]
    pub fn status(&self) -> Option<&ZapStatusCallback> {
        match &self.content {
            ZapWebhookContent::Status(callback) => Some(callback),
            _ => None,
        }
    }
}

/// The verifier of the signature zap-api sends: HMAC-SHA256 in hex, after
/// `sha256=`, in [`ZAP_WEBHOOK_SIGNATURE_HEADER`].
///
/// # Errors
///
/// [`WebhookConfigError`] when `secret` is blank.
pub fn webhook_verifier(
    secret: impl AsRef<[u8]>,
) -> Result<WebhookSignatureVerifier, WebhookConfigError> {
    WebhookSignatureVerifier::new(
        secret,
        WebhookSignatureVerifierOptions {
            algorithm: WebhookAlgorithm::Sha256,
            header_name: ZAP_WEBHOOK_SIGNATURE_HEADER.to_owned(),
            encoding: SignatureEncoding::Hex,
            prefix: ZAP_WEBHOOK_SIGNATURE_PREFIX.to_owned(),
        },
    )
}

/// What [`ZapWebhookDelivery`] reads from the request extensions (D15):
/// Python's `make_zap_webhook_dependency`. Cheap to clone.
#[cfg(feature = "api")]
#[derive(Debug, Clone)]
pub struct ZapWebhookVerification {
    verifiers: Arc<[WebhookSignatureVerifier]>,
    error_message: Arc<str>,
}

#[cfg(feature = "api")]
impl ZapWebhookVerification {
    /// Verify with the secret registered on the gateway.
    ///
    /// # Errors
    ///
    /// [`WebhookConfigError`] when `secret` is blank. The gateway signs only
    /// when the webhook was registered with a secret; without one a route
    /// would look authenticated while checking nothing.
    pub fn new(secret: impl AsRef<[u8]>) -> Result<Self, WebhookConfigError> {
        if secret.as_ref().is_empty() {
            return Err(WebhookConfigError(
                "a non-empty `secret` (or a `verifier`) is required".to_owned(),
            ));
        }
        webhook_verifier(secret).map(Self::with_verifier)
    }

    /// Verify with `verifier`, which names the header and the prefix.
    #[must_use]
    pub fn with_verifier(verifier: WebhookSignatureVerifier) -> Self {
        Self {
            verifiers: Arc::from([verifier]),
            error_message: Arc::from(INVALID_ZAP_SIGNATURE_MESSAGE),
        }
    }

    /// Accept what `verifier` accepts too: the old secret, while a rotation
    /// is under way.
    #[must_use]
    pub fn or_verifier(self, verifier: WebhookSignatureVerifier) -> Self {
        Self {
            verifiers: self.verifiers.iter().cloned().chain([verifier]).collect(),
            ..self
        }
    }

    /// Answer `message` in the `401`.
    #[must_use]
    pub fn with_error_message(self, message: &str) -> Self {
        Self {
            error_message: Arc::from(message),
            ..self
        }
    }

    /// Check the signature over the raw body and read the delivery.
    ///
    /// # Errors
    ///
    /// `401 UNAUTHORIZED` when the signature is missing, lacks the prefix or
    /// does not verify. A body the SDK does not model is not an error.
    pub fn verify(&self, headers: &HeaderMap, body: Bytes) -> Result<ZapWebhookDelivery, AppError> {
        let accepted: bool = self.verifiers.iter().any(|verifier| {
            headers
                .get(verifier.header_name())
                .map(|value| latin1(value.as_bytes()))
                .is_some_and(|signature| {
                    !signature.is_empty()
                        && signature.starts_with(verifier.prefix())
                        && verifier.verify(&body, &signature)
                })
        });
        if accepted {
            return Ok(ZapWebhookDelivery::from_body(body));
        }
        Err(UnauthorizedException {
            message: Some(self.error_message.to_string()),
            ..UnauthorizedException::default()
        }
        .into())
    }
}

#[cfg(feature = "api")]
impl<S: Send + Sync> FromRequest<S> for ZapWebhookDelivery {
    type Rejection = Response;

    async fn from_request(request: Request, state: &S) -> Result<Self, Self::Rejection> {
        let Some(verification) = request
            .extensions()
            .get::<ZapWebhookVerification>()
            .cloned()
        else {
            return Err(missing_extension("ZapWebhookVerification").into_response());
        };
        let headers: HeaderMap = request.headers().clone();
        let body: Bytes = Bytes::from_request(request, state)
            .await
            .map_err(IntoResponse::into_response)?;
        verification
            .verify(&headers, body)
            .map_err(IntoResponse::into_response)
    }
}

/// Position of a status on the delivery ladder; `failed` has none.
const fn rank(status: AcceptedResponseStatus) -> Option<u8> {
    match status {
        AcceptedResponseStatus::Queued => Some(0),
        AcceptedResponseStatus::Sending => Some(1),
        AcceptedResponseStatus::Sent => Some(2),
        AcceptedResponseStatus::Delivered => Some(3),
        AcceptedResponseStatus::Read => Some(4),
        AcceptedResponseStatus::Failed => None,
    }
}

/// Whether moving from `current` to `new` advances the state.
///
/// The ladder is `queued < sending < sent < delivered < read`; repeating or
/// stepping down is not forward. `failed` is terminal and overwrites only
/// `queued`, `sending` and `sent`: a `delivered` proves the message arrived.
///
/// Ported from zap-api's `OUTRANKED_BY`, the guard the gateway applies to its
/// own row. It sends the callback whether or not that guard moved the row.
#[must_use]
pub fn is_forward_transition(
    current: Option<AcceptedResponseStatus>,
    new: AcceptedResponseStatus,
) -> bool {
    let Some(current) = current else {
        return true;
    };
    match (rank(current), rank(new)) {
        (None, _) => false,
        (Some(_), None) => {
            current != AcceptedResponseStatus::Delivered && current != AcceptedResponseStatus::Read
        }
        (Some(current), Some(new)) => new > current,
    }
}
