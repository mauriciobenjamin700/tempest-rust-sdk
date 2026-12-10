//! One-to-one and group messaging: the port of
//! `tempest_fastapi_sdk.chat`.
//!
//! The tables are `#[model]` kinds ([`BaseConversationModel`] and the
//! four others), [`ChatService`] holds the rules over five repositories,
//! and the enums, bounds and bodies are always compiled. With the `sse`
//! feature the service publishes each change on the conversation's
//! channel, and [`make_chat_router`] (features `db` and `api`) serves it
//! over HTTP, with a per-member SSE stream under `sse`.

#[cfg(feature = "db")]
mod compose;
mod constants;
#[cfg(feature = "db")]
mod members;
#[cfg(feature = "db")]
mod messages;
#[cfg(feature = "db")]
mod models;
#[cfg(all(feature = "db", feature = "api"))]
mod router;
mod schemas;
#[cfg(feature = "db")]
mod service;
#[cfg(all(feature = "db", feature = "sse"))]
mod stream;
#[cfg(all(feature = "db", feature = "api"))]
mod stream_route;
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
#[cfg(all(feature = "db", feature = "api"))]
pub use router::{
    ChatCurrentUserId, ChatRouterOptions, ChatServiceFactory, MEMBERSHIP_RECHECK_SECONDS,
    make_chat_router,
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
#[cfg(all(feature = "db", feature = "sse"))]
pub use stream::{removed_user_id, scope_frame};
