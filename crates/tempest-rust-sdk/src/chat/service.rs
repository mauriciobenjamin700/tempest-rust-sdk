//! Conversations, memberships and roles: the first half of the port of
//! `tempest_fastapi_sdk.chat.service.ChatService`. Messages are in
//! `messages.rs`, the response composition in `compose.rs`.

use chrono::{DateTime, Utc};
use sea_orm::{ConnectionTrait, DatabaseConnection, DatabaseTransaction, TransactionTrait};
use serde::Serialize;
use serde_json::{Map, Value, json};
use uuid::Uuid;

use crate::chat::constants::{
    ConversationKindEnum, MessageKindEnum, ParticipantRoleEnum, SystemEventEnum,
};
use crate::chat::models::{
    BaseConversationModel, BaseConversationParticipantModel, BaseMessageAttachmentModel,
    BaseMessageModel, BaseMessageReactionModel, ConversationRow, Loaded, MessageRow,
    ParticipantRow,
};
use crate::chat::schemas::{
    ConversationResponseSchema, MessageResponseSchema, ParticipantResponseSchema,
};
use crate::chat::support::{
    changed, forbidden, fresh, id, ids, invalid, object, participant_response, sorted_by_text,
    stored, time,
};
use crate::db::filters::Filters;
use crate::db::repository::{BaseRepository, GetOptions, ListOptions, WhereOptions};
use crate::db::{TempestModel, utc_now};
use crate::exceptions::AppError;
#[cfg(feature = "sse")]
use crate::sse::{PublishOptions, SseBroker, SseData};

/// SSE event published when a member leaves or is removed.
///
/// Its `data` is the [`ParticipantResponseSchema`] of the row that just
/// got its `left_at`. The chat router's stream reads it to close the
/// connections of the user it names: their membership ended, so the
/// conversation's channel must stop reaching them.
pub const PARTICIPANT_REMOVED_EVENT: &str = "participant.removed";

/// What [`ChatService::start_conversation`] takes besides the people.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StartConversationOptions {
    /// `direct` or `group`; `None` infers it: two people or fewer is a
    /// direct thread, more is a group.
    pub kind: Option<ConversationKindEnum>,
    /// The group name.
    pub title: Option<String>,
    /// The group's subject.
    pub description: Option<String>,
}

/// One-to-one and group messaging over five repositories, the port of
/// `ChatService`.
///
/// Every method takes the acting user and checks what Python checks; the
/// router adds the caller's membership check on top. Attachments and
/// reactions are optional, as in Python: without their repository the
/// methods that need one refuse with a `422`, and messages carry no
/// attachments or reactions. With a [`SseBroker`] (feature `sse`), each
/// change is published on the conversation's channel.
pub struct ChatService<'c, Cv, Pt, Ms, At, Rc, C = DatabaseConnection>
where
    Cv: TempestModel,
    Pt: TempestModel,
    Ms: TempestModel,
    At: TempestModel,
    Rc: TempestModel,
{
    pub(crate) conversations: BaseRepository<'c, Cv, C>,
    pub(crate) participants: BaseRepository<'c, Pt, C>,
    pub(crate) messages: BaseRepository<'c, Ms, C>,
    pub(crate) attachments: Option<BaseRepository<'c, At, C>>,
    pub(crate) reactions: Option<BaseRepository<'c, Rc, C>>,
    #[cfg(feature = "sse")]
    pub(crate) broker: Option<SseBroker>,
}

impl<'c, Cv, Pt, Ms, At, Rc, C> ChatService<'c, Cv, Pt, Ms, At, Rc, C>
where
    Cv: BaseConversationModel,
    Pt: BaseConversationParticipantModel,
    Ms: BaseMessageModel,
    At: BaseMessageAttachmentModel,
    Rc: BaseMessageReactionModel,
    C: ConnectionTrait + TransactionTrait<Transaction = DatabaseTransaction>,
{
    /// A service over the three required repositories, without attachments,
    /// reactions or a broker.
    #[must_use]
    pub const fn new(
        conversations: BaseRepository<'c, Cv, C>,
        participants: BaseRepository<'c, Pt, C>,
        messages: BaseRepository<'c, Ms, C>,
    ) -> Self {
        Self {
            conversations,
            participants,
            messages,
            attachments: None,
            reactions: None,
            #[cfg(feature = "sse")]
            broker: None,
        }
    }

    /// Store attachments in `attachments`.
    #[must_use]
    pub fn with_attachments(mut self, attachments: BaseRepository<'c, At, C>) -> Self {
        self.attachments = Some(attachments);
        self
    }

    /// Store reactions in `reactions`.
    #[must_use]
    pub fn with_reactions(mut self, reactions: BaseRepository<'c, Rc, C>) -> Self {
        self.reactions = Some(reactions);
        self
    }

    /// Publish every change on `broker`, on the conversation id's channel.
    #[cfg(feature = "sse")]
    #[must_use]
    pub fn with_broker(mut self, broker: SseBroker) -> Self {
        self.broker = Some(broker);
        self
    }

    /// Open a conversation between `creator_id` and `participant_ids`.
    ///
    /// A direct thread between the same two people is opened once: asking
    /// again returns the existing one. A group makes the creator its owner
    /// and writes a `conversation_created` system message.
    ///
    /// # Errors
    ///
    /// A `422` when `kind` is `direct` and the people are not exactly two;
    /// the repositories' errors.
    pub async fn start_conversation(
        &self,
        creator_id: Uuid,
        participant_ids: &[Uuid],
        options: StartConversationOptions,
    ) -> Result<ConversationResponseSchema, AppError> {
        let members: Vec<Uuid> =
            sorted_by_text(std::iter::once(creator_id).chain(participant_ids.iter().copied()));
        let resolved: ConversationKindEnum = match options.kind {
            None if members.len() <= 2 => ConversationKindEnum::Direct,
            None => ConversationKindEnum::Group,
            Some(kind) => kind,
        };
        if resolved == ConversationKindEnum::Direct {
            if options.kind.is_some() && members.len() != 2 {
                let listed: Vec<Value> = members.iter().map(|member| id(*member)).collect();
                return Err(invalid(
                    "a direct conversation needs exactly two people",
                    Some("participant_ids"),
                    object([("participants", Value::Array(listed))]),
                ));
            }
            if let Some(existing) = self.find_direct(&members).await? {
                return self.conversation_response(&existing).await;
            }
        }
        let conversation: Cv::Model = self
            .conversations
            .add(fresh::<Cv>(vec![
                ("kind", resolved.value().into()),
                ("title", options.title.into()),
                ("description", options.description.into()),
                ("created_by", Some(creator_id).into()),
            ]))
            .await?;
        let conversation_id: Uuid = ConversationRow::of::<Cv>(&conversation)?.id;
        let now: DateTime<Utc> = utc_now();
        for user_id in &members {
            let role: ParticipantRoleEnum =
                if *user_id == creator_id && resolved == ConversationKindEnum::Group {
                    ParticipantRoleEnum::Owner
                } else {
                    ParticipantRoleEnum::Member
                };
            self.participants
                .add(Self::membership_row(
                    conversation_id,
                    *user_id,
                    role,
                    now,
                    None,
                ))
                .await?;
        }
        if resolved == ConversationKindEnum::Group {
            let others: Vec<Uuid> = members
                .iter()
                .copied()
                .filter(|member| *member != creator_id)
                .collect();
            self.system_message(
                conversation_id,
                creator_id,
                SystemEventEnum::ConversationCreated,
                &others,
                Map::new(),
            )
            .await?;
        }
        self.get_conversation(conversation_id).await
    }

    /// A new participant row.
    pub(crate) fn membership_row(
        conversation_id: Uuid,
        user_id: Uuid,
        role: ParticipantRoleEnum,
        joined_at: DateTime<Utc>,
        history_from: Option<DateTime<Utc>>,
    ) -> Pt::ActiveModel {
        fresh::<Pt>(vec![
            ("conversation_id", conversation_id.into()),
            ("user_id", user_id.into()),
            ("role", role.value().into()),
            ("joined_at", Some(joined_at).into()),
            ("history_from", history_from.into()),
            ("is_pinned", false.into()),
            ("is_archived", false.into()),
        ])
    }

    /// The direct conversation whose participants are exactly `members`.
    async fn find_direct(&self, members: &[Uuid]) -> Result<Option<Cv::Model>, AppError> {
        let rows: Vec<Pt::Model> = self
            .participants
            .list(&object([("user_id", ids(members))]), ListOptions::default())
            .await?;
        let mut seen: Vec<(Uuid, Vec<Uuid>)> = Vec::new();
        for row in &rows {
            let row: ParticipantRow = ParticipantRow::of::<Pt>(row)?;
            match seen
                .iter_mut()
                .find(|(conversation, _)| *conversation == row.conversation_id)
            {
                Some((_, users)) => users.push(row.user_id),
                None => seen.push((row.conversation_id, vec![row.user_id])),
            }
        }
        let candidates: Vec<Uuid> = seen
            .into_iter()
            .filter(|(_, users)| sorted_by_text(users.iter().copied()) == members)
            .map(|(conversation, _)| conversation)
            .collect();
        if candidates.is_empty() {
            return Ok(None);
        }
        let filters: Filters = object([
            ("id", ids(&candidates)),
            ("kind", json!(ConversationKindEnum::Direct.value())),
        ]);
        Ok(self
            .conversations
            .list(&filters, ListOptions::default())
            .await?
            .into_iter()
            .next())
    }

    /// One conversation, with its participants.
    ///
    /// # Errors
    ///
    /// The repository's `404` for an unknown id.
    pub async fn get_conversation(
        &self,
        conversation_id: Uuid,
    ) -> Result<ConversationResponseSchema, AppError> {
        let conversation: Cv::Model = self
            .conversations
            .get_by_id(conversation_id, GetOptions::default())
            .await?;
        self.conversation_response(&conversation).await
    }

    /// Whether `user_id` is an active participant of `conversation_id`.
    ///
    /// # Errors
    ///
    /// The repository's errors.
    pub async fn is_participant(
        &self,
        conversation_id: Uuid,
        user_id: Uuid,
    ) -> Result<bool, AppError> {
        Ok(self
            .membership(conversation_id, user_id)
            .await?
            .is_some_and(|loaded| loaded.row.left_at.is_none()))
    }

    /// The membership row of `user_id` in `conversation_id`, past or
    /// active.
    pub(crate) async fn membership(
        &self,
        conversation_id: Uuid,
        user_id: Uuid,
    ) -> Result<Option<Loaded<Pt, ParticipantRow>>, AppError> {
        let filters: Filters = object([
            ("conversation_id", id(conversation_id)),
            ("user_id", id(user_id)),
        ]);
        let Some(model) = self
            .participants
            .get_or_none(&filters, GetOptions::default())
            .await?
        else {
            return Ok(None);
        };
        let row: ParticipantRow = ParticipantRow::of::<Pt>(&model)?;
        Ok(Some(Loaded { model, row }))
    }

    /// The active membership, or the `403` Python raises.
    pub(crate) async fn require_membership(
        &self,
        conversation_id: Uuid,
        user_id: Uuid,
    ) -> Result<Loaded<Pt, ParticipantRow>, AppError> {
        match self.membership(conversation_id, user_id).await? {
            Some(loaded) if loaded.row.left_at.is_none() => Ok(loaded),
            _ => Err(forbidden(
                "not a participant of this conversation",
                object([("conversation_id", id(conversation_id))]),
            )),
        }
    }

    /// The conversations `user_id` is an active member of, pinned first,
    /// then newest activity first, each with its unread count.
    ///
    /// # Errors
    ///
    /// The repositories' errors.
    pub async fn list_conversations(
        &self,
        user_id: Uuid,
        include_archived: bool,
    ) -> Result<Vec<ConversationResponseSchema>, AppError> {
        let mut memberships: Vec<ParticipantRow> = Vec::new();
        for model in self
            .participants
            .list(&object([("user_id", id(user_id))]), ListOptions::default())
            .await?
        {
            let row: ParticipantRow = ParticipantRow::of::<Pt>(&model)?;
            if row.left_at.is_none() && (include_archived || !row.is_archived) {
                memberships.retain(|kept| kept.conversation_id != row.conversation_id);
                memberships.push(row);
            }
        }
        if memberships.is_empty() {
            return Ok(Vec::new());
        }
        let conversation_ids: Vec<Uuid> =
            memberships.iter().map(|row| row.conversation_id).collect();
        let rows: Vec<Cv::Model> = self
            .conversations
            .list(
                &object([("id", ids(&conversation_ids))]),
                ListOptions::default(),
            )
            .await?;
        let mut responses: Vec<(bool, ConversationResponseSchema)> = Vec::new();
        for model in &rows {
            let mut response: ConversationResponseSchema =
                self.conversation_response(model).await?;
            let Some(membership) = memberships
                .iter()
                .find(|row| row.conversation_id == response.id)
            else {
                continue;
            };
            response.unread_count = Some(self.unread_count(response.id, membership).await?);
            responses.push((membership.is_pinned, response));
        }
        responses.sort_by(|(left_pinned, left), (right_pinned, right)| {
            let left_at: DateTime<Utc> = left.last_message_at.unwrap_or(left.created_at);
            let right_at: DateTime<Utc> = right.last_message_at.unwrap_or(right.created_at);
            right_pinned
                .cmp(left_pinned)
                .then_with(|| right_at.cmp(&left_at))
        });
        Ok(responses
            .into_iter()
            .map(|(_, response)| response)
            .collect())
    }

    /// Messages from others after the read watermark, within the history
    /// window.
    async fn unread_count(
        &self,
        conversation_id: Uuid,
        membership: &ParticipantRow,
    ) -> Result<i64, AppError> {
        let mut filters: Filters = object([
            ("conversation_id", id(conversation_id)),
            ("sender_id__ne", id(membership.user_id)),
        ]);
        if let Some(read_at) = membership.last_read_at {
            filters.insert("created_at__gt".to_owned(), time(read_at));
        }
        if let Some(history_from) = membership.history_from {
            filters.insert("created_at__gte".to_owned(), time(history_from));
        }
        let count: u64 = self
            .messages
            .count(&filters, WhereOptions::default())
            .await?;
        Ok(i64::try_from(count).unwrap_or(i64::MAX))
    }

    /// `conversation` with every participant row.
    pub(crate) async fn conversation_response(
        &self,
        conversation: &Cv::Model,
    ) -> Result<ConversationResponseSchema, AppError> {
        let row: ConversationRow = ConversationRow::of::<Cv>(conversation)?;
        let kind: ConversationKindEnum =
            ConversationKindEnum::from_value(&row.kind).ok_or_else(|| stored("kind", &row.kind))?;
        let mut participants: Vec<ParticipantResponseSchema> = Vec::new();
        for model in self
            .participants
            .list(
                &object([("conversation_id", id(row.id))]),
                ListOptions::default(),
            )
            .await?
        {
            participants.push(participant_response(&ParticipantRow::of::<Pt>(&model)?)?);
        }
        Ok(ConversationResponseSchema {
            id: row.id,
            kind,
            title: row.title,
            description: row.description,
            avatar_path: row.avatar_path,
            created_by: row.created_by,
            created_at: row.created_at,
            last_message_at: row.last_message_at,
            participants,
            unread_count: None,
        })
    }

    /// Write a [`MessageKindEnum::System`] message: its body is the event,
    /// its payload the event, the actor, `user_ids` and `extra`.
    pub(crate) async fn system_message(
        &self,
        conversation_id: Uuid,
        actor_id: Uuid,
        event: SystemEventEnum,
        user_ids: &[Uuid],
        extra: Map<String, Value>,
    ) -> Result<MessageResponseSchema, AppError> {
        let mut payload: Map<String, Value> = object([
            ("event", json!(event.value())),
            ("actor_id", id(actor_id)),
            (
                "user_ids",
                Value::Array(user_ids.iter().map(|user| id(*user)).collect()),
            ),
        ]);
        payload.extend(extra);
        let row: Ms::Model = self
            .messages
            .add(fresh::<Ms>(vec![
                ("conversation_id", conversation_id.into()),
                ("sender_id", actor_id.into()),
                ("kind", MessageKindEnum::System.value().into()),
                ("body", event.value().into()),
                ("forward_score", 0_i16.into()),
                ("payload", Some(Value::Object(payload)).into()),
            ]))
            .await?;
        let row: MessageRow = MessageRow::of::<Ms>(&row)?;
        self.touch_conversation(conversation_id, &row).await?;
        let message: MessageResponseSchema = self.message_response(&row, false).await?;
        self.publish(conversation_id, "message", &message).await?;
        Ok(message)
    }

    /// Point the conversation's `last_message_*` at `message`.
    pub(crate) async fn touch_conversation(
        &self,
        conversation_id: Uuid,
        message: &MessageRow,
    ) -> Result<(), AppError> {
        let Some(conversation) = self
            .conversations
            .get_or_none(
                &object([("id", id(conversation_id))]),
                GetOptions::default(),
            )
            .await?
        else {
            return Ok(());
        };
        self.conversations
            .update(changed::<Cv>(
                &conversation,
                vec![
                    ("last_message_at", Some(message.created_at).into()),
                    ("last_message_id", Some(message.id).into()),
                ],
            ))
            .await?;
        Ok(())
    }

    /// Publish `data` as `event` on the conversation's channel, when the
    /// service has a broker.
    #[cfg_attr(not(feature = "sse"), allow(clippy::unused_async))]
    pub(crate) async fn publish(
        &self,
        conversation_id: Uuid,
        event: &str,
        data: &impl Serialize,
    ) -> Result<(), AppError> {
        #[cfg(feature = "sse")]
        if let Some(broker) = &self.broker {
            let value: Value = serde_json::to_value(data).map_err(|error| {
                tracing::error!(error = %error, "chat event did not serialize");
                AppError::default()
            })?;
            let options: PublishOptions = PublishOptions {
                event: Some(event.to_owned()),
                ..PublishOptions::default()
            };
            broker
                .publish(&conversation_id.to_string(), SseData::Json(value), options)
                .await?;
        }
        #[cfg(not(feature = "sse"))]
        let _ = (conversation_id, event, data);
        Ok(())
    }
}
