//! The bodies the zap-api gateway takes and answers.
//!
//! Port of `tempest_fastapi_sdk.integrations.messaging.zap.schemas`, which is
//! generated from the gateway's OpenAPI document. A request body is a plain
//! struct whose [`Validate`] applies the constraints of the document;
//! [`ZapClient`](super::ZapClient) runs it before sending, with surrounding
//! whitespace stripped, as building the Pydantic model does. A response keeps
//! unknown fields in `extra`.

use std::sync::LazyLock;

use axum::body::Bytes;
use chrono::{DateTime, Utc};
use fancy_regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::integrations::messaging::wire::{Rule, WireBody, WireField, lax, nullable, wire_enum};
use crate::schemas::input::InputErrors;
use crate::schemas::{Validate, ValidateError, utc_datetime};

/// A phone number, digits only.
static PHONE_PATTERN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\d{10,15}$").expect("a valid pattern"));

/// A phone number, or its JID.
static CHAT_PATTERN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\d{10,15}(@s\.whatsapp\.net)?$").expect("a valid pattern"));

/// A file name with no path separator.
static FILE_NAME_PATTERN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[^\\/\x00]+$").expect("a valid pattern"));

const PHONE: Rule = Rule::ANY.matching(&PHONE_PATTERN);
const CHAT: Rule = Rule::length(1, 128).matching(&CHAT_PATTERN);
const MESSAGE_ID: Rule = Rule::length(1, 128);
const BASE64: Rule = Rule::length(1, 14_000_000);
const MEDIA: Rule = Rule::length(1, 8192);
const FILE_NAME: Rule = Rule::length(1, 255).matching(&FILE_NAME_PATTERN);
const CAPTION: Rule = Rule::at_most(4096);

wire_enum! {
    /// Where a queued message is on its way to the recipient.
    AcceptedResponseStatus {
        /// `queued`: in the gateway's outbox.
        Queued => "queued",
        /// `sending`: being handed to `WhatsApp`.
        Sending => "sending",
        /// `sent`: `WhatsApp` accepted it.
        Sent => "sent",
        /// `delivered`: the recipient's device received it.
        Delivered => "delivered",
        /// `read`: the recipient opened it.
        Read => "read",
        /// `failed`: the gateway gave up.
        Failed => "failed",
    }
}

wire_enum! {
    /// Who wrote a stored message.
    HistoryMessageDirection {
        /// `incoming`: the other side.
        Incoming => "incoming",
        /// `outgoing`: this session.
        Outgoing => "outgoing",
    }
}

wire_enum! {
    /// The state of the `WhatsApp` session.
    SessionStatusResponseStatus {
        /// `disconnected`: not paired, or logged out.
        Disconnected => "disconnected",
        /// `connecting`: waiting for the pairing or for the socket.
        Connecting => "connecting",
        /// `connected`: ready to send.
        Connected => "connected",
    }
}

wire_enum! {
    /// What the presence indicator shows.
    TypingRequestState {
        /// `composing`: typing.
        Composing => "composing",
        /// `recording`: recording audio.
        Recording => "recording",
        /// `paused`: clears the indicator.
        Paused => "paused",
    }
}

impl WireField for TypingRequestState {
    fn wire(&self, _name: &str, _rule: &Rule, _errors: &mut InputErrors) -> Option<Value> {
        Some(Value::from(self.as_str()))
    }
}

/// A request body as it goes out.
pub(super) trait RequestBody {
    /// The checked JSON body.
    fn wire_body(&self) -> Result<Value, ValidateError>;
}

/// Check the fields of a request body in declaration order.
macro_rules! checked {
    ($name:ident { $($field:ident => $wire:literal, $rule:expr;)+ }) => {
        impl RequestBody for $name {
            fn wire_body(&self) -> Result<Value, ValidateError> {
                let mut body: WireBody = WireBody::default();
                $(body.put($wire, &self.$field, &$rule);)+
                body.finish()
            }
        }

        impl Validate for $name {
            fn validate(&self) -> Result<(), ValidateError> {
                self.wire_body().map(|_| ())
            }
        }
    };
}

/// The answer of every send: the outbox row, not a delivery.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AcceptedResponse {
    /// The outbox row id every status callback carries. `None` when the
    /// gateway runs without persistence and already sent the message.
    #[serde(deserialize_with = "lax")]
    pub id: Option<String>,
    /// The status of that row, `None` without persistence.
    #[serde(deserialize_with = "nullable")]
    pub status: Option<AcceptedResponseStatus>,
    /// Whether the idempotency key was already used, so nothing was enqueued.
    #[serde(deserialize_with = "lax")]
    pub deduped: bool,
    /// Fields this release does not name.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// Whether a number is on `WhatsApp`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CheckNumberResponse {
    /// The number asked about.
    #[serde(deserialize_with = "lax")]
    pub number: String,
    /// Whether it is registered.
    #[serde(deserialize_with = "lax")]
    pub exists: bool,
    /// Its JID, when registered.
    #[serde(deserialize_with = "lax")]
    pub jid: Option<String>,
    /// Fields this release does not name.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// The body of a refused request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ErrorResponse {
    /// What went wrong.
    #[serde(deserialize_with = "lax")]
    pub error: String,
}

/// One stored message of a conversation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HistoryMessage {
    /// The `WhatsApp` message id.
    #[serde(rename = "messageId", alias = "message_id", deserialize_with = "lax")]
    pub message_id: String,
    /// Who wrote it.
    pub direction: HistoryMessageDirection,
    /// The text or caption.
    #[serde(deserialize_with = "lax")]
    pub text: Option<String>,
    /// The media category.
    #[serde(rename = "mediaType", alias = "media_type", deserialize_with = "lax")]
    pub media_type: Option<String>,
    /// When it was sent.
    #[serde(serialize_with = "utc_datetime::serialize", deserialize_with = "lax")]
    pub timestamp: DateTime<Utc>,
    /// Fields this release does not name.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// A stored conversation, newest message first.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HistoryResponse {
    /// The conversation asked for.
    #[serde(deserialize_with = "lax")]
    pub chat: String,
    /// Its messages.
    pub messages: Vec<HistoryMessage>,
    /// Fields this release does not name.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// Where the pairing QR is.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct QrResponse {
    /// The authenticated URL of the pairing image, not the code itself.
    #[serde(deserialize_with = "lax")]
    pub qr: String,
    /// Fields this release does not name.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// The answer of starting the session.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionStartResponse {
    /// The state of the session.
    pub status: SessionStatusResponseStatus,
    /// The authenticated URL of the pairing image, when pairing is needed.
    #[serde(deserialize_with = "lax")]
    pub qr: Option<String>,
    /// Fields this release does not name.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// The state of the session.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionStatusResponse {
    /// The state of the session.
    pub status: SessionStatusResponseStatus,
    /// Fields this release does not name.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// An emoji reaction to a message.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReactionRequest {
    /// Recipient phone number, digits only, or its JID.
    pub to: String,
    /// The message reacted to.
    #[serde(rename = "messageId", alias = "message_id")]
    pub message_id: String,
    /// The emoji; empty removes the reaction.
    pub emoji: String,
}

checked!(ReactionRequest {
    to => "to", CHAT;
    message_id => "messageId", MESSAGE_ID;
    emoji => "emoji", Rule::at_most(16);
});

/// The messages to mark as read.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReadRequest {
    /// Recipient phone number, digits only, or its JID.
    pub to: String,
    /// The messages read, 1 to 100.
    #[serde(rename = "messageIds", alias = "message_ids")]
    pub message_ids: Vec<String>,
}

checked!(ReadRequest {
    to => "to", CHAT;
    message_ids => "messageIds", Rule::length(1, 100);
});

/// An audio file sent as base64.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SendAudioBase64Request {
    /// Recipient phone number, digits only.
    pub to: String,
    /// Message id being replied to, quoted above this one.
    #[serde(
        rename = "replyTo",
        alias = "reply_to",
        skip_serializing_if = "Option::is_none"
    )]
    pub reply_to: Option<String>,
    /// File contents, base64-encoded. A `data:` URL prefix is accepted.
    pub data: String,
}

checked!(SendAudioBase64Request {
    to => "to", PHONE;
    reply_to => "replyTo", MESSAGE_ID;
    data => "data", BASE64;
});

/// An audio file the gateway fetches by URL.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SendAudioRequest {
    /// Recipient phone number, digits only.
    pub to: String,
    /// Message id being replied to, quoted above this one.
    #[serde(
        rename = "replyTo",
        alias = "reply_to",
        skip_serializing_if = "Option::is_none"
    )]
    pub reply_to: Option<String>,
    /// URL the gateway fetches the file from.
    pub media: String,
}

checked!(SendAudioRequest {
    to => "to", PHONE;
    reply_to => "replyTo", MESSAGE_ID;
    media => "media", MEDIA;
});

/// A document sent as base64.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SendDocumentBase64Request {
    /// Recipient phone number, digits only.
    pub to: String,
    /// Message id being replied to, quoted above this one.
    #[serde(
        rename = "replyTo",
        alias = "reply_to",
        skip_serializing_if = "Option::is_none"
    )]
    pub reply_to: Option<String>,
    /// File contents, base64-encoded. A `data:` URL prefix is accepted.
    pub data: String,
    /// Name the recipient sees.
    #[serde(rename = "fileName", alias = "file_name")]
    pub file_name: String,
}

checked!(SendDocumentBase64Request {
    to => "to", PHONE;
    reply_to => "replyTo", MESSAGE_ID;
    data => "data", BASE64;
    file_name => "fileName", FILE_NAME;
});

/// A document the gateway fetches by URL.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SendDocumentRequest {
    /// Recipient phone number, digits only.
    pub to: String,
    /// Message id being replied to, quoted above this one.
    #[serde(
        rename = "replyTo",
        alias = "reply_to",
        skip_serializing_if = "Option::is_none"
    )]
    pub reply_to: Option<String>,
    /// URL the gateway fetches the file from.
    pub media: String,
    /// Name the recipient sees.
    #[serde(rename = "fileName", alias = "file_name")]
    pub file_name: String,
}

checked!(SendDocumentRequest {
    to => "to", PHONE;
    reply_to => "replyTo", MESSAGE_ID;
    media => "media", MEDIA;
    file_name => "fileName", FILE_NAME;
});

/// An image sent as base64.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SendImageBase64Request {
    /// Recipient phone number, digits only.
    pub to: String,
    /// Message id being replied to, quoted above this one.
    #[serde(
        rename = "replyTo",
        alias = "reply_to",
        skip_serializing_if = "Option::is_none"
    )]
    pub reply_to: Option<String>,
    /// File contents, base64-encoded. A `data:` URL prefix is accepted.
    pub data: String,
    /// Text shown under the media.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub caption: Option<String>,
}

checked!(SendImageBase64Request {
    to => "to", PHONE;
    reply_to => "replyTo", MESSAGE_ID;
    data => "data", BASE64;
    caption => "caption", CAPTION;
});

/// An image the gateway fetches by URL.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SendImageRequest {
    /// Recipient phone number, digits only.
    pub to: String,
    /// Message id being replied to, quoted above this one.
    #[serde(
        rename = "replyTo",
        alias = "reply_to",
        skip_serializing_if = "Option::is_none"
    )]
    pub reply_to: Option<String>,
    /// URL the gateway fetches the file from.
    pub media: String,
    /// Text shown under the media.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub caption: Option<String>,
}

checked!(SendImageRequest {
    to => "to", PHONE;
    reply_to => "replyTo", MESSAGE_ID;
    media => "media", MEDIA;
    caption => "caption", CAPTION;
});

/// A video sent as base64.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SendVideoBase64Request {
    /// Recipient phone number, digits only.
    pub to: String,
    /// Message id being replied to, quoted above this one.
    #[serde(
        rename = "replyTo",
        alias = "reply_to",
        skip_serializing_if = "Option::is_none"
    )]
    pub reply_to: Option<String>,
    /// File contents, base64-encoded. A `data:` URL prefix is accepted.
    pub data: String,
    /// Text shown under the media.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub caption: Option<String>,
}

checked!(SendVideoBase64Request {
    to => "to", PHONE;
    reply_to => "replyTo", MESSAGE_ID;
    data => "data", BASE64;
    caption => "caption", CAPTION;
});

/// A video the gateway fetches by URL.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SendVideoRequest {
    /// Recipient phone number, digits only.
    pub to: String,
    /// Message id being replied to, quoted above this one.
    #[serde(
        rename = "replyTo",
        alias = "reply_to",
        skip_serializing_if = "Option::is_none"
    )]
    pub reply_to: Option<String>,
    /// URL the gateway fetches the file from.
    pub media: String,
    /// Text shown under the media.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub caption: Option<String>,
}

checked!(SendVideoRequest {
    to => "to", PHONE;
    reply_to => "replyTo", MESSAGE_ID;
    media => "media", MEDIA;
    caption => "caption", CAPTION;
});

/// A text message.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SendTextRequest {
    /// Recipient phone number, digits only.
    pub to: String,
    /// Message id being replied to, quoted above this one.
    #[serde(
        rename = "replyTo",
        alias = "reply_to",
        skip_serializing_if = "Option::is_none"
    )]
    pub reply_to: Option<String>,
    /// The message, 1 to 4096 characters.
    pub text: String,
}

checked!(SendTextRequest {
    to => "to", PHONE;
    reply_to => "replyTo", MESSAGE_ID;
    text => "text", Rule::length(1, 4096);
});

/// A typing or recording indicator.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TypingRequest {
    /// Recipient phone number, digits only, or its JID.
    pub to: String,
    /// What to show.
    pub state: TypingRequestState,
}

checked!(TypingRequest {
    to => "to", CHAT;
    state => "state", Rule::ANY;
});

/// Declare the form of one upload route: the file, the recipient and the
/// text parts, with the constraints of the document.
macro_rules! upload_form {
    ($(#[$meta:meta])* $name:ident { $($(#[$field_meta:meta])* $field:ident => $wire:literal, $rule:expr;)+ }) => {
        $(#[$meta])*
        ///
        /// [`ZapClient`](super::ZapClient) sends the values as given, as the
        /// Python method does; call [`Validate::validate`] to check them
        /// first.
        #[derive(Debug, Clone, Default, PartialEq, Eq)]
        pub struct $name {
            /// Recipient phone number, digits only.
            pub to: String,
            /// The file itself.
            pub file: Bytes,
            $($(#[$field_meta])* pub $field: Option<String>,)+
        }

        impl Validate for $name {
            fn validate(&self) -> Result<(), ValidateError> {
                let mut body: WireBody = WireBody::default();
                body.put("to", &self.to, &PHONE);
                $(body.put($wire, &self.$field, &$rule);)+
                body.finish().map(|_| ())
            }
        }

        impl $name {
            /// The text parts of the form, in the order they go out.
            pub(super) fn text_parts(&self) -> Vec<(String, String)> {
                let optional: Vec<(&str, &Option<String>)> = vec![$(($wire, &self.$field)),+];
                std::iter::once(("to".to_owned(), self.to.clone()))
                    .chain(optional.into_iter().filter_map(|(name, value)| {
                        value.as_ref().map(|value| (name.to_owned(), value.clone()))
                    }))
                    .collect()
            }
        }
    };
}

upload_form! {
    /// An audio file uploaded with the request.
    UploadAudioForm {
        /// Message id being replied to, quoted above this one.
        reply_to => "replyTo", Rule::at_most(128);
    }
}

upload_form! {
    /// A document uploaded with the request.
    UploadDocumentForm {
        /// Name the recipient sees; `None` leaves the part's own, `upload`.
        file_name => "fileName", Rule::at_most(255);
        /// Message id being replied to, quoted above this one.
        reply_to => "replyTo", Rule::at_most(128);
    }
}

upload_form! {
    /// An image uploaded with the request.
    UploadImageForm {
        /// Text shown under the media.
        caption => "caption", CAPTION;
        /// Message id being replied to, quoted above this one.
        reply_to => "replyTo", Rule::at_most(128);
    }
}

upload_form! {
    /// A video uploaded with the request.
    UploadVideoForm {
        /// Text shown under the media.
        caption => "caption", CAPTION;
        /// Message id being replied to, quoted above this one.
        reply_to => "replyTo", Rule::at_most(128);
    }
}
