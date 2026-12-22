//! The zap-api gateway answered from memory, and the webhooks it would
//! send: the port of `testing/fakes/zap.py`.

use std::collections::HashMap;
use std::fmt;

use axum::body::Bytes;
use chrono::{DateTime, Utc};
use reqwest::Method;
use serde_json::{Map, json};

use super::control::{Shared, Steering, steerable};
use super::http::{FakeHttpFailure, FakeRequest, Outcome, fake_http_client};
use crate::integrations::messaging::zap::{
    AcceptedResponseStatus, SendTextRequest, ZAP_WEBHOOK_SIGNATURE_PREFIX, ZapClient,
    ZapInboundMediaTypeEnum, ZapInboundMessage, ZapOutboundKindEnum, ZapStatusCallback,
    ZapWebhookEventEnum, webhook_verifier,
};
use crate::python::repr_str;
use crate::schemas::link_headers::unquote;
use crate::webhooks::WebhookConfigError;

const BASE_URL: &str = "http://zap.fake";
const DEFAULT_PHONE: &str = "5511999999999";

/// `2026-04-21T18:30:00Z`, the instant of a webhook that gives none.
const DEFAULT_TIMESTAMP: DateTime<Utc> = DateTime::from_timestamp_secs(1_776_796_200).unwrap();

/// One text the fake accepted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ZapSentText {
    /// The request.
    pub body: SendTextRequest,
    /// The idempotency key, when one was sent.
    pub idempotency_key: Option<String>,
    /// The id the gateway answered, `None` without persistence.
    pub outbound_id: Option<String>,
    /// The status it answered, `None` without persistence.
    pub status: Option<AcceptedResponseStatus>,
}

/// The keyword arguments of [`FakeZapClient::new`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FakeZapClientOptions {
    /// The status of an accepted message. `None` plays a gateway without
    /// persistence, which answers no id, no status and never dedupes.
    pub status: Option<AcceptedResponseStatus>,
    /// Media by message id.
    pub media: HashMap<String, Bytes>,
    /// What precedes the counter in an outbound id.
    pub id_prefix: String,
}

impl Default for FakeZapClientOptions {
    fn default() -> Self {
        Self {
            status: Some(AcceptedResponseStatus::Queued),
            media: HashMap::new(),
            id_prefix: "out-".to_owned(),
        }
    }
}

#[derive(Clone)]
struct Accepted {
    id: String,
    status: AcceptedResponseStatus,
}

struct State {
    steering: Steering<FakeHttpFailure>,
    options: FakeZapClientOptions,
    sent: Vec<ZapSentText>,
    by_key: HashMap<String, Accepted>,
    accepted: u32,
}

/// A zap-api gateway, behind a real [`ZapClient`]: it accepts texts and
/// serves the media a test gave it. Any other route is a `501`.
///
/// ```
/// use tempest_rust_sdk::integrations::messaging::zap::SendTextRequest;
/// use tempest_rust_sdk::testing::fakes::FakeZapClient;
///
/// # tokio::runtime::Runtime::new().unwrap().block_on(async {
/// let fake = FakeZapClient::default();
/// let text = SendTextRequest {
///     to: "5511999999999".to_owned(),
///     text: "Your order left".to_owned(),
///     ..SendTextRequest::default()
/// };
/// let accepted = fake.client().send_text(&text, Some("order-1")).await?;
/// assert_eq!(accepted.id.as_deref(), Some("out-1"));
/// assert_eq!(fake.sent_to("5511999999999").len(), 1);
/// # Ok::<(), tempest_rust_sdk::integrations::messaging::zap::ZapClientError>(())
/// # }).unwrap();
/// ```
#[derive(Debug, Clone)]
pub struct FakeZapClient {
    state: Shared<State>,
    client: ZapClient,
}

steerable!(FakeZapClient, FakeHttpFailure);

impl Default for FakeZapClient {
    fn default() -> Self {
        Self::new(FakeZapClientOptions::default())
    }
}

impl FakeZapClient {
    /// A gateway that has sent nothing yet.
    #[must_use]
    pub fn new(options: FakeZapClientOptions) -> Self {
        let state: Shared<State> = Shared::new(State {
            steering: Steering::default(),
            options,
            sent: Vec::new(),
            by_key: HashMap::new(),
            accepted: 0,
        });
        let served: Shared<State> = state.clone();
        let client: ZapClient = ZapClient::new(fake_http_client(BASE_URL, move |request| {
            served.lock().answer(request)
        }));
        Self { state, client }
    }

    /// The client to give to the application.
    #[must_use]
    pub fn client(&self) -> ZapClient {
        self.client.clone()
    }

    /// Change the status of the messages accepted from now on.
    pub fn set_status(&self, status: Option<AcceptedResponseStatus>) {
        self.state.lock().options.status = status;
    }

    /// Serve `data` as the media of `message_id`. A message without media
    /// is a `404`.
    pub fn set_media(&self, message_id: impl Into<String>, data: impl Into<Bytes>) {
        self.state
            .lock()
            .options
            .media
            .insert(message_id.into(), data.into());
    }

    /// The texts accepted, in order; a deduplicated send adds none.
    #[must_use]
    pub fn sent(&self) -> Vec<ZapSentText> {
        self.state.lock().sent.clone()
    }

    /// The texts sent to the phone `to`, in order.
    #[must_use]
    pub fn sent_to(&self, to: &str) -> Vec<ZapSentText> {
        self.state
            .lock()
            .sent
            .iter()
            .filter(|text| text.body.to == to)
            .cloned()
            .collect()
    }
}

fn accepted_response(accepted: Option<&Accepted>, deduped: bool) -> Outcome {
    Outcome::json(
        202,
        &json!({
            "id": accepted.map(|accepted| &accepted.id),
            "status": accepted.map(|accepted| accepted.status.as_str()),
            "deduped": deduped,
        }),
    )
}

impl State {
    fn answer(&mut self, request: &FakeRequest) -> Outcome {
        let media_of: Option<&str> = request
            .path
            .strip_prefix("/message/")
            .and_then(|path| path.strip_suffix("/media"));
        let outcome: Result<Outcome, FakeHttpFailure> = match (&request.method, media_of) {
            (&Method::POST, None) if request.path == "/message/send-text" => {
                self.send_text(request)
            }
            (&Method::GET, Some(message_id)) => self.media(&unquote(message_id)),
            _ => Ok(request.unplayed("FakeZapClient")),
        };
        outcome.unwrap_or_else(FakeHttpFailure::outcome)
    }

    fn send_text(&mut self, request: &FakeRequest) -> Result<Outcome, FakeHttpFailure> {
        self.steering.record("send_text")?;
        let Some(body) = request.json::<SendTextRequest>() else {
            return Ok(Outcome::json(422, &json!({"error": "unreadable body"})));
        };
        let idempotency_key: Option<String> = request.header("idempotency-key");
        let accepted: Option<Accepted> = match self.options.status {
            Some(status) => {
                let known: Option<&Accepted> = idempotency_key
                    .as_ref()
                    .and_then(|key| self.by_key.get(key));
                if let Some(original) = known {
                    return Ok(accepted_response(Some(original), true));
                }
                self.accepted += 1;
                Some(Accepted {
                    id: format!("{}{}", self.options.id_prefix, self.accepted),
                    status,
                })
            }
            None => None,
        };
        if let (Some(key), Some(accepted)) = (&idempotency_key, &accepted) {
            self.by_key.insert(key.clone(), accepted.clone());
        }
        let outcome: Outcome = accepted_response(accepted.as_ref(), false);
        self.sent.push(ZapSentText {
            body,
            idempotency_key,
            status: accepted.as_ref().map(|accepted| accepted.status),
            outbound_id: accepted.map(|accepted| accepted.id),
        });
        Ok(outcome)
    }

    fn media(&mut self, message_id: &str) -> Result<Outcome, FakeHttpFailure> {
        self.steering.record("get_message_media")?;
        Ok(match self.options.media.get(message_id) {
            Some(data) => Outcome::bytes(200, data.clone()),
            None => Outcome::json(
                404,
                &json!({
                    "error": "not found",
                    "hint": format!(
                        "FakeZapClient has no media for {}; seed it with set_media()",
                        repr_str(message_id)
                    ),
                }),
            ),
        })
    }
}

/// The `x-zap-signature` of `body` under `secret`, as the gateway signs it.
///
/// # Errors
///
/// [`WebhookConfigError`] when the secret is empty or only whitespace.
pub fn sign_zap_webhook(
    body: &[u8],
    secret: impl AsRef<[u8]>,
) -> Result<String, WebhookConfigError> {
    Ok(format!(
        "{ZAP_WEBHOOK_SIGNATURE_PREFIX}{}",
        webhook_verifier(secret)?.expected(body)
    ))
}

/// The keyword arguments of [`make_zap_inbound`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ZapInboundOptions {
    /// Id of the message.
    pub message_id: String,
    /// JID of the sender.
    pub from_: String,
    /// The conversation, as a phone number.
    pub chat_key: Option<String>,
    /// The name the sender shows.
    pub push_name: Option<String>,
    /// The text.
    pub text: Option<String>,
    /// The kind of media, when there is one.
    pub media_type: Option<ZapInboundMediaTypeEnum>,
    /// Where the media is.
    pub media_url: Option<String>,
    /// When it was sent.
    pub timestamp: DateTime<Utc>,
    /// The event.
    pub event: ZapWebhookEventEnum,
}

impl Default for ZapInboundOptions {
    fn default() -> Self {
        Self {
            message_id: "msg-1".to_owned(),
            from_: format!("{DEFAULT_PHONE}@s.whatsapp.net"),
            chat_key: Some(DEFAULT_PHONE.to_owned()),
            push_name: Some("Fulano".to_owned()),
            text: Some("Hello!".to_owned()),
            media_type: None,
            media_url: None,
            timestamp: DEFAULT_TIMESTAMP,
            event: ZapWebhookEventEnum::MessageReceived,
        }
    }
}

/// The webhook of an incoming message. Serialize it to get the body the
/// gateway would post, and sign it with [`sign_zap_webhook`].
///
/// ```
/// use tempest_rust_sdk::testing::fakes::{ZapInboundOptions, make_zap_inbound, sign_zap_webhook};
///
/// let message = make_zap_inbound(ZapInboundOptions {
///     text: Some("Hi".to_owned()),
///     ..ZapInboundOptions::default()
/// });
/// let body: Vec<u8> = serde_json::to_vec(&message).unwrap();
/// let signature: String = sign_zap_webhook(&body, "webhook-secret").unwrap();
/// assert!(signature.starts_with("sha256="));
/// ```
#[must_use]
pub fn make_zap_inbound(options: ZapInboundOptions) -> ZapInboundMessage {
    ZapInboundMessage {
        event: options.event,
        message_id: options.message_id,
        from_: options.from_,
        chat_key: options.chat_key,
        push_name: options.push_name,
        text: options.text,
        media_type: options.media_type,
        media_url: options.media_url,
        timestamp: options.timestamp,
        extra: Map::new(),
    }
}

/// The keyword arguments of [`make_zap_status`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ZapStatusOptions {
    /// The outbound id [`ZapClient`] got when it sent the message.
    pub id: String,
    /// Where the message is now.
    pub status: AcceptedResponseStatus,
    /// The API consumer that sent it.
    pub consumer: String,
    /// The phone it went to.
    pub to: String,
    /// The kind of message.
    pub kind: String,
    /// WhatsApp's own id.
    pub wa_message_id: Option<String>,
    /// Why it failed.
    pub error: Option<String>,
    /// When it changed.
    pub timestamp: DateTime<Utc>,
    /// The event; `None` is the one of `status`.
    pub event: Option<ZapWebhookEventEnum>,
}

impl Default for ZapStatusOptions {
    fn default() -> Self {
        Self {
            id: "out-1".to_owned(),
            status: AcceptedResponseStatus::Delivered,
            consumer: "test-consumer".to_owned(),
            to: DEFAULT_PHONE.to_owned(),
            kind: ZapOutboundKindEnum::Text.as_str().to_owned(),
            wa_message_id: None,
            error: None,
            timestamp: DEFAULT_TIMESTAMP,
            event: None,
        }
    }
}

/// A status the gateway sends no webhook for: Python's `ValueError`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ZapStatusEventError(pub AcceptedResponseStatus);

impl fmt::Display for ZapStatusEventError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "status {} has no webhook event; pass one of sent, delivered, read, failed or \
             specify `event` explicitly",
            repr_str(self.0.as_str())
        )
    }
}

impl std::error::Error for ZapStatusEventError {}

/// The webhook of a status change.
///
/// # Errors
///
/// [`ZapStatusEventError`] when `options.event` is `None` and the status is
/// `queued` or `sending`.
pub fn make_zap_status(
    options: ZapStatusOptions,
) -> Result<ZapStatusCallback, ZapStatusEventError> {
    let event: ZapWebhookEventEnum = match (options.event, options.status) {
        (Some(event), _) => event,
        (None, AcceptedResponseStatus::Sent) => ZapWebhookEventEnum::MessageSent,
        (None, AcceptedResponseStatus::Delivered) => ZapWebhookEventEnum::MessageDelivered,
        (None, AcceptedResponseStatus::Read) => ZapWebhookEventEnum::MessageRead,
        (None, AcceptedResponseStatus::Failed) => ZapWebhookEventEnum::MessageFailed,
        (None, status @ (AcceptedResponseStatus::Queued | AcceptedResponseStatus::Sending)) => {
            return Err(ZapStatusEventError(status));
        }
    };
    Ok(ZapStatusCallback {
        event,
        id: options.id,
        consumer: options.consumer,
        to: options.to,
        kind: options.kind,
        status: options.status,
        wa_message_id: options.wa_message_id,
        error: options.error,
        timestamp: options.timestamp,
        extra: Map::new(),
    })
}
