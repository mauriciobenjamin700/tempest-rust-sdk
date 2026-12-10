//! Request and response bodies, and the bounds the requests are held to:
//! the port of `tempest_fastapi_sdk.chat.schemas`.

use chrono::{DateTime, Utc};
use serde::Serialize;
use serde_json::{Map, Value};
use uuid::Uuid;

use crate::chat::constants::{ConversationKindEnum, MessageKindEnum, ParticipantRoleEnum};
use crate::schemas::utc_datetime;

/// Longest body, in characters, a posted or edited message may carry.
///
/// The column is `TEXT`, so without a bound the only ceiling is the
/// request size the server accepts, and every reader of the thread then
/// downloads that body on every history page.
pub const MESSAGE_BODY_MAX_LENGTH: usize = 65_536;

/// Most attachment ids a single message may claim. Each id costs a lookup
/// and an `UPDATE` on the post path.
pub const MESSAGE_ATTACHMENTS_MAX: usize = 32;

/// Most conversations one forward may fan out to: a forward writes one
/// message, its attachment rows and one SSE publish per target.
pub const FORWARD_TARGETS_MAX: usize = 20;

/// Most user ids one request may add to a conversation; a larger group is
/// built across several requests.
pub const PARTICIPANT_IDS_MAX: usize = 256;

/// Largest `page_size` the chat router accepts for the history page.
pub const MESSAGES_PAGE_SIZE_MAX: i64 = 100;

/// How many characters of the parent's body a reply preview carries.
pub const REPLY_EXCERPT_LENGTH: usize = 120;

/// The quoted parent a reply renders above itself.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ReplyPreviewSchema {
    /// The parent message.
    pub id: Uuid,
    /// Who sent the parent.
    pub sender_id: Uuid,
    /// The parent's kind.
    pub kind: MessageKindEnum,
    /// The first [`REPLY_EXCERPT_LENGTH`] characters of the parent's body;
    /// empty when the parent was revoked or is before the reader's history.
    pub excerpt: String,
    /// Whether the parent was deleted for everyone.
    pub revoked: bool,
    /// When the parent was sent.
    #[serde(with = "utc_datetime::option")]
    pub created_at: Option<DateTime<Utc>>,
}

/// A stored attachment.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AttachmentResponseSchema {
    /// The attachment id.
    pub id: Uuid,
    /// Order within the message, 0-based.
    pub position: i64,
    /// Storage key of the stored file.
    pub storage_key: String,
    /// Storage key of the generated preview.
    pub thumbnail_key: Option<String>,
    /// Original filename.
    pub filename: String,
    /// Content type sniffed from the bytes.
    pub mime_type: String,
    /// Size of the stored object, in bytes.
    pub size_bytes: i64,
    /// Pixel width.
    pub width: Option<i64>,
    /// Pixel height.
    pub height: Option<i64>,
    /// Duration in milliseconds.
    pub duration_ms: Option<i64>,
    /// Amplitude buckets of a voice note; empty when the row has none.
    pub waveform: Vec<i64>,
}

/// One emoji on a message, with who used it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ReactionSummarySchema {
    /// The emoji.
    pub emoji: String,
    /// How many people reacted with it.
    pub count: i64,
    /// Who reacted with it, in reaction order.
    pub user_ids: Vec<Uuid>,
}

/// How many of the other participants a message reached.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize)]
pub struct ReceiptCountsSchema {
    /// Participants whose delivery watermark passed the message.
    pub delivered: i64,
    /// Participants whose read watermark passed the message.
    pub read: i64,
    /// Participants other than the sender.
    pub total: i64,
}

/// The body of a posted message.
#[derive(Debug, Clone, PartialEq, crate::Schema)]
pub struct MessageCreateSchema {
    /// The text, or the caption of a media message.
    #[schema(default, max_length = 65536)]
    pub body: String,
    /// What the message carries.
    #[schema(default = MessageKindEnum::Text)]
    pub kind: MessageKindEnum,
    /// Sender-generated id making a retried send idempotent.
    #[schema(max_length = 64)]
    pub client_id: Option<String>,
    /// The message replied to, in the same conversation.
    pub reply_to_id: Option<Uuid>,
    /// Uploaded attachments this message claims, in order.
    #[schema(default, max_length = 32)]
    pub attachment_ids: Vec<Uuid>,
    /// Kind-specific structured data.
    pub payload: Option<Map<String, Value>>,
}

impl MessageCreateSchema {
    /// A text message with `body` and every other field at its default:
    /// what Python builds when `post_message` gets a `str`.
    #[must_use]
    pub fn text(body: impl Into<String>) -> Self {
        Self {
            body: body.into(),
            kind: MessageKindEnum::Text,
            client_id: None,
            reply_to_id: None,
            attachment_ids: Vec::new(),
            payload: None,
        }
    }
}

/// The body of an edit.
#[derive(Debug, Clone, PartialEq, Eq, crate::Schema)]
pub struct MessageEditSchema {
    /// The new text.
    #[schema(max_length = 65536)]
    pub body: String,
}

/// The body of a reaction.
#[derive(Debug, Clone, PartialEq, Eq, crate::Schema)]
pub struct ReactionCreateSchema {
    /// The emoji.
    #[schema(max_length = 16)]
    pub emoji: String,
}

/// The body of a read receipt.
#[derive(Debug, Clone, PartialEq, Eq, crate::Schema)]
pub struct MarkReadSchema {
    /// The message read up to; `None` is now.
    pub message_id: Option<Uuid>,
}

/// The body of a forward.
#[derive(Debug, Clone, PartialEq, Eq, crate::Schema)]
pub struct ForwardSchema {
    /// The conversations to forward to.
    #[schema(default, max_length = 20)]
    pub conversation_ids: Vec<Uuid>,
}

/// A message as the API returns it.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct MessageResponseSchema {
    /// The message id.
    pub id: Uuid,
    /// The owning conversation.
    pub conversation_id: Uuid,
    /// The sender.
    pub sender_id: Uuid,
    /// What the message carries.
    pub kind: MessageKindEnum,
    /// The text; empty once revoked.
    pub body: String,
    /// The sender's idempotency id.
    pub client_id: Option<String>,
    /// The quoted parent of a reply.
    pub reply_to: Option<ReplyPreviewSchema>,
    /// The original of a forward.
    pub forwarded_from_id: Option<Uuid>,
    /// How many hops the content has been forwarded.
    pub forward_score: i64,
    /// When the body was last edited.
    #[serde(with = "utc_datetime::option")]
    pub edited_at: Option<DateTime<Utc>>,
    /// When the message was deleted for everyone.
    #[serde(with = "utc_datetime::option")]
    pub revoked_at: Option<DateTime<Utc>>,
    /// Kind-specific structured data.
    pub payload: Option<Value>,
    /// The attachments, by position; empty without an attachment table.
    pub attachments: Vec<AttachmentResponseSchema>,
    /// The reactions, most used first; empty without a reaction table.
    pub reactions: Vec<ReactionSummarySchema>,
    /// Delivery and read counts, when asked for.
    pub receipts: Option<ReceiptCountsSchema>,
    /// When the message was sent.
    #[serde(with = "utc_datetime")]
    pub created_at: DateTime<Utc>,
}

/// A membership as the API returns it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ParticipantResponseSchema {
    /// The participant.
    pub user_id: Uuid,
    /// What the participant may do.
    pub role: ParticipantRoleEnum,
    /// When the membership started.
    #[serde(with = "utc_datetime::option")]
    pub joined_at: Option<DateTime<Utc>>,
    /// When the membership ended.
    #[serde(with = "utc_datetime::option")]
    pub left_at: Option<DateTime<Utc>>,
    /// Whether the participant pinned the thread.
    pub is_pinned: bool,
    /// Whether the participant archived the thread.
    pub is_archived: bool,
    /// Notifications suppressed until this instant.
    #[serde(with = "utc_datetime::option")]
    pub muted_until: Option<DateTime<Utc>>,
    /// The read watermark.
    #[serde(with = "utc_datetime::option")]
    pub last_read_at: Option<DateTime<Utc>>,
}

/// The body that opens a conversation.
#[derive(Debug, Clone, PartialEq, Eq, crate::Schema)]
pub struct ConversationCreateSchema {
    /// The people besides the caller.
    #[schema(default, max_length = 256)]
    pub participant_ids: Vec<Uuid>,
    /// `direct` or `group`; `None` infers it from the head count.
    pub kind: Option<ConversationKindEnum>,
    /// The group name.
    #[schema(max_length = 255)]
    pub title: Option<String>,
    /// The group's subject.
    #[schema(max_length = 512)]
    pub description: Option<String>,
}

/// The body that edits a group.
#[derive(Debug, Clone, PartialEq, Eq, crate::Schema)]
pub struct ConversationUpdateSchema {
    /// The new name; `None` keeps it.
    #[schema(max_length = 255)]
    pub title: Option<String>,
    /// The new subject; `None` keeps it.
    #[schema(max_length = 512)]
    pub description: Option<String>,
}

/// The body that changes the caller's own view of a conversation.
#[derive(Debug, Clone, PartialEq, Eq, crate::Schema)]
pub struct ParticipantPreferencesSchema {
    /// Pin or unpin; `None` keeps it.
    pub is_pinned: Option<bool>,
    /// Archive or unarchive; `None` keeps it.
    pub is_archived: Option<bool>,
    /// Mute until this instant; `None` keeps it.
    pub muted_until: Option<DateTime<Utc>>,
}

/// A conversation as the API returns it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ConversationResponseSchema {
    /// The conversation id.
    pub id: Uuid,
    /// `direct` or `group`.
    pub kind: ConversationKindEnum,
    /// The group name.
    pub title: Option<String>,
    /// The group's subject.
    pub description: Option<String>,
    /// Storage key of the group picture.
    pub avatar_path: Option<String>,
    /// Who opened it.
    pub created_by: Option<Uuid>,
    /// When it was opened.
    #[serde(with = "utc_datetime")]
    pub created_at: DateTime<Utc>,
    /// When the newest message was sent.
    #[serde(with = "utc_datetime::option")]
    pub last_message_at: Option<DateTime<Utc>>,
    /// Every membership, past ones included.
    pub participants: Vec<ParticipantResponseSchema>,
    /// Messages from others after the caller's read watermark; only in
    /// the conversation list.
    pub unread_count: Option<i64>,
}
