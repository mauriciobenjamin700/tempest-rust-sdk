//! [`make_ai_chat_router`]: a pipeline over HTTP, Python's
//! `_pipeline_router`.

use std::fmt;
use std::sync::Arc;

use axum::extract::{FromRequestParts, State};
use axum::http::request::Parts;
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Json, Router};
use serde::Serialize;

use super::{AiChatPipeline, AiChatRequest, AiChatResult, HistoryRole};
use crate::Schema;
use crate::api::ValidJson;
use crate::core::BoxFuture;
use crate::exceptions::AppError;
use crate::genai::router::text_events;
use crate::genai::{ChatMessage, GenAiError};

/// Resolves the id of who is talking: Python's `current_user_id`
/// dependency. `Ok(None)` is an anonymous visitor, who has no memory; an
/// `Err` is answered as is.
pub type AiChatCaller =
    Arc<dyn Fn(&Parts) -> BoxFuture<'static, Result<Option<String>, AppError>> + Send + Sync>;

/// One turn of the history a caller sends.
#[derive(Debug, Clone, PartialEq, Eq, Schema, Serialize)]
pub struct AiChatTurnSchema {
    /// Who wrote it.
    pub role: HistoryRole,
    /// What it says.
    pub content: String,
}

/// The body of `POST {prefix}/chat` and `POST {prefix}/chat/stream`. It has
/// no user: that comes from [`AiChatRouterOptions::current_user_id`].
#[derive(Debug, Clone, PartialEq, Eq, Schema, Serialize)]
pub struct AiChatRequestSchema {
    /// The open conversation.
    pub chat_id: String,
    /// What the person said.
    pub content: String,
    /// The turns before it, oldest first.
    #[schema(default)]
    pub history: Vec<AiChatTurnSchema>,
    /// Images of the turn, base64.
    #[schema(default)]
    pub images: Vec<String>,
    /// Search the web first.
    #[schema(default = false)]
    pub use_web_search: bool,
    /// Speak the reply; the stream ignores it.
    #[schema(default = false)]
    pub speak: bool,
}

impl AiChatRequestSchema {
    /// The turn for the pipeline, said by `user_id`.
    #[must_use]
    pub fn into_request(self, user_id: Option<String>) -> AiChatRequest {
        AiChatRequest {
            user_id,
            chat_id: self.chat_id,
            content: self.content,
            history: self
                .history
                .into_iter()
                .map(|turn| ChatMessage::new(turn.role.into(), turn.content))
                .collect(),
            images: self.images,
            use_web_search: self.use_web_search,
            speak: self.speak,
        }
    }
}

/// The keyword arguments of [`make_ai_chat_router`].
///
/// Python's `dependencies` are a layer on the router, and its `tags` and
/// `docs_locale` document the routes in OpenAPI, where the Rust router is
/// not documented yet.
#[derive(Clone)]
pub struct AiChatRouterOptions {
    /// Who is talking. Resolved before the body is read.
    pub current_user_id: Option<AiChatCaller>,
    /// URL prefix. Default `"/api/ai-chat"`.
    pub prefix: String,
}

impl Default for AiChatRouterOptions {
    fn default() -> Self {
        Self {
            current_user_id: None,
            prefix: "/api/ai-chat".to_owned(),
        }
    }
}

impl fmt::Debug for AiChatRouterOptions {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("AiChatRouterOptions")
            .field("current_user_id", &self.current_user_id.is_some())
            .field("prefix", &self.prefix)
            .finish()
    }
}

struct RouterState {
    pipeline: AiChatPipeline,
    current_user_id: Option<AiChatCaller>,
}

struct Caller(Option<String>);

impl FromRequestParts<Arc<RouterState>> for Caller {
    type Rejection = Response;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &Arc<RouterState>,
    ) -> Result<Self, Self::Rejection> {
        match &state.current_user_id {
            None => Ok(Self(None)),
            Some(resolve) => resolve(parts)
                .await
                .map(Self)
                .map_err(IntoResponse::into_response),
        }
    }
}

/// `POST {prefix}/chat`.
async fn chat(
    State(state): State<Arc<RouterState>>,
    Caller(user_id): Caller,
    ValidJson(body): ValidJson<AiChatRequestSchema>,
) -> Result<Json<AiChatResult>, GenAiError> {
    state
        .pipeline
        .respond(body.into_request(user_id))
        .await
        .map(Json)
}

/// `POST {prefix}/chat/stream`.
async fn chat_stream(
    State(state): State<Arc<RouterState>>,
    Caller(user_id): Caller,
    ValidJson(body): ValidJson<AiChatRequestSchema>,
) -> Response {
    text_events(state.pipeline.stream(body.into_request(user_id)))
}

/// Build the router of a pipeline.
///
/// - `POST {prefix}/chat`: the whole answer, an [`AiChatResult`].
/// - `POST {prefix}/chat/stream`: one SSE event per piece and a closing
///   `done` event. A client that leaves cancels the call to the model. A
///   failure after the first byte cuts the connection, so a stream without
///   `done` is an incomplete answer.
///
/// Every turn spends money: put authentication and a rate limit in front of
/// it. The body is held in memory, up to axum's `DefaultBodyLimit` (2 MB):
/// raise it to take larger images.
///
/// # Errors
///
/// [`GenAiError::Invalid`] when the pipeline has a memory and there is no
/// [`current_user_id`](AiChatRouterOptions::current_user_id): nobody would
/// own what is remembered.
pub fn make_ai_chat_router<S>(
    pipeline: AiChatPipeline,
    options: AiChatRouterOptions,
) -> Result<Router<S>, GenAiError>
where
    S: Clone + Send + Sync + 'static,
{
    if pipeline.has_memory() && options.current_user_id.is_none() {
        return Err(GenAiError::Invalid(
            "make_ai_chat_router: a pipeline with memory= needs current_user_id=: taking the user \
             id from the request would let a caller recall somebody else's memory"
                .to_owned(),
        ));
    }
    let prefix: &str = options.prefix.trim_end_matches('/');
    Ok(Router::new()
        .route(&format!("{prefix}/chat"), post(chat))
        .route(&format!("{prefix}/chat/stream"), post(chat_stream))
        .with_state(Arc::new(RouterState {
            pipeline,
            current_user_id: options.current_user_id,
        })))
}
