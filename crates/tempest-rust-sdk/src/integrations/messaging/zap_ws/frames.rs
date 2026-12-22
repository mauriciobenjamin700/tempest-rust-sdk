//! The frames, checked with the constraints of the gateway's `AsyncAPI`
//! document. The `action` and `type` tags are the enum variants, so a frame
//! with the wrong one cannot be built.

use std::fmt;
use std::sync::LazyLock;

use fancy_regex::Regex;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::integrations::messaging::wire::{Rule, WireBody, describe, lax, wire_enum};
use crate::python::{dumps_ascii, repr_value};
use crate::schemas::{Validate, ValidateError};

/// Where a gateway on this machine listens.
pub const DEFAULT_URL: &str = "ws://127.0.0.1:3000/ws";

/// `*`, a phone number or a JID.
static ROOM_PATTERN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(\*|\d{10,15}|[A-Za-z0-9._-]+@[A-Za-z0-9.-]+)$").expect("a valid pattern")
});

/// A phone number or a JID.
static RECIPIENT_PATTERN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(\d{10,15}|[A-Za-z0-9._-]+@[A-Za-z0-9.-]+)$").expect("a valid pattern")
});

const ROOM: Rule = Rule::length(1, 128).matching(&ROOM_PATTERN);
const RECIPIENT: Rule = Rule::length(1, 128).matching(&RECIPIENT_PATTERN);

wire_enum! {
    /// What the gateway acknowledged.
    AckFrameEvent {
        /// `subscribed`: the room was joined.
        Subscribed => "subscribed",
        /// `unsubscribed`: the room was left.
        Unsubscribed => "unsubscribed",
        /// `accepted`: the message went to the outbox.
        Accepted => "accepted",
    }
}

wire_enum! {
    /// Who wrote a message.
    ServerMessageFramePayloadDirection {
        /// `incoming`: the other side.
        Incoming => "incoming",
        /// `outgoing`: this session.
        Outgoing => "outgoing",
    }
}

/// Follow a room: a phone number, a JID, or `*` for every conversation.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SubscribeFrame {
    /// The room.
    pub room: String,
}

/// Stop following a room.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UnsubscribeFrame {
    /// The room.
    pub room: String,
}

/// Send a text.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SendFrame {
    /// The recipient's phone number or JID.
    pub room: String,
    /// The message, 1 to 4096 characters.
    pub text: String,
}

/// A frame the client sends.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ZapStreamClientFrame {
    /// `{"action": "subscribe"}`.
    Subscribe(SubscribeFrame),
    /// `{"action": "unsubscribe"}`.
    Unsubscribe(UnsubscribeFrame),
    /// `{"action": "send"}`.
    Send(SendFrame),
}

impl ZapStreamClientFrame {
    /// The checked frame.
    fn wire_body(&self) -> Result<Value, ValidateError> {
        let mut body: WireBody = WireBody::default();
        let action = |body: &mut WireBody, name: &str| {
            body.put("action", &name.to_owned(), &Rule::ANY);
        };
        match self {
            Self::Subscribe(frame) => {
                action(&mut body, "subscribe");
                body.put("room", &frame.room, &ROOM);
            }
            Self::Unsubscribe(frame) => {
                action(&mut body, "unsubscribe");
                body.put("room", &frame.room, &ROOM);
            }
            Self::Send(frame) => {
                action(&mut body, "send");
                body.put("room", &frame.room, &RECIPIENT);
                body.put("text", &frame.text, &Rule::length(1, 4096));
            }
        }
        body.finish()
    }

    /// The text to put on the socket, byte for byte Python's `json.dumps`.
    ///
    /// # Errors
    ///
    /// [`ValidateError`] when the room or the text breaks a constraint of the
    /// document.
    pub fn to_json(&self) -> Result<String, ValidateError> {
        self.wire_body().map(|body| dumps_ascii(&body, false))
    }
}

impl Validate for ZapStreamClientFrame {
    fn validate(&self) -> Result<(), ValidateError> {
        self.wire_body().map(|_| ())
    }
}

/// The gateway accepted a client frame.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AckFrame {
    /// What it acknowledged.
    pub event: AckFrameEvent,
    /// The room it was about.
    #[serde(deserialize_with = "lax")]
    pub room: String,
}

/// The gateway refused a client frame.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ErrorFrame {
    /// Why.
    #[serde(deserialize_with = "lax")]
    pub message: String,
}

/// A message of a followed room.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServerMessageFramePayload {
    /// The JID of the conversation.
    #[serde(rename = "remoteJid", alias = "remote_jid", deserialize_with = "lax")]
    pub remote_jid: String,
    /// The `WhatsApp` message id.
    #[serde(rename = "messageId", alias = "message_id", deserialize_with = "lax")]
    pub message_id: String,
    /// Who wrote it.
    pub direction: ServerMessageFramePayloadDirection,
    /// The text or caption.
    #[serde(deserialize_with = "lax")]
    pub text: Option<String>,
    /// The media category.
    #[serde(rename = "mediaType", alias = "media_type", deserialize_with = "lax")]
    pub media_type: Option<String>,
    /// When it was sent, as delivered.
    #[serde(deserialize_with = "lax")]
    pub timestamp: String,
}

/// A frame carrying a message.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServerMessageFrame {
    /// The message.
    pub payload: ServerMessageFramePayload,
}

/// A frame the gateway sends. Serializes with its `type`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum ZapStreamServerFrame {
    /// `{"type": "ack"}`.
    Ack(AckFrame),
    /// `{"type": "error"}`.
    Error(ErrorFrame),
    /// `{"type": "message"}`.
    Message(ServerMessageFrame),
}

impl ZapStreamServerFrame {
    /// Read one text frame.
    ///
    /// # Errors
    ///
    /// [`ZapStreamFrameError::Json`] when it is not JSON,
    /// [`ZapStreamFrameError::Unknown`] when the document declares no such
    /// `type`, and [`ZapStreamFrameError::Invalid`] when the frame breaks its
    /// declaration.
    pub fn parse(text: &str) -> Result<Self, ZapStreamFrameError> {
        serde_json::from_str(text)
            .map_err(ZapStreamFrameError::Json)
            .and_then(Self::from_payload)
    }

    /// Read one frame, text or binary: Python hands both to `json.loads`.
    #[cfg(feature = "websocket")]
    pub(super) fn parse_bytes(frame: &[u8]) -> Result<Self, ZapStreamFrameError> {
        serde_json::from_slice(frame)
            .map_err(ZapStreamFrameError::Json)
            .and_then(Self::from_payload)
    }

    /// Read a decoded frame by its `type`.
    fn from_payload(payload: Value) -> Result<Self, ZapStreamFrameError> {
        match payload.get("type").and_then(Value::as_str) {
            Some("ack") => {
                let frame: AckFrame = decode(payload)?;
                checked("room", &frame.room, &ROOM)?;
                Ok(Self::Ack(frame))
            }
            Some("error") => {
                let frame: ErrorFrame = decode(payload)?;
                checked("message", &frame.message, &Rule::at_least(1))?;
                Ok(Self::Error(frame))
            }
            Some("message") => decode(payload).map(Self::Message),
            _ => Err(ZapStreamFrameError::Unknown {
                tag: payload.get("type").cloned().unwrap_or(Value::Null),
                payload,
            }),
        }
    }
}

/// Decode a frame whose `type` is known.
fn decode<T: DeserializeOwned>(payload: Value) -> Result<T, ZapStreamFrameError> {
    serde_json::from_value(payload).map_err(|error| ZapStreamFrameError::Invalid(error.to_string()))
}

/// Check one text of a frame.
fn checked(name: &str, text: &String, rule: &Rule) -> Result<(), ZapStreamFrameError> {
    let mut body: WireBody = WireBody::default();
    body.put(name, text, rule);
    body.finish()
        .map(|_| ())
        .map_err(|error| ZapStreamFrameError::Invalid(describe(&error)))
}

/// Why a frame of the gateway could not be read.
#[derive(Debug)]
#[non_exhaustive]
pub enum ZapStreamFrameError {
    /// The document declares no frame with this `type`.
    Unknown {
        /// The `type` received, null when there is none.
        tag: Value,
        /// The whole frame.
        payload: Value,
    },
    /// A declared frame with a missing or wrong field.
    Invalid(String),
    /// Not JSON.
    Json(serde_json::Error),
}

impl fmt::Display for ZapStreamFrameError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unknown { tag, .. } => {
                write!(formatter, "unknown inbound frame {}", repr_value(tag))
            }
            Self::Invalid(message) => write!(formatter, "invalid inbound frame: {message}"),
            Self::Json(error) => write!(formatter, "inbound frame is not JSON: {error}"),
        }
    }
}

impl std::error::Error for ZapStreamFrameError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Json(error) => Some(error),
            _ => None,
        }
    }
}

/// The headers of the upgrade request. `Debug` hides the key.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SocketHeaders {
    /// The consumer's API key, the same the HTTP routes take.
    #[serde(rename = "x-api-key", alias = "x_api_key", deserialize_with = "lax")]
    pub x_api_key: String,
}

impl fmt::Debug for SocketHeaders {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("SocketHeaders")
            .field("x_api_key", &"***")
            .finish()
    }
}
