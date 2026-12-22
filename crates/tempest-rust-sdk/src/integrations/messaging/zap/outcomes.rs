//! What the inbox did with a delivery, and the response bodies: always
//! compiled, so a client of the service shares them.

use serde::{Deserialize, Serialize, Serializer};

use super::webhooks::{ZapInboundMessage, ZapJidServerEnum};
use crate::integrations::messaging::wire::wire_enum;
use crate::schemas::{BaseResponseSchema, strip_whitespace};

wire_enum! {
    /// What `ZapInbox::claim` did with an incoming message.
    ZapInboundOutcomeEnum {
        /// `stored`: stored for the first time.
        Stored => "stored",
        /// `duplicate`: already stored, a repeat of the same `messageId`.
        Duplicate => "duplicate",
        /// `media-lost`: stored, but the media it announced never reached the
        /// gateway. `WhatsApp` does not serve it again.
        MediaLost => "media-lost",
        /// `skipped`: written from a server outside the accepted ones, and
        /// not stored.
        Skipped => "skipped",
    }
}

wire_enum! {
    /// What `ZapInbox::track` did with a status callback.
    ZapStatusOutcomeEnum {
        /// `applied`: the status advanced the stored one, or created the row.
        Applied => "applied",
        /// `stale`: it repeats or steps down what is stored, and was ignored.
        Stale => "stale",
    }
}

/// The servers a one-to-one conversation is written from.
pub const DEFAULT_ACCEPTED_SERVERS: &[ZapJidServerEnum] =
    &[ZapJidServerEnum::User, ZapJidServerEnum::Lid];

/// The outcomes of a newly stored message, the ones a reply may follow.
pub const REPLYABLE_OUTCOMES: &[ZapInboundOutcomeEnum] = &[
    ZapInboundOutcomeEnum::Stored,
    ZapInboundOutcomeEnum::MediaLost,
];

/// What a webhook route did with a delivery.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ZapWebhookOutcome {
    /// An incoming message was claimed.
    Inbound(ZapInboundOutcomeEnum),
    /// A status callback was tracked.
    Status(ZapStatusOutcomeEnum),
    /// `ignored`: the event is not handled.
    Ignored,
}

impl ZapWebhookOutcome {
    /// The value on the wire.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Inbound(outcome) => outcome.as_str(),
            Self::Status(outcome) => outcome.as_str(),
            Self::Ignored => "ignored",
        }
    }
}

impl Serialize for ZapWebhookOutcome {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

/// The `200` body of a route built around `ZapInbox`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ZapWebhookResponseSchema {
    /// What happened to the delivery.
    pub status: ZapWebhookOutcome,
    /// The `event` as delivered, when the route echoes it.
    pub event: Option<String>,
}

/// A stored incoming message as an API returns it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ZapInboundMessageResponseSchema {
    /// The id, the active flag and the timestamps.
    #[serde(flatten)]
    pub base: BaseResponseSchema,
    /// The `WhatsApp` message id.
    #[serde(deserialize_with = "strip_whitespace::string")]
    pub message_id: String,
    /// The sender's phone digits, `None` when they could not be resolved.
    #[serde(default, deserialize_with = "strip_whitespace::option")]
    pub chat_key: Option<String>,
    /// The sender's display name.
    #[serde(default, deserialize_with = "strip_whitespace::option")]
    pub push_name: Option<String>,
    /// The text or caption, whitespace kept.
    #[serde(default)]
    pub text: Option<String>,
    /// The media category, `None` for a plain text.
    #[serde(default, deserialize_with = "strip_whitespace::option")]
    pub media_type: Option<String>,
}

/// A tracked send as an API returns it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ZapDeliveryResponseSchema {
    /// The id, the active flag and the timestamps.
    #[serde(flatten)]
    pub base: BaseResponseSchema,
    /// The gateway's outbox row id.
    #[serde(deserialize_with = "strip_whitespace::string")]
    pub outbound_id: String,
    /// The recipient's phone digits.
    #[serde(deserialize_with = "strip_whitespace::string")]
    pub chat_key: String,
    /// The key of the send, `None` when a callback created the row.
    #[serde(default, deserialize_with = "strip_whitespace::option")]
    pub idempotency_key: Option<String>,
    /// The last known status.
    #[serde(deserialize_with = "strip_whitespace::string")]
    pub status: String,
    /// Why the send failed.
    #[serde(default, deserialize_with = "strip_whitespace::option")]
    pub error: Option<String>,
}

/// Whether a claimed message can be answered: it was just stored, it has a
/// recipient key (an unmapped LID has none) and, with `require_text`, a text
/// or caption.
#[must_use]
pub fn is_replyable(
    outcome: ZapInboundOutcomeEnum,
    message: &ZapInboundMessage,
    require_text: bool,
) -> bool {
    let filled = |value: &Option<String>| value.as_ref().is_some_and(|text| !text.is_empty());
    REPLYABLE_OUTCOMES.contains(&outcome)
        && filled(&message.chat_key)
        && (!require_text || filled(&message.text))
}
