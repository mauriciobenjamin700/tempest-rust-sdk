//! One-to-one and group messaging: the port of
//! `tempest_fastapi_sdk.chat`.
//!
//! The tables are `#[model]` kinds ([`BaseConversationModel`] and the
//! four others), [`ChatService`] holds the rules over five repositories,
//! and the enums, bounds and bodies are always compiled. With the `sse`
//! feature the service publishes each change on the conversation's
//! channel.

#[cfg(feature = "db")]
mod compose;
mod constants;
#[cfg(feature = "db")]
mod members;
#[cfg(feature = "db")]
mod messages;
#[cfg(feature = "db")]
mod models;
mod schemas;
#[cfg(feature = "db")]
mod service;
#[cfg(feature = "db")]
mod support;

pub use constants::{ConversationKindEnum, MessageKindEnum, ParticipantRoleEnum, SystemEventEnum};
#[cfg(feature = "db")]
pub use messages::{ChatMessageLike, ListMessagesOptions, NewAttachment};
#[cfg(feature = "db")]
pub use models::{
    BaseConversationModel, BaseConversationParticipantModel, BaseMessageAttachmentModel,
    BaseMessageModel, BaseMessageReactionModel, ChatTable, PARTICIPANT_UNIQUE_CONSTRAINT,
    attachment_indexes, conversation_indexes, message_indexes, participant_indexes,
    reaction_indexes,
};
pub use schemas::{
    AttachmentResponseSchema, ConversationCreateSchema, ConversationResponseSchema,
    ConversationUpdateSchema, FORWARD_TARGETS_MAX, ForwardSchema, MESSAGE_ATTACHMENTS_MAX,
    MESSAGE_BODY_MAX_LENGTH, MESSAGES_PAGE_SIZE_MAX, MarkReadSchema, MessageCreateSchema,
    MessageEditSchema, MessageResponseSchema, PARTICIPANT_IDS_MAX, ParticipantPreferencesSchema,
    ParticipantResponseSchema, REPLY_EXCERPT_LENGTH, ReactionCreateSchema, ReactionSummarySchema,
    ReceiptCountsSchema, ReplyPreviewSchema,
};
#[cfg(feature = "db")]
pub use service::{ChatService, PARTICIPANT_REMOVED_EVENT, StartConversationOptions};
