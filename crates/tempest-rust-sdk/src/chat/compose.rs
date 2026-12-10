//! Building the response bodies: the `_compose_*` and `_message_response*`
//! half of the port of `ChatService`.

use std::collections::HashMap;

use sea_orm::{ConnectionTrait, DatabaseTransaction, TransactionTrait};
use serde_json::Value;
use uuid::Uuid;

use crate::chat::constants::MessageKindEnum;
use crate::chat::messages::ChatMessageLike;
use crate::chat::models::{
    AttachmentRow, BaseConversationModel, BaseConversationParticipantModel,
    BaseMessageAttachmentModel, BaseMessageModel, BaseMessageReactionModel, MessageRow,
    ParticipantRow, ReactionRow,
};
use crate::chat::schemas::{
    AttachmentResponseSchema, MessageResponseSchema, REPLY_EXCERPT_LENGTH, ReactionSummarySchema,
    ReceiptCountsSchema, ReplyPreviewSchema,
};
use crate::chat::service::ChatService;
use crate::chat::support::{id, ids, object, stored};
use crate::db::repository::{GetOptions, ListOptions};
use crate::exceptions::AppError;

/// The rows a message response is built from.
struct Parts<'a> {
    attachments: &'a [AttachmentRow],
    reactions: &'a [ReactionRow],
    parent: Option<&'a MessageRow>,
    members: Option<&'a [ParticipantRow]>,
    reader: Option<&'a ParticipantRow>,
}

/// An attachment as the API returns it; a missing waveform is empty.
pub(crate) fn attachment_response(
    row: &AttachmentRow,
) -> Result<AttachmentResponseSchema, AppError> {
    let waveform: Vec<i64> = match &row.waveform {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(items)) => items
            .iter()
            .map(|item| {
                item.as_i64()
                    .ok_or_else(|| stored("waveform", &item.to_string()))
            })
            .collect::<Result<_, _>>()?,
        Some(other) => return Err(stored("waveform", &other.to_string())),
    };
    Ok(AttachmentResponseSchema {
        id: row.id,
        position: i64::from(row.position),
        storage_key: row.storage_key.clone(),
        thumbnail_key: row.thumbnail_key.clone(),
        filename: row.filename.clone(),
        mime_type: row.mime_type.clone(),
        size_bytes: i64::from(row.size_bytes),
        width: row.width.map(i64::from),
        height: row.height.map(i64::from),
        duration_ms: row.duration_ms.map(i64::from),
        waveform,
    })
}

/// How many of `members` other than the sender passed `message` with
/// their delivery and read watermarks.
pub(crate) fn compose_receipts(
    message: &impl ChatMessageLike,
    members: &[ParticipantRow],
) -> ReceiptCountsSchema {
    let sent = message.created_at();
    let others: Vec<&ParticipantRow> = members
        .iter()
        .filter(|row| row.user_id != message.sender_id())
        .collect();
    let count = |watermark: fn(&ParticipantRow) -> Option<chrono::DateTime<chrono::Utc>>| {
        others
            .iter()
            .filter(|row| watermark(row).is_some_and(|at| at >= sent))
            .count()
    };
    let as_i64 = |value: usize| i64::try_from(value).unwrap_or(i64::MAX);
    ReceiptCountsSchema {
        delivered: as_i64(count(|row| row.last_delivered_at)),
        read: as_i64(count(|row| row.last_read_at)),
        total: as_i64(others.len()),
    }
}

/// The emojis of `rows`, most used first, ties by emoji.
fn compose_reactions(rows: &[ReactionRow]) -> Vec<ReactionSummarySchema> {
    let mut summaries: Vec<ReactionSummarySchema> = Vec::new();
    for row in rows {
        match summaries
            .iter_mut()
            .find(|summary| summary.emoji == row.emoji)
        {
            Some(summary) => {
                summary.count += 1;
                summary.user_ids.push(row.user_id);
            }
            None => summaries.push(ReactionSummarySchema {
                emoji: row.emoji.clone(),
                count: 1,
                user_ids: vec![row.user_id],
            }),
        }
    }
    summaries.sort_by(|left, right| {
        right
            .count
            .cmp(&left.count)
            .then_with(|| left.emoji.cmp(&right.emoji))
    });
    summaries
}

/// The quoted parent of a reply; the excerpt is empty when the parent was
/// revoked or predates the reader's history.
fn compose_reply_preview(
    reply_to_id: Option<Uuid>,
    parent: Option<&MessageRow>,
    reader: Option<&ParticipantRow>,
) -> Result<Option<ReplyPreviewSchema>, AppError> {
    let (Some(_), Some(parent)) = (reply_to_id, parent) else {
        return Ok(None);
    };
    let revoked: bool = parent.revoked_at.is_some();
    let hidden: bool = reader
        .and_then(|row| row.history_from)
        .is_some_and(|history_from| parent.created_at < history_from);
    let excerpt: String = if revoked || hidden {
        String::new()
    } else {
        parent.body.chars().take(REPLY_EXCERPT_LENGTH).collect()
    };
    Ok(Some(ReplyPreviewSchema {
        id: parent.id,
        sender_id: parent.sender_id,
        kind: message_kind(parent)?,
        excerpt,
        revoked,
        created_at: Some(parent.created_at),
    }))
}

/// The kind stored on `row`.
fn message_kind(row: &MessageRow) -> Result<MessageKindEnum, AppError> {
    MessageKindEnum::from_value(&row.kind).ok_or_else(|| stored("kind", &row.kind))
}

impl<Cv, Pt, Ms, At, Rc, C> ChatService<'_, Cv, Pt, Ms, At, Rc, C>
where
    Cv: BaseConversationModel,
    Pt: BaseConversationParticipantModel,
    Ms: BaseMessageModel,
    At: BaseMessageAttachmentModel,
    Rc: BaseMessageReactionModel,
    C: ConnectionTrait + TransactionTrait<Transaction = DatabaseTransaction>,
{
    /// `row` with its attachments, reactions, quoted parent and, when
    /// asked, receipts.
    fn compose_message(
        &self,
        row: &MessageRow,
        parts: &Parts<'_>,
    ) -> Result<MessageResponseSchema, AppError> {
        let mut attachments: Vec<AttachmentResponseSchema> = Vec::new();
        if self.attachments.is_some() {
            let mut sorted: Vec<&AttachmentRow> = parts.attachments.iter().collect();
            sorted.sort_by_key(|item| item.position);
            for item in sorted {
                attachments.push(attachment_response(item)?);
            }
        }
        let reactions: Vec<ReactionSummarySchema> = if self.reactions.is_some() {
            compose_reactions(parts.reactions)
        } else {
            Vec::new()
        };
        Ok(MessageResponseSchema {
            id: row.id,
            conversation_id: row.conversation_id,
            sender_id: row.sender_id,
            kind: message_kind(row)?,
            body: row.body.clone(),
            client_id: row.client_id.clone(),
            reply_to: compose_reply_preview(row.reply_to_id, parts.parent, parts.reader)?,
            forwarded_from_id: row.forwarded_from_id,
            forward_score: i64::from(row.forward_score),
            edited_at: row.edited_at,
            revoked_at: row.revoked_at,
            payload: row.payload.clone().filter(|value| !value.is_null()),
            attachments,
            reactions,
            receipts: parts.members.map(|members| compose_receipts(row, members)),
            created_at: row.created_at,
        })
    }

    /// The attachment rows of the messages `message_ids`.
    async fn attachments_of(&self, message_ids: &[Uuid]) -> Result<Vec<AttachmentRow>, AppError> {
        let Some(attachments) = &self.attachments else {
            return Ok(Vec::new());
        };
        attachments
            .list(
                &object([("message_id", ids(message_ids))]),
                ListOptions::default(),
            )
            .await?
            .iter()
            .map(AttachmentRow::of::<At>)
            .collect()
    }

    /// The reaction rows of the messages `message_ids`.
    async fn reactions_of(&self, message_ids: &[Uuid]) -> Result<Vec<ReactionRow>, AppError> {
        let Some(reactions) = &self.reactions else {
            return Ok(Vec::new());
        };
        reactions
            .list(
                &object([("message_id", ids(message_ids))]),
                ListOptions::default(),
            )
            .await?
            .iter()
            .map(ReactionRow::of::<Rc>)
            .collect()
    }

    /// One message as the API returns it, read fresh.
    pub(crate) async fn message_response(
        &self,
        row: &MessageRow,
        with_receipts: bool,
    ) -> Result<MessageResponseSchema, AppError> {
        let attachments: Vec<AttachmentRow> = self.attachments_of(&[row.id]).await?;
        let reactions: Vec<ReactionRow> = self.reactions_of(&[row.id]).await?;
        let parent: Option<MessageRow> = match row.reply_to_id {
            None => None,
            Some(parent_id) => match self
                .messages
                .get_or_none(&object([("id", id(parent_id))]), GetOptions::default())
                .await?
            {
                Some(model) => Some(MessageRow::of::<Ms>(&model)?),
                None => None,
            },
        };
        let members: Option<Vec<ParticipantRow>> = if with_receipts {
            Some(self.members_of(row.conversation_id).await?)
        } else {
            None
        };
        self.compose_message(
            row,
            &Parts {
                attachments: &attachments,
                reactions: &reactions,
                parent: parent.as_ref(),
                members: members.as_deref(),
                reader: None,
            },
        )
    }

    /// A page of messages, with one query per related table rather than
    /// one per message.
    pub(crate) async fn message_responses(
        &self,
        rows: &[MessageRow],
        with_receipts: bool,
        reader: Option<&ParticipantRow>,
    ) -> Result<Vec<MessageResponseSchema>, AppError> {
        let Some(first) = rows.first() else {
            return Ok(Vec::new());
        };
        let message_ids: Vec<Uuid> = rows.iter().map(|row| row.id).collect();
        let mut attachments: HashMap<Uuid, Vec<AttachmentRow>> = HashMap::new();
        for item in self.attachments_of(&message_ids).await? {
            if let Some(message_id) = item.message_id {
                attachments.entry(message_id).or_default().push(item);
            }
        }
        let mut reactions: HashMap<Uuid, Vec<ReactionRow>> = HashMap::new();
        for item in self.reactions_of(&message_ids).await? {
            reactions.entry(item.message_id).or_default().push(item);
        }
        let parent_ids: Vec<Uuid> = rows.iter().filter_map(|row| row.reply_to_id).collect();
        let mut parents: HashMap<Uuid, MessageRow> = HashMap::new();
        if !parent_ids.is_empty() {
            for model in self
                .messages
                .list(&object([("id", ids(&parent_ids))]), ListOptions::default())
                .await?
            {
                let parent: MessageRow = MessageRow::of::<Ms>(&model)?;
                parents.insert(parent.id, parent);
            }
        }
        let members: Option<Vec<ParticipantRow>> = if with_receipts {
            Some(self.members_of(first.conversation_id).await?)
        } else {
            None
        };
        rows.iter()
            .map(|row| {
                self.compose_message(
                    row,
                    &Parts {
                        attachments: attachments.get(&row.id).map_or(&[], Vec::as_slice),
                        reactions: reactions.get(&row.id).map_or(&[], Vec::as_slice),
                        parent: row
                            .reply_to_id
                            .and_then(|parent_id| parents.get(&parent_id)),
                        members: members.as_deref(),
                        reader,
                    },
                )
            })
            .collect()
    }
}
