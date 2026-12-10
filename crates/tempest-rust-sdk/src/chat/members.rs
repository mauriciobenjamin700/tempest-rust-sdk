//! Group membership, roles and per-user preferences: the second half of
//! the port of `ChatService`.

use chrono::{DateTime, Utc};
use sea_orm::{ConnectionTrait, DatabaseTransaction, TransactionTrait};
use serde_json::{Map, json};
use uuid::Uuid;

use crate::chat::constants::{ConversationKindEnum, ParticipantRoleEnum, SystemEventEnum};
use crate::chat::models::{
    BaseConversationModel, BaseConversationParticipantModel, BaseMessageAttachmentModel,
    BaseMessageModel, BaseMessageReactionModel, ConversationRow, Loaded, ParticipantRow,
};
use crate::chat::schemas::{
    ConversationResponseSchema, ParticipantPreferencesSchema, ParticipantResponseSchema,
};
use crate::chat::service::{ChatService, PARTICIPANT_REMOVED_EVENT};
use crate::chat::support::{
    changed, forbidden, id, invalid, object, participant_response, role_of, save,
};
use crate::db::repository::GetOptions;
use crate::db::utc_now;
use crate::exceptions::AppError;

impl<Cv, Pt, Ms, At, Rc, C> ChatService<'_, Cv, Pt, Ms, At, Rc, C>
where
    Cv: BaseConversationModel,
    Pt: BaseConversationParticipantModel,
    Ms: BaseMessageModel,
    At: BaseMessageAttachmentModel,
    Rc: BaseMessageReactionModel,
    C: ConnectionTrait + TransactionTrait<Transaction = DatabaseTransaction>,
{
    /// The active membership of an admin or the owner, or a `403`.
    pub(crate) async fn require_admin(
        &self,
        conversation_id: Uuid,
        user_id: Uuid,
    ) -> Result<Loaded<Pt, ParticipantRow>, AppError> {
        let membership: Loaded<Pt, ParticipantRow> =
            self.require_membership(conversation_id, user_id).await?;
        if role_of(&membership.row)? == ParticipantRoleEnum::Member {
            return Err(forbidden(
                "only an admin or the owner can do that",
                object([("conversation_id", id(conversation_id))]),
            ));
        }
        Ok(membership)
    }

    /// Add `user_ids` to a group as members; someone who left comes back.
    ///
    /// Without `share_history`, a newcomer reads only from the moment they
    /// joined. Writes one `participants_added` system message when anyone
    /// was added.
    ///
    /// # Errors
    ///
    /// The repository's `404` for an unknown conversation; a `422` for a
    /// direct thread; a `403` when `actor_id` is not an admin.
    pub async fn add_participants(
        &self,
        conversation_id: Uuid,
        actor_id: Uuid,
        user_ids: &[Uuid],
        share_history: bool,
    ) -> Result<ConversationResponseSchema, AppError> {
        let conversation: Cv::Model = self
            .conversations
            .get_by_id(conversation_id, GetOptions::default())
            .await?;
        let row: ConversationRow = ConversationRow::of::<Cv>(&conversation)?;
        if row.kind == ConversationKindEnum::Direct.value() {
            return Err(invalid(
                "a direct conversation cannot take more participants",
                None,
                Map::new(),
            ));
        }
        self.require_admin(conversation_id, actor_id).await?;
        let now: DateTime<Utc> = utc_now();
        let history_from: Option<DateTime<Utc>> = if share_history { None } else { Some(now) };
        let mut added: Vec<Uuid> = Vec::new();
        for user_id in user_ids {
            match self.membership(conversation_id, *user_id).await? {
                Some(existing) if existing.row.left_at.is_none() => continue,
                Some(existing) => {
                    self.participants
                        .update(changed::<Pt>(
                            &existing.model,
                            vec![
                                ("left_at", Option::<DateTime<Utc>>::None.into()),
                                ("joined_at", Some(now).into()),
                                ("history_from", history_from.into()),
                            ],
                        ))
                        .await?;
                }
                None => {
                    self.participants
                        .add(Self::membership_row(
                            conversation_id,
                            *user_id,
                            ParticipantRoleEnum::Member,
                            now,
                            history_from,
                        ))
                        .await?;
                }
            }
            added.push(*user_id);
        }
        if !added.is_empty() {
            self.system_message(
                conversation_id,
                actor_id,
                SystemEventEnum::ParticipantsAdded,
                &added,
                Map::new(),
            )
            .await?;
        }
        self.get_conversation(conversation_id).await
    }

    /// End the membership of `user_id`, as an admin.
    ///
    /// # Errors
    ///
    /// A `403` when `actor_id` is not an admin, when `user_id` is not an
    /// active participant, or when `user_id` is the owner.
    pub async fn remove_participant(
        &self,
        conversation_id: Uuid,
        actor_id: Uuid,
        user_id: Uuid,
    ) -> Result<ConversationResponseSchema, AppError> {
        self.require_admin(conversation_id, actor_id).await?;
        let membership: Loaded<Pt, ParticipantRow> =
            self.require_membership(conversation_id, user_id).await?;
        if role_of(&membership.row)? == ParticipantRoleEnum::Owner {
            return Err(forbidden("the owner cannot be removed", Map::new()));
        }
        self.end_membership(
            conversation_id,
            actor_id,
            &membership,
            SystemEventEnum::ParticipantRemoved,
        )
        .await
    }

    /// End the caller's own membership.
    ///
    /// # Errors
    ///
    /// A `403` when `user_id` is not an active participant.
    pub async fn leave(
        &self,
        conversation_id: Uuid,
        user_id: Uuid,
    ) -> Result<ConversationResponseSchema, AppError> {
        let membership: Loaded<Pt, ParticipantRow> =
            self.require_membership(conversation_id, user_id).await?;
        self.end_membership(
            conversation_id,
            user_id,
            &membership,
            SystemEventEnum::ParticipantLeft,
        )
        .await
    }

    /// Stamp `left_at`, write the system message and publish
    /// [`PARTICIPANT_REMOVED_EVENT`].
    async fn end_membership(
        &self,
        conversation_id: Uuid,
        actor_id: Uuid,
        membership: &Loaded<Pt, ParticipantRow>,
        event: SystemEventEnum,
    ) -> Result<ConversationResponseSchema, AppError> {
        let updated: Pt::Model = self
            .participants
            .update(changed::<Pt>(
                &membership.model,
                vec![("left_at", Some(utc_now()).into())],
            ))
            .await?;
        self.system_message(
            conversation_id,
            actor_id,
            event,
            &[membership.row.user_id],
            Map::new(),
        )
        .await?;
        let response: ParticipantResponseSchema =
            participant_response(&ParticipantRow::of::<Pt>(&updated)?)?;
        self.publish(conversation_id, PARTICIPANT_REMOVED_EVENT, &response)
            .await?;
        self.get_conversation(conversation_id).await
    }

    /// Change the role of `user_id`.
    ///
    /// An admin may promote or demote a member, never to owner; only the
    /// owner may grant ownership or change an admin's or the owner's role.
    ///
    /// # Errors
    ///
    /// A `403` for a caller who is not an admin, for a target who is not
    /// an active participant, or for a change only the owner may make.
    pub async fn set_role(
        &self,
        conversation_id: Uuid,
        actor_id: Uuid,
        user_id: Uuid,
        role: ParticipantRoleEnum,
    ) -> Result<ParticipantResponseSchema, AppError> {
        let actor: Loaded<Pt, ParticipantRow> =
            self.require_admin(conversation_id, actor_id).await?;
        let membership: Loaded<Pt, ParticipantRow> =
            self.require_membership(conversation_id, user_id).await?;
        let actor_is_owner: bool = role_of(&actor.row)? == ParticipantRoleEnum::Owner;
        let target_is_member: bool = role_of(&membership.row)? == ParticipantRoleEnum::Member;
        if !actor_is_owner && (!target_is_member || role == ParticipantRoleEnum::Owner) {
            return Err(forbidden(
                "only the owner can grant ownership or change the role of an admin or the owner",
                object([("conversation_id", id(conversation_id))]),
            ));
        }
        let updated: Pt::Model = self
            .participants
            .update(changed::<Pt>(
                &membership.model,
                vec![("role", role.value().into())],
            ))
            .await?;
        self.system_message(
            conversation_id,
            actor_id,
            SystemEventEnum::RoleChanged,
            &[user_id],
            object([("role", json!(role.value()))]),
        )
        .await?;
        participant_response(&ParticipantRow::of::<Pt>(&updated)?)
    }

    /// Rename a group or change its subject, as an admin. Each change
    /// writes its own system message; `None` keeps the value.
    ///
    /// # Errors
    ///
    /// A `403` when `actor_id` is not an admin; the repository's `404`.
    pub async fn update_conversation(
        &self,
        conversation_id: Uuid,
        actor_id: Uuid,
        title: Option<&str>,
        description: Option<&str>,
    ) -> Result<ConversationResponseSchema, AppError> {
        self.require_admin(conversation_id, actor_id).await?;
        let mut conversation: Cv::Model = self
            .conversations
            .get_by_id(conversation_id, GetOptions::default())
            .await?;
        if let Some(title) = title {
            conversation = self
                .conversations
                .update(changed::<Cv>(
                    &conversation,
                    vec![("title", Some(title.to_owned()).into())],
                ))
                .await?;
            self.system_message(
                conversation_id,
                actor_id,
                SystemEventEnum::TitleChanged,
                &[],
                object([("title", json!(title))]),
            )
            .await?;
        }
        if let Some(description) = description {
            self.conversations
                .update(changed::<Cv>(
                    &conversation,
                    vec![("description", Some(description.to_owned()).into())],
                ))
                .await?;
            self.system_message(
                conversation_id,
                actor_id,
                SystemEventEnum::DescriptionChanged,
                &[],
                Map::new(),
            )
            .await?;
        }
        self.get_conversation(conversation_id).await
    }

    /// Pin, archive or mute the conversation for `user_id` alone; `None`
    /// keeps a setting.
    ///
    /// # Errors
    ///
    /// A `403` when `user_id` is not an active participant.
    pub async fn set_preferences(
        &self,
        conversation_id: Uuid,
        user_id: Uuid,
        preferences: ParticipantPreferencesSchema,
    ) -> Result<ParticipantResponseSchema, AppError> {
        let membership: Loaded<Pt, ParticipantRow> =
            self.require_membership(conversation_id, user_id).await?;
        let mut columns: Vec<(&str, sea_orm::Value)> = Vec::new();
        if let Some(is_pinned) = preferences.is_pinned {
            columns.push(("is_pinned", is_pinned.into()));
        }
        if let Some(is_archived) = preferences.is_archived {
            columns.push(("is_archived", is_archived.into()));
        }
        if let Some(muted_until) = preferences.muted_until {
            columns.push(("muted_until", Some(muted_until).into()));
        }
        let updated: Pt::Model = save(&self.participants, &membership.model, columns).await?;
        participant_response(&ParticipantRow::of::<Pt>(&updated)?)
    }
}
