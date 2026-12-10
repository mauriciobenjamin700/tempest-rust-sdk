//! Messages, attachments, reactions, forwards and receipts: the message
//! half of the port of `ChatService`.

use chrono::{DateTime, Utc};
use sea_orm::{ConnectionTrait, DatabaseTransaction, TransactionTrait};
use serde_json::{Map, Value, json};
use uuid::Uuid;

use crate::chat::compose::{attachment_response, compose_receipts};
use crate::chat::constants::MessageKindEnum;
use crate::chat::models::{
    AttachmentRow, BaseConversationModel, BaseConversationParticipantModel,
    BaseMessageAttachmentModel, BaseMessageModel, BaseMessageReactionModel, Loaded, MessageRow,
    ParticipantRow, ReactionRow,
};
use crate::chat::schemas::{
    AttachmentResponseSchema, MessageCreateSchema, MessageResponseSchema,
    ParticipantResponseSchema, ReceiptCountsSchema,
};
use crate::chat::service::ChatService;
use crate::chat::support::{
    can_see, changed, forbidden, fresh, id, invalid, missing, object, participant_response, save,
};
use crate::db::filters::Filters;
use crate::db::repository::{GetOptions, ListOptions, PaginateOptions, WhereOptions};
use crate::db::utc_now;
use crate::exceptions::AppError;
use crate::schemas::BasePaginationSchema;

/// The `conversation_id`, `sender_id` and `created_at` of a message:
/// `ChatMessageLike`, what [`ChatService::receipt_counts`] reads.
pub trait ChatMessageLike {
    /// The owning conversation.
    fn conversation_id(&self) -> Uuid;
    /// The sender.
    fn sender_id(&self) -> Uuid;
    /// When the message was sent.
    fn created_at(&self) -> DateTime<Utc>;
}

impl ChatMessageLike for MessageResponseSchema {
    fn conversation_id(&self) -> Uuid {
        self.conversation_id
    }

    fn sender_id(&self) -> Uuid {
        self.sender_id
    }

    fn created_at(&self) -> DateTime<Utc> {
        self.created_at
    }
}

impl ChatMessageLike for MessageRow {
    fn conversation_id(&self) -> Uuid {
        self.conversation_id
    }

    fn sender_id(&self) -> Uuid {
        self.sender_id
    }

    fn created_at(&self) -> DateTime<Utc> {
        self.created_at
    }
}

/// A file already in storage, for [`ChatService::add_attachment`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewAttachment {
    /// Storage key of the stored file.
    pub storage_key: String,
    /// Original filename; Python's default is empty.
    pub filename: String,
    /// Content type sniffed from the bytes.
    pub mime_type: String,
    /// Size of the stored object, in bytes.
    pub size_bytes: i32,
    /// Storage key of the generated preview.
    pub thumbnail_key: Option<String>,
    /// Pixel width.
    pub width: Option<i32>,
    /// Pixel height.
    pub height: Option<i32>,
    /// Duration in milliseconds.
    pub duration_ms: Option<i32>,
    /// Amplitude buckets of a voice note.
    pub waveform: Option<Vec<i64>>,
}

impl NewAttachment {
    /// The file at `storage_key`, with Python's defaults:
    /// `application/octet-stream`, size `0`, no media metadata.
    #[must_use]
    pub fn new(storage_key: impl Into<String>) -> Self {
        Self {
            storage_key: storage_key.into(),
            filename: String::new(),
            mime_type: "application/octet-stream".to_owned(),
            size_bytes: 0,
            thumbnail_key: None,
            width: None,
            height: None,
            duration_ms: None,
            waveform: None,
        }
    }
}

/// What [`ChatService::list_messages`] takes besides the conversation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ListMessagesOptions {
    /// The reader: their history window bounds the page and hides reply
    /// excerpts from before it. `None` reads everything.
    pub user_id: Option<Uuid>,
    /// Page number, from 1.
    pub page: i64,
    /// Messages per page, from 1.
    pub page_size: i64,
    /// Oldest first.
    pub ascending: bool,
    /// Add each message's delivery and read counts.
    pub with_receipts: bool,
}

impl Default for ListMessagesOptions {
    fn default() -> Self {
        Self {
            user_id: None,
            page: 1,
            page_size: 20,
            ascending: true,
            with_receipts: false,
        }
    }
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
    /// The message `message_id`, when `user_id` may read it; otherwise the
    /// repository's `404`, so an outsider cannot tell it exists.
    pub(crate) async fn visible_message(
        &self,
        message_id: Uuid,
        user_id: Uuid,
    ) -> Result<Loaded<Ms, MessageRow>, AppError> {
        let Some(model) = self
            .messages
            .get_or_none(&object([("id", id(message_id))]), GetOptions::default())
            .await?
        else {
            return Err(self.messages.not_found());
        };
        let row: MessageRow = MessageRow::of::<Ms>(&model)?;
        let membership: Option<Loaded<Pt, ParticipantRow>> =
            self.membership(row.conversation_id, user_id).await?;
        if !can_see(membership.as_ref().map(|loaded| &loaded.row), &row) {
            return Err(self.messages.not_found());
        }
        Ok(Loaded { model, row })
    }

    /// Store an uploaded file, unclaimed until a message lists its id.
    ///
    /// # Errors
    ///
    /// A `422` without an attachment repository; the repository's errors.
    pub async fn add_attachment(
        &self,
        uploader_id: Uuid,
        attachment: NewAttachment,
    ) -> Result<AttachmentResponseSchema, AppError> {
        let Some(attachments) = &self.attachments else {
            return Err(invalid(
                "this chat service was built without an attachment repository, so it cannot store attachments",
                Some("attachments"),
                Map::new(),
            ));
        };
        let waveform: Option<Value> = attachment.waveform.map(|buckets| json!(buckets));
        let row: At::Model = attachments
            .add(fresh::<At>(vec![
                ("uploader_id", Some(uploader_id).into()),
                ("position", 0_i16.into()),
                ("storage_key", attachment.storage_key.into()),
                ("thumbnail_key", attachment.thumbnail_key.into()),
                ("filename", attachment.filename.into()),
                ("mime_type", attachment.mime_type.into()),
                ("size_bytes", attachment.size_bytes.into()),
                ("width", attachment.width.into()),
                ("height", attachment.height.into()),
                ("duration_ms", attachment.duration_ms.into()),
                ("waveform", waveform.into()),
            ]))
            .await?;
        attachment_response(&AttachmentRow::of::<At>(&row)?)
    }

    /// Post a message as `sender_id`.
    ///
    /// A `client_id` the sender already used returns that message instead
    /// of writing a second one. The attachments listed are claimed in
    /// order; the conversation's `last_message_*` move to the new message.
    ///
    /// # Errors
    ///
    /// A `422` for a `client_id` used in another conversation, a text
    /// message without a body, or attachment ids without an attachment
    /// repository; a `404` for a reply to a message the sender cannot see
    /// in this conversation, or an attachment that is unknown, claimed or
    /// someone else's.
    pub async fn post_message(
        &self,
        conversation_id: Uuid,
        sender_id: Uuid,
        data: MessageCreateSchema,
    ) -> Result<MessageResponseSchema, AppError> {
        if let Some(client_id) = data.client_id.as_deref().filter(|value| !value.is_empty()) {
            let filters: Filters = object([
                ("sender_id", id(sender_id)),
                ("client_id", json!(client_id)),
            ]);
            if let Some(existing) = self
                .messages
                .get_or_none(&filters, GetOptions::default())
                .await?
            {
                let existing: MessageRow = MessageRow::of::<Ms>(&existing)?;
                if existing.conversation_id != conversation_id {
                    return Err(invalid(
                        "this client_id was already used for a message in another conversation",
                        Some("client_id"),
                        object([
                            ("client_id", json!(client_id)),
                            ("conversation_id", id(existing.conversation_id)),
                        ]),
                    ));
                }
                return self.message_response(&existing, false).await;
            }
        }
        if data.body.is_empty()
            && data.attachment_ids.is_empty()
            && data.kind == MessageKindEnum::Text
        {
            return Err(invalid(
                "a text message needs a body",
                Some("body"),
                Map::new(),
            ));
        }
        if !data.attachment_ids.is_empty() && self.attachments.is_none() {
            return Err(invalid(
                "this chat service was built without an attachment repository, so it cannot accept attachment_ids",
                Some("attachment_ids"),
                Map::new(),
            ));
        }
        if let Some(reply_to_id) = data.reply_to_id {
            self.check_reply(conversation_id, sender_id, reply_to_id)
                .await?;
        }
        let row: Ms::Model = self
            .messages
            .add(fresh::<Ms>(vec![
                ("conversation_id", conversation_id.into()),
                ("sender_id", sender_id.into()),
                ("kind", data.kind.value().into()),
                ("body", data.body.into()),
                ("client_id", data.client_id.into()),
                ("reply_to_id", data.reply_to_id.into()),
                ("forward_score", 0_i16.into()),
                ("payload", data.payload.map(Value::Object).into()),
            ]))
            .await?;
        let row: MessageRow = MessageRow::of::<Ms>(&row)?;
        self.claim_attachments(&row, &data.attachment_ids).await?;
        self.touch_conversation(conversation_id, &row).await?;
        let message: MessageResponseSchema = self.message_response(&row, false).await?;
        self.publish(conversation_id, "message", &message).await?;
        Ok(message)
    }

    /// The `404` of a reply whose parent is missing, in another
    /// conversation, or before the sender's history.
    async fn check_reply(
        &self,
        conversation_id: Uuid,
        sender_id: Uuid,
        reply_to_id: Uuid,
    ) -> Result<(), AppError> {
        let parent: Option<MessageRow> = match self
            .messages
            .get_or_none(&object([("id", id(reply_to_id))]), GetOptions::default())
            .await?
        {
            Some(model) => Some(MessageRow::of::<Ms>(&model)?),
            None => None,
        };
        let membership: Option<Loaded<Pt, ParticipantRow>> =
            self.membership(conversation_id, sender_id).await?;
        let refused: bool = match (&parent, &membership) {
            (None, _) => true,
            (Some(parent), _) if parent.conversation_id != conversation_id => true,
            (Some(parent), Some(membership)) => !can_see(Some(&membership.row), parent),
            (Some(_), None) => false,
        };
        if refused {
            return Err(missing(
                "the message being replied to is not in this conversation",
                Some("reply_to_id"),
                object([("reply_to_id", id(reply_to_id))]),
            ));
        }
        Ok(())
    }

    /// Point each attachment in `ids` at `message`, at its position.
    async fn claim_attachments(&self, message: &MessageRow, ids: &[Uuid]) -> Result<(), AppError> {
        let Some(attachments) = &self.attachments else {
            return Ok(());
        };
        for (position, attachment_id) in ids.iter().enumerate() {
            let found: Option<At::Model> = attachments
                .get_or_none(&object([("id", id(*attachment_id))]), GetOptions::default())
                .await?;
            let claimable: Option<At::Model> = match found {
                Some(model) => {
                    let row: AttachmentRow = AttachmentRow::of::<At>(&model)?;
                    let foreign: bool = row
                        .uploader_id
                        .is_some_and(|uploader| uploader != message.sender_id);
                    (row.message_id.is_none() && !foreign).then_some(model)
                }
                None => None,
            };
            let Some(model) = claimable else {
                return Err(missing(
                    "unknown or already claimed attachment",
                    Some("attachment_ids"),
                    object([("attachment_id", id(*attachment_id))]),
                ));
            };
            let position: i16 = i16::try_from(position).unwrap_or(i16::MAX);
            attachments
                .update(changed::<At>(
                    &model,
                    vec![
                        ("message_id", Some(message.id).into()),
                        ("position", position.into()),
                    ],
                ))
                .await?;
        }
        Ok(())
    }

    /// Replace the body of the editor's own message and stamp `edited_at`.
    ///
    /// # Errors
    ///
    /// A `404` for a message the editor cannot see; a `403` for someone
    /// else's message; a `422` for a revoked one.
    pub async fn edit_message(
        &self,
        message_id: Uuid,
        editor_id: Uuid,
        body: &str,
    ) -> Result<MessageResponseSchema, AppError> {
        let loaded: Loaded<Ms, MessageRow> = self.visible_message(message_id, editor_id).await?;
        if loaded.row.sender_id != editor_id {
            return Err(forbidden("only the sender can edit a message", Map::new()));
        }
        if loaded.row.revoked_at.is_some() {
            return Err(invalid(
                "a revoked message cannot be edited",
                Some("body"),
                Map::new(),
            ));
        }
        let updated: Ms::Model = self
            .messages
            .update(changed::<Ms>(
                &loaded.model,
                vec![("body", body.into()), ("edited_at", Some(utc_now()).into())],
            ))
            .await?;
        let row: MessageRow = MessageRow::of::<Ms>(&updated)?;
        let message: MessageResponseSchema = self.message_response(&row, false).await?;
        self.publish(row.conversation_id, "message.edited", &message)
            .await?;
        Ok(message)
    }

    /// Delete the actor's own message for everyone.
    ///
    /// The body and payload are cleared, the attachment and reaction rows
    /// deleted. Returns the message and the storage keys no other row
    /// points at any more, for the caller to delete from storage.
    ///
    /// # Errors
    ///
    /// A `404` for a message the actor cannot see; a `403` for someone
    /// else's message.
    pub async fn revoke_message(
        &self,
        message_id: Uuid,
        actor_id: Uuid,
    ) -> Result<(MessageResponseSchema, Vec<String>), AppError> {
        let loaded: Loaded<Ms, MessageRow> = self.visible_message(message_id, actor_id).await?;
        if loaded.row.sender_id != actor_id {
            return Err(forbidden(
                "only the sender can revoke a message",
                Map::new(),
            ));
        }
        let updated: Ms::Model = self
            .messages
            .update(changed::<Ms>(
                &loaded.model,
                vec![
                    ("body", "".into()),
                    ("payload", Option::<Value>::None.into()),
                    ("revoked_at", Some(utc_now()).into()),
                ],
            ))
            .await?;
        let mut orphaned: Vec<String> = Vec::new();
        if let Some(attachments) = &self.attachments {
            let mut released: Vec<String> = Vec::new();
            let filters: Filters = object([("message_id", id(message_id))]);
            for model in attachments.list(&filters, ListOptions::default()).await? {
                let row: AttachmentRow = AttachmentRow::of::<At>(&model)?;
                released.push(row.storage_key);
                if let Some(thumbnail) = row.thumbnail_key.filter(|key| !key.is_empty()) {
                    released.push(thumbnail);
                }
                attachments.delete(row.id).await?;
            }
            let mut seen: Vec<String> = Vec::new();
            for key in released {
                if seen.contains(&key) {
                    continue;
                }
                if !self.key_in_use(&key).await? {
                    orphaned.push(key.clone());
                }
                seen.push(key);
            }
        }
        if let Some(reactions) = &self.reactions {
            let filters: Filters = object([("message_id", id(message_id))]);
            for model in reactions.list(&filters, ListOptions::default()).await? {
                reactions.delete(ReactionRow::of::<Rc>(&model)?.id).await?;
            }
        }
        let row: MessageRow = MessageRow::of::<Ms>(&updated)?;
        let message: MessageResponseSchema = self.message_response(&row, false).await?;
        self.publish(row.conversation_id, "message.revoked", &message)
            .await?;
        Ok((message, orphaned))
    }

    /// Whether any attachment row still stores `key`, as file or preview.
    async fn key_in_use(&self, key: &str) -> Result<bool, AppError> {
        let Some(attachments) = &self.attachments else {
            return Ok(false);
        };
        for column in ["storage_key", "thumbnail_key"] {
            let filters: Filters = object([(column, json!(key))]);
            if attachments.count(&filters, WhereOptions::default()).await? > 0 {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Set the user's one reaction on a message; a second one replaces the
    /// emoji.
    ///
    /// # Errors
    ///
    /// A `422` without a reaction repository; a `404` for a message the
    /// user cannot see.
    pub async fn react(
        &self,
        message_id: Uuid,
        user_id: Uuid,
        emoji: &str,
    ) -> Result<MessageResponseSchema, AppError> {
        let Some(reactions) = &self.reactions else {
            return Err(invalid(
                "this chat service was built without a reaction repository",
                Some("emoji"),
                Map::new(),
            ));
        };
        let loaded: Loaded<Ms, MessageRow> = self.visible_message(message_id, user_id).await?;
        let filters: Filters = object([("message_id", id(message_id)), ("user_id", id(user_id))]);
        match reactions
            .get_or_none(&filters, GetOptions::default())
            .await?
        {
            Some(existing) => {
                reactions
                    .update(changed::<Rc>(&existing, vec![("emoji", emoji.into())]))
                    .await?;
            }
            None => {
                reactions
                    .add(fresh::<Rc>(vec![
                        ("message_id", message_id.into()),
                        ("user_id", user_id.into()),
                        ("emoji", emoji.into()),
                    ]))
                    .await?;
            }
        }
        let message: MessageResponseSchema = self.message_response(&loaded.row, false).await?;
        self.publish(loaded.row.conversation_id, "message.reaction", &message)
            .await?;
        Ok(message)
    }

    /// Remove the user's reaction, if any.
    ///
    /// # Errors
    ///
    /// A `422` without a reaction repository; a `404` for a message the
    /// user cannot see.
    pub async fn unreact(
        &self,
        message_id: Uuid,
        user_id: Uuid,
    ) -> Result<MessageResponseSchema, AppError> {
        let Some(reactions) = &self.reactions else {
            return Err(invalid(
                "this chat service was built without a reaction repository",
                None,
                Map::new(),
            ));
        };
        let loaded: Loaded<Ms, MessageRow> = self.visible_message(message_id, user_id).await?;
        let filters: Filters = object([("message_id", id(message_id)), ("user_id", id(user_id))]);
        if let Some(existing) = reactions
            .get_or_none(&filters, GetOptions::default())
            .await?
        {
            reactions
                .delete(ReactionRow::of::<Rc>(&existing)?.id)
                .await?;
        }
        let message: MessageResponseSchema = self.message_response(&loaded.row, false).await?;
        self.publish(loaded.row.conversation_id, "message.reaction", &message)
            .await?;
        Ok(message)
    }

    /// Copy a message the sender can see into each conversation, one hop
    /// further: same kind, body, payload and attachments.
    ///
    /// # Errors
    ///
    /// A `404` for a message the sender cannot see; a `403` for a target
    /// the sender is not an active participant of. Targets before the
    /// failing one stay forwarded.
    pub async fn forward(
        &self,
        message_id: Uuid,
        sender_id: Uuid,
        conversation_ids: &[Uuid],
    ) -> Result<Vec<MessageResponseSchema>, AppError> {
        let original: Loaded<Ms, MessageRow> = self.visible_message(message_id, sender_id).await?;
        let mut forwarded: Vec<MessageResponseSchema> = Vec::new();
        for conversation_id in conversation_ids {
            self.require_membership(*conversation_id, sender_id).await?;
            let row: Ms::Model = self
                .messages
                .add(fresh::<Ms>(vec![
                    ("conversation_id", (*conversation_id).into()),
                    ("sender_id", sender_id.into()),
                    ("kind", original.row.kind.clone().into()),
                    ("body", original.row.body.clone().into()),
                    ("payload", original.row.payload.clone().into()),
                    ("forwarded_from_id", Some(original.row.id).into()),
                    (
                        "forward_score",
                        original.row.forward_score.saturating_add(1).into(),
                    ),
                ]))
                .await?;
            let row: MessageRow = MessageRow::of::<Ms>(&row)?;
            self.copy_attachments(original.row.id, row.id).await?;
            self.touch_conversation(*conversation_id, &row).await?;
            let message: MessageResponseSchema = self.message_response(&row, false).await?;
            self.publish(*conversation_id, "message", &message).await?;
            forwarded.push(message);
        }
        Ok(forwarded)
    }

    /// Copy the attachment rows of `source_id` onto `target_id`; the
    /// stored files are shared.
    async fn copy_attachments(&self, source_id: Uuid, target_id: Uuid) -> Result<(), AppError> {
        let Some(attachments) = &self.attachments else {
            return Ok(());
        };
        let filters: Filters = object([("message_id", id(source_id))]);
        for model in attachments.list(&filters, ListOptions::default()).await? {
            let item: AttachmentRow = AttachmentRow::of::<At>(&model)?;
            attachments
                .add(fresh::<At>(vec![
                    ("message_id", Some(target_id).into()),
                    ("uploader_id", item.uploader_id.into()),
                    ("position", item.position.into()),
                    ("storage_key", item.storage_key.into()),
                    ("thumbnail_key", item.thumbnail_key.into()),
                    ("filename", item.filename.into()),
                    ("mime_type", item.mime_type.into()),
                    ("size_bytes", item.size_bytes.into()),
                    ("width", item.width.into()),
                    ("height", item.height.into()),
                    ("duration_ms", item.duration_ms.into()),
                    ("waveform", item.waveform.into()),
                ]))
                .await?;
        }
        Ok(())
    }

    /// Move the user's read watermark to now, or to `message_id`'s time;
    /// it never moves back. Delivery follows read.
    ///
    /// # Errors
    ///
    /// A `403` when `user_id` is not an active participant; a `404` for a
    /// message outside the conversation.
    pub async fn mark_read(
        &self,
        conversation_id: Uuid,
        user_id: Uuid,
        message_id: Option<Uuid>,
    ) -> Result<ParticipantResponseSchema, AppError> {
        let membership: Loaded<Pt, ParticipantRow> =
            self.require_membership(conversation_id, user_id).await?;
        let mut read_at: DateTime<Utc> = utc_now();
        let mut columns: Vec<(&str, sea_orm::Value)> = Vec::new();
        if let Some(message_id) = message_id {
            let message: Option<MessageRow> = match self
                .messages
                .get_or_none(&object([("id", id(message_id))]), GetOptions::default())
                .await?
            {
                Some(model) => Some(MessageRow::of::<Ms>(&model)?),
                None => None,
            };
            let Some(message) = message.filter(|row| row.conversation_id == conversation_id) else {
                return Err(missing(
                    "that message is not in this conversation",
                    Some("message_id"),
                    object([("message_id", id(message_id))]),
                ));
            };
            read_at = message.created_at;
            columns.push(("last_read_message_id", Some(message.id).into()));
        }
        if membership
            .row
            .last_read_at
            .is_none_or(|last| last < read_at)
        {
            columns.push(("last_read_at", Some(read_at).into()));
        }
        if membership
            .row
            .last_delivered_at
            .is_none_or(|delivered| delivered < read_at)
        {
            columns.push(("last_delivered_at", Some(read_at).into()));
        }
        let updated: Pt::Model = save(&self.participants, &membership.model, columns).await?;
        let response: ParticipantResponseSchema =
            participant_response(&ParticipantRow::of::<Pt>(&updated)?)?;
        self.publish(conversation_id, "conversation.read", &response)
            .await?;
        Ok(response)
    }

    /// Move the user's delivery watermark to now.
    ///
    /// # Errors
    ///
    /// A `403` when `user_id` is not an active participant.
    pub async fn mark_delivered(
        &self,
        conversation_id: Uuid,
        user_id: Uuid,
    ) -> Result<ParticipantResponseSchema, AppError> {
        let membership: Loaded<Pt, ParticipantRow> =
            self.require_membership(conversation_id, user_id).await?;
        let updated: Pt::Model = self
            .participants
            .update(changed::<Pt>(
                &membership.model,
                vec![("last_delivered_at", Some(utc_now()).into())],
            ))
            .await?;
        participant_response(&ParticipantRow::of::<Pt>(&updated)?)
    }

    /// How many of the other participants `message` reached.
    ///
    /// # Errors
    ///
    /// The repository's errors.
    pub async fn receipt_counts(
        &self,
        message: &impl ChatMessageLike,
    ) -> Result<ReceiptCountsSchema, AppError> {
        let members: Vec<ParticipantRow> = self.members_of(message.conversation_id()).await?;
        Ok(compose_receipts(message, &members))
    }

    /// Every participant row of a conversation, past ones included.
    pub(crate) async fn members_of(
        &self,
        conversation_id: Uuid,
    ) -> Result<Vec<ParticipantRow>, AppError> {
        self.participants
            .list(
                &object([("conversation_id", id(conversation_id))]),
                ListOptions::default(),
            )
            .await?
            .iter()
            .map(ParticipantRow::of::<Pt>)
            .collect()
    }

    /// One page of a conversation's messages, by `created_at`, within the
    /// reader's history window.
    ///
    /// # Errors
    ///
    /// A `422` for a page or page size below 1; the repository's errors.
    pub async fn list_messages(
        &self,
        conversation_id: Uuid,
        options: ListMessagesOptions,
    ) -> Result<BasePaginationSchema<MessageResponseSchema>, AppError> {
        if options.page < 1 {
            return Err(invalid("page must be at least 1", Some("page"), Map::new()));
        }
        if options.page_size < 1 {
            return Err(invalid(
                "page_size must be at least 1",
                Some("page_size"),
                Map::new(),
            ));
        }
        let mut filters: Filters = object([("conversation_id", id(conversation_id))]);
        let mut reader: Option<ParticipantRow> = None;
        if let Some(user_id) = options.user_id {
            reader = self
                .membership(conversation_id, user_id)
                .await?
                .map(|loaded| loaded.row);
            if let Some(history_from) = reader.as_ref().and_then(|row| row.history_from) {
                filters.insert(
                    "created_at__gte".to_owned(),
                    crate::chat::support::time(history_from),
                );
            }
        }
        let page: BasePaginationSchema<Ms::Model> = self
            .messages
            .paginate(
                &filters,
                PaginateOptions {
                    order_by: Some("created_at".to_owned()),
                    page: options.page,
                    page_size: options.page_size,
                    ascending: options.ascending,
                    ..PaginateOptions::default()
                },
            )
            .await?;
        let rows: Vec<MessageRow> = page
            .items
            .iter()
            .map(MessageRow::of::<Ms>)
            .collect::<Result<_, _>>()?;
        let items: Vec<MessageResponseSchema> = self
            .message_responses(&rows, options.with_receipts, reader.as_ref())
            .await?;
        Ok(BasePaginationSchema {
            items,
            total: page.total,
            page: page.page,
            page_size: page.page_size,
            pages: page.pages,
        })
    }
}
