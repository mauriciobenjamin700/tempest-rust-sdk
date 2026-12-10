//! The five chat tables: the port of `tempest_fastapi_sdk.chat.models`.
//!
//! The service declares each one with `#[model]` and picks the table name,
//! as it subclasses the abstract Python models:
//!
//! - `conversation` adds `kind`, `title`, `description`, `avatar_path`,
//!   `created_by`, `last_message_at` and `last_message_id`
//!   ([`BaseConversationModel`]);
//! - `conversation_participant` adds the membership, its role, its history
//!   window, the per-user preferences and the read and delivery watermarks
//!   ([`BaseConversationParticipantModel`]);
//! - `message` adds the sender, the kind, the body, the idempotency
//!   `client_id`, the reply and forward links, the edit and revoke
//!   timestamps and the JSON `payload` ([`BaseMessageModel`]);
//! - `message_attachment` adds the stored file and its media metadata
//!   ([`BaseMessageAttachmentModel`]);
//! - `message_reaction` adds one emoji per user and message
//!   ([`BaseMessageReactionModel`]).
//!
//! Python's `make_*_model` build the concrete class at runtime with the
//! foreign keys; a Rust entity is a type, so the service declares the
//! `Relation`s itself. The composite constraints and indexes those
//! factories add come from [`conversation_indexes`],
//! [`participant_indexes`], [`message_indexes`], [`attachment_indexes`]
//! and [`reaction_indexes`], under the same names.

use chrono::{DateTime, Utc};
use sea_orm::sea_query::{Index, IndexCreateStatement, ValueType};
use sea_orm::{DbErr, EntityTrait, IntoActiveModel, ModelTrait};
use serde_json::Value;
use uuid::Uuid;

use crate::db::TempestModel;
use crate::db::repository::column_named;
use crate::exceptions::AppError;

/// What every chat table needs for the service to read and write it: the
/// repository's bounds, implied wherever a chat marker trait is.
pub trait ChatTable:
    TempestModel<
        Model: IntoActiveModel<<Self as EntityTrait>::ActiveModel> + Send + Sync,
        ActiveModel: Send,
    >
{
}

impl<E> ChatTable for E
where
    E: TempestModel,
    E::Model: IntoActiveModel<E::ActiveModel> + Send + Sync,
    E::ActiveModel: Send,
{
}

/// A direct thread or a group: `BaseConversationModel`. Implemented by
/// `#[model(..., conversation)]`.
pub trait BaseConversationModel: ChatTable {}

/// One user's membership of one conversation:
/// `BaseConversationParticipantModel`. Implemented by
/// `#[model(..., conversation_participant)]`.
pub trait BaseConversationParticipantModel: ChatTable {}

/// One message of a conversation: `BaseMessageModel`. Implemented by
/// `#[model(..., message)]`.
pub trait BaseMessageModel: ChatTable {}

/// A stored file, unclaimed until a message takes it:
/// `BaseMessageAttachmentModel`. Implemented by
/// `#[model(..., message_attachment)]`.
pub trait BaseMessageAttachmentModel: ChatTable {}

/// One user's emoji on one message: `BaseMessageReactionModel`.
/// Implemented by `#[model(..., message_reaction)]`.
pub trait BaseMessageReactionModel: ChatTable {}

/// The name `make_conversation_participant_model` gives its unique
/// constraint; unlike the others it does not carry the table name.
pub const PARTICIPANT_UNIQUE_CONSTRAINT: &str = "uq_participant";

/// One index over `columns` of `E`, named `name`.
fn index<E: TempestModel>(name: &str, columns: &[&str], unique: bool) -> IndexCreateStatement {
    let mut index: IndexCreateStatement = Index::create();
    index.name(name).table(E::default());
    if unique {
        index.unique();
    }
    for column in columns {
        if let Some(column) = column_named::<E>(column) {
            index.col(column);
        }
    }
    index
}

/// The table name of `E`.
fn table<E: TempestModel>() -> String {
    E::default().table_name().to_owned()
}

/// The index `make_conversation_model` adds:
/// `ix_<table>_kind_last_message_at`.
#[must_use]
pub fn conversation_indexes<E: BaseConversationModel>() -> Vec<IndexCreateStatement> {
    let name: String = format!("ix_{}_kind_last_message_at", table::<E>());
    vec![index::<E>(&name, &["kind", "last_message_at"], false)]
}

/// What `make_conversation_participant_model` adds:
/// `UNIQUE (conversation_id, user_id)` named
/// [`PARTICIPANT_UNIQUE_CONSTRAINT`], and `ix_<table>_user_archived`.
///
/// Without the unique constraint two concurrent adds of the same user both
/// insert.
#[must_use]
pub fn participant_indexes<E: BaseConversationParticipantModel>() -> Vec<IndexCreateStatement> {
    let name: String = format!("ix_{}_user_archived", table::<E>());
    vec![
        index::<E>(
            PARTICIPANT_UNIQUE_CONSTRAINT,
            &["conversation_id", "user_id"],
            true,
        ),
        index::<E>(&name, &["user_id", "is_archived"], false),
    ]
}

/// What `make_message_model` adds: `UNIQUE (sender_id, client_id)` named
/// `uq_<table>_sender_client`, the guard behind an idempotent retry, and
/// `ix_<table>_conversation_created`, the history page's index.
#[must_use]
pub fn message_indexes<E: BaseMessageModel>() -> Vec<IndexCreateStatement> {
    let table: String = table::<E>();
    vec![
        index::<E>(
            &format!("uq_{table}_sender_client"),
            &["sender_id", "client_id"],
            true,
        ),
        index::<E>(
            &format!("ix_{table}_conversation_created"),
            &["conversation_id", "created_at"],
            false,
        ),
    ]
}

/// What `make_message_attachment_model` adds:
/// `UNIQUE (message_id, position)` named `uq_<table>_position`.
#[must_use]
pub fn attachment_indexes<E: BaseMessageAttachmentModel>() -> Vec<IndexCreateStatement> {
    let name: String = format!("uq_{}_position", table::<E>());
    vec![index::<E>(&name, &["message_id", "position"], true)]
}

/// What `make_message_reaction_model` adds: `UNIQUE (message_id, user_id)`
/// named `uq_<table>_per_user`, one reaction per user and message.
#[must_use]
pub fn reaction_indexes<E: BaseMessageReactionModel>() -> Vec<IndexCreateStatement> {
    let name: String = format!("uq_{}_per_user", table::<E>());
    vec![index::<E>(&name, &["message_id", "user_id"], true)]
}

/// Read the column `name` of a chat row; a table that implements a marker
/// trait by hand without it is a `500`.
pub(crate) fn read<E: TempestModel, T: ValueType>(
    model: &E::Model,
    name: &str,
) -> Result<T, AppError> {
    let column: E::Column = column_named::<E>(name).ok_or_else(|| missing::<E>(name))?;
    T::try_from(model.get(column)).map_err(|_| missing::<E>(name))
}

/// The `500` of a column the table lacks or stores in another type.
fn missing<E: TempestModel>(name: &str) -> AppError {
    AppError::from(DbErr::Custom(format!(
        "{} has no readable column {name}",
        E::MODEL_NAME
    )))
}

/// A row as the service reads it: the stored model, to update, and its
/// fields.
#[derive(Debug, Clone)]
pub(crate) struct Loaded<E: TempestModel, R> {
    /// The stored model.
    pub(crate) model: E::Model,
    /// The fields the service reads.
    pub(crate) row: R,
}

/// The fields of a conversation row.
#[derive(Debug, Clone)]
pub(crate) struct ConversationRow {
    pub(crate) id: Uuid,
    pub(crate) created_at: DateTime<Utc>,
    pub(crate) kind: String,
    pub(crate) title: Option<String>,
    pub(crate) description: Option<String>,
    pub(crate) avatar_path: Option<String>,
    pub(crate) created_by: Option<Uuid>,
    pub(crate) last_message_at: Option<DateTime<Utc>>,
}

impl ConversationRow {
    /// Read `model`.
    pub(crate) fn of<E: TempestModel>(model: &E::Model) -> Result<Self, AppError> {
        Ok(Self {
            id: read::<E, Uuid>(model, "id")?,
            created_at: read::<E, DateTime<Utc>>(model, "created_at")?,
            kind: read::<E, String>(model, "kind")?,
            title: read::<E, Option<String>>(model, "title")?,
            description: read::<E, Option<String>>(model, "description")?,
            avatar_path: read::<E, Option<String>>(model, "avatar_path")?,
            created_by: read::<E, Option<Uuid>>(model, "created_by")?,
            last_message_at: read::<E, Option<DateTime<Utc>>>(model, "last_message_at")?,
        })
    }
}

/// The fields of a participant row.
#[derive(Debug, Clone)]
pub(crate) struct ParticipantRow {
    pub(crate) conversation_id: Uuid,
    pub(crate) user_id: Uuid,
    pub(crate) role: String,
    pub(crate) joined_at: Option<DateTime<Utc>>,
    pub(crate) left_at: Option<DateTime<Utc>>,
    pub(crate) history_from: Option<DateTime<Utc>>,
    pub(crate) muted_until: Option<DateTime<Utc>>,
    pub(crate) is_pinned: bool,
    pub(crate) is_archived: bool,
    pub(crate) last_read_at: Option<DateTime<Utc>>,
    pub(crate) last_delivered_at: Option<DateTime<Utc>>,
}

impl ParticipantRow {
    /// Read `model`.
    pub(crate) fn of<E: TempestModel>(model: &E::Model) -> Result<Self, AppError> {
        Ok(Self {
            conversation_id: read::<E, Uuid>(model, "conversation_id")?,
            user_id: read::<E, Uuid>(model, "user_id")?,
            role: read::<E, String>(model, "role")?,
            joined_at: read::<E, Option<DateTime<Utc>>>(model, "joined_at")?,
            left_at: read::<E, Option<DateTime<Utc>>>(model, "left_at")?,
            history_from: read::<E, Option<DateTime<Utc>>>(model, "history_from")?,
            muted_until: read::<E, Option<DateTime<Utc>>>(model, "muted_until")?,
            is_pinned: read::<E, bool>(model, "is_pinned")?,
            is_archived: read::<E, bool>(model, "is_archived")?,
            last_read_at: read::<E, Option<DateTime<Utc>>>(model, "last_read_at")?,
            last_delivered_at: read::<E, Option<DateTime<Utc>>>(model, "last_delivered_at")?,
        })
    }
}

/// The fields of a message row.
#[derive(Debug, Clone)]
pub(crate) struct MessageRow {
    pub(crate) id: Uuid,
    pub(crate) created_at: DateTime<Utc>,
    pub(crate) conversation_id: Uuid,
    pub(crate) sender_id: Uuid,
    pub(crate) kind: String,
    pub(crate) body: String,
    pub(crate) client_id: Option<String>,
    pub(crate) reply_to_id: Option<Uuid>,
    pub(crate) forwarded_from_id: Option<Uuid>,
    pub(crate) forward_score: i16,
    pub(crate) edited_at: Option<DateTime<Utc>>,
    pub(crate) revoked_at: Option<DateTime<Utc>>,
    pub(crate) payload: Option<Value>,
}

impl MessageRow {
    /// Read `model`.
    pub(crate) fn of<E: TempestModel>(model: &E::Model) -> Result<Self, AppError> {
        Ok(Self {
            id: read::<E, Uuid>(model, "id")?,
            created_at: read::<E, DateTime<Utc>>(model, "created_at")?,
            conversation_id: read::<E, Uuid>(model, "conversation_id")?,
            sender_id: read::<E, Uuid>(model, "sender_id")?,
            kind: read::<E, String>(model, "kind")?,
            body: read::<E, String>(model, "body")?,
            client_id: read::<E, Option<String>>(model, "client_id")?,
            reply_to_id: read::<E, Option<Uuid>>(model, "reply_to_id")?,
            forwarded_from_id: read::<E, Option<Uuid>>(model, "forwarded_from_id")?,
            forward_score: read::<E, i16>(model, "forward_score")?,
            edited_at: read::<E, Option<DateTime<Utc>>>(model, "edited_at")?,
            revoked_at: read::<E, Option<DateTime<Utc>>>(model, "revoked_at")?,
            payload: read::<E, Option<Value>>(model, "payload")?,
        })
    }
}

/// The fields of an attachment row.
#[derive(Debug, Clone)]
pub(crate) struct AttachmentRow {
    pub(crate) id: Uuid,
    pub(crate) message_id: Option<Uuid>,
    pub(crate) uploader_id: Option<Uuid>,
    pub(crate) position: i16,
    pub(crate) storage_key: String,
    pub(crate) thumbnail_key: Option<String>,
    pub(crate) filename: String,
    pub(crate) mime_type: String,
    pub(crate) size_bytes: i32,
    pub(crate) width: Option<i32>,
    pub(crate) height: Option<i32>,
    pub(crate) duration_ms: Option<i32>,
    pub(crate) waveform: Option<Value>,
}

impl AttachmentRow {
    /// Read `model`.
    pub(crate) fn of<E: TempestModel>(model: &E::Model) -> Result<Self, AppError> {
        Ok(Self {
            id: read::<E, Uuid>(model, "id")?,
            message_id: read::<E, Option<Uuid>>(model, "message_id")?,
            uploader_id: read::<E, Option<Uuid>>(model, "uploader_id")?,
            position: read::<E, i16>(model, "position")?,
            storage_key: read::<E, String>(model, "storage_key")?,
            thumbnail_key: read::<E, Option<String>>(model, "thumbnail_key")?,
            filename: read::<E, String>(model, "filename")?,
            mime_type: read::<E, String>(model, "mime_type")?,
            size_bytes: read::<E, i32>(model, "size_bytes")?,
            width: read::<E, Option<i32>>(model, "width")?,
            height: read::<E, Option<i32>>(model, "height")?,
            duration_ms: read::<E, Option<i32>>(model, "duration_ms")?,
            waveform: read::<E, Option<Value>>(model, "waveform")?,
        })
    }
}

/// The fields of a reaction row.
#[derive(Debug, Clone)]
pub(crate) struct ReactionRow {
    pub(crate) id: Uuid,
    pub(crate) message_id: Uuid,
    pub(crate) user_id: Uuid,
    pub(crate) emoji: String,
}

impl ReactionRow {
    /// Read `model`.
    pub(crate) fn of<E: TempestModel>(model: &E::Model) -> Result<Self, AppError> {
        Ok(Self {
            id: read::<E, Uuid>(model, "id")?,
            message_id: read::<E, Uuid>(model, "message_id")?,
            user_id: read::<E, Uuid>(model, "user_id")?,
            emoji: read::<E, String>(model, "emoji")?,
        })
    }
}
