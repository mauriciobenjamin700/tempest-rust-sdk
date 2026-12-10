//! `GET {prefix}/conversations/{conversation_id}/stream`: Python's
//! `stream_messages` route of `tempest_fastapi_sdk.chat.router`.

use axum::response::{IntoResponse, Response};
use uuid::Uuid;

use crate::chat::models::{
    BaseConversationModel, BaseConversationParticipantModel, BaseMessageAttachmentModel,
    BaseMessageModel, BaseMessageReactionModel,
};
use crate::chat::router::{Shared, not_in_conversation};
use crate::exceptions::{AppError, NotFoundException};

/// The `404` of a router whose service publishes nowhere.
fn not_enabled() -> AppError {
    NotFoundException {
        message: Some("Real-time streaming is not enabled.".to_owned()),
        ..NotFoundException::default()
    }
    .into()
}

/// Open `user_id`'s stream of `conversation_id`: `403` outside it,
/// `404` without a broker.
pub(crate) async fn open<Cv, Pt, Ms, At, Rc>(
    state: &Shared<Cv, Pt, Ms, At, Rc>,
    conversation_id: Uuid,
    user_id: Uuid,
) -> Response
where
    Cv: BaseConversationModel,
    Pt: BaseConversationParticipantModel,
    Ms: BaseMessageModel,
    At: BaseMessageAttachmentModel,
    Rc: BaseMessageReactionModel,
{
    match subscribe(state, conversation_id, user_id).await {
        Ok(response) => response,
        Err(error) => error.into_response(),
    }
}

/// The stream response, or the error that refuses it.
#[cfg(feature = "sse")]
async fn subscribe<Cv, Pt, Ms, At, Rc>(
    state: &Shared<Cv, Pt, Ms, At, Rc>,
    conversation_id: Uuid,
    user_id: Uuid,
) -> Result<Response, AppError>
where
    Cv: BaseConversationModel,
    Pt: BaseConversationParticipantModel,
    Ms: BaseMessageModel,
    At: BaseMessageAttachmentModel,
    Rc: BaseMessageReactionModel,
{
    use std::sync::Arc;
    use std::time::Duration;

    use crate::chat::stream::{StillMember, member_body};
    use crate::sse::{SseResponseOptions, sse_response};

    let service = (state.service_factory)();
    let allowed: bool = service.is_participant(conversation_id, user_id).await?;
    let broker = service.broker.clone();
    if !allowed {
        return Err(not_in_conversation());
    }
    let Some(broker) = broker else {
        return Err(not_enabled());
    };
    let history_from = service
        .membership(conversation_id, user_id)
        .await?
        .and_then(|membership| membership.row.history_from);
    let factory = Arc::clone(&state.service_factory);
    let still_member: StillMember = Arc::new(move || {
        let factory = Arc::clone(&factory);
        Box::pin(async move {
            (factory)()
                .is_participant(conversation_id, user_id)
                .await
                .unwrap_or(false)
        })
    });
    let recheck = state.membership_recheck_seconds.map(|seconds| {
        (
            Duration::try_from_secs_f64(seconds).unwrap_or(Duration::ZERO),
            still_member,
        )
    });
    let channel: String = conversation_id.to_string();
    let stream = broker.register(&channel).map_err(|error| {
        tracing::error!(error = %error, "chat stream channel is reserved");
        AppError::default()
    })?;
    let body = member_body(stream.clone(), &user_id.to_string(), history_from, recheck);
    Ok(sse_response(
        body,
        SseResponseOptions {
            on_disconnect: Some(Box::new(move || broker.unregister(&channel, &stream))),
            ..SseResponseOptions::default()
        },
    ))
}

/// Without the `sse` feature no service has a broker: `403` outside the
/// conversation, `404` inside it.
#[cfg(not(feature = "sse"))]
async fn subscribe<Cv, Pt, Ms, At, Rc>(
    state: &Shared<Cv, Pt, Ms, At, Rc>,
    conversation_id: Uuid,
    user_id: Uuid,
) -> Result<Response, AppError>
where
    Cv: BaseConversationModel,
    Pt: BaseConversationParticipantModel,
    Ms: BaseMessageModel,
    At: BaseMessageAttachmentModel,
    Rc: BaseMessageReactionModel,
{
    if !(state.service_factory)()
        .is_participant(conversation_id, user_id)
        .await?
    {
        return Err(not_in_conversation());
    }
    Err(not_enabled())
}
