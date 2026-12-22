//! [`make_genai_router`]: the backends over HTTP, Python's `genai.router`.

use std::fmt;
use std::num::NonZeroUsize;
use std::sync::Arc;

use axum::body::{Body, Bytes};
use axum::extract::State;
use axum::response::Response;
use axum::routing::post;
use axum::{Json, Router};
use serde::Serialize;
use serde_json::Value;

use super::{
    ChatMessage, ChatRole, GenAiError, GenAiStream, GenerationConfig, GenerationOptions,
    SupportsEmbed, SupportsRetrieve, TextBackend,
};
use crate::Schema;
use crate::api::ValidJson;
use crate::exceptions::{AppError, Details, ValidationException};
use crate::python::strip;
use crate::sse::{ServerSentEvent, SseData, SseResponseOptions, sse_response};

/// One turn of `POST {prefix}/chat`.
#[derive(Debug, Clone, PartialEq, Eq, Schema, Serialize)]
pub struct ChatMessageSchema {
    /// Who speaks: `system`, `user` or `assistant`.
    pub role: String,
    /// What it says.
    pub content: String,
}

/// The body of `POST {prefix}/generate` and `POST {prefix}/generate/stream`.
#[derive(Debug, Clone, PartialEq, Schema, Serialize)]
pub struct GenerateRequestSchema {
    /// The prompt.
    pub prompt: String,
    /// The parameters of the call.
    pub config: Option<GenerationConfig>,
}

/// The answer of `POST {prefix}/generate`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct GenerateResponseSchema {
    /// The completion.
    pub text: String,
}

/// The body of `POST {prefix}/chat`.
#[derive(Debug, Clone, PartialEq, Schema, Serialize)]
pub struct ChatRequestSchema {
    /// The conversation, oldest first.
    pub messages: Vec<ChatMessageSchema>,
    /// The parameters of the call.
    pub config: Option<GenerationConfig>,
}

/// The answer of `POST {prefix}/chat`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ChatResponseSchema {
    /// The reply.
    pub reply: String,
}

/// The body of `POST {prefix}/embed`.
#[derive(Debug, Clone, PartialEq, Eq, Schema, Serialize)]
pub struct EmbedRequestSchema {
    /// The texts.
    pub texts: Vec<String>,
}

/// The answer of `POST {prefix}/embed`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct EmbedResponseSchema {
    /// One vector per text, in order.
    pub vectors: Vec<Vec<f64>>,
    /// The length of each; `0` without texts.
    pub dimensions: usize,
}

/// The body of `POST {prefix}/rag`.
#[derive(Debug, Clone, PartialEq, Eq, Schema, Serialize)]
pub struct RagRequestSchema {
    /// The question.
    pub query: String,
    /// How many chunks go in the context.
    #[schema(
        default = 5,
        ge = 1,
        title = "Top-k",
        description = "How many chunks to include in the context."
    )]
    pub top_k: i64,
}

/// The answer of `POST {prefix}/rag`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RagResponseSchema {
    /// The block to put in the prompt.
    pub context: String,
}

/// The most one request may ask for, checked before the model runs. Above
/// any of them the answer is `422`, with the field and the limit in
/// `details`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GenAiRequestLimits {
    /// Characters of a prompt, of all the messages of a chat together, of a
    /// query and of each text to embed. Default `32000`.
    pub max_prompt_chars: NonZeroUsize,
    /// Messages of a chat. Default `100`.
    pub max_chat_messages: NonZeroUsize,
    /// The `max_new_tokens` a caller may ask for. One who does not ask gets
    /// the generator's own. Default `4096`.
    pub max_new_tokens: NonZeroUsize,
    /// Texts to embed in one request. Default `256`.
    pub max_embed_texts: NonZeroUsize,
    /// Chunks of context. Default `50`.
    pub max_top_k: NonZeroUsize,
}

/// A ceiling known not to be zero.
const fn limit(value: usize) -> NonZeroUsize {
    match NonZeroUsize::new(value) {
        Some(limit) => limit,
        None => NonZeroUsize::MIN,
    }
}

impl Default for GenAiRequestLimits {
    fn default() -> Self {
        Self {
            max_prompt_chars: limit(32_000),
            max_chat_messages: limit(100),
            max_new_tokens: limit(4_096),
            max_embed_texts: limit(256),
            max_top_k: limit(50),
        }
    }
}

/// Refuse `value` above `limit`.
fn check_at_most(field: &str, value: usize, limit: NonZeroUsize) -> Result<(), AppError> {
    if value <= limit.get() {
        return Ok(());
    }
    Err(ValidationException {
        message: Some(format!("{field} exceeds the limit of {limit}")),
        details: Details::from_iter([
            ("field".to_owned(), Value::from(field)),
            ("limit".to_owned(), Value::from(limit.get())),
        ]),
        ..ValidationException::default()
    }
    .into())
}

/// A count the schema already refused below zero.
fn count(value: i64) -> usize {
    usize::try_from(value).unwrap_or(if value < 0 { 0 } else { usize::MAX })
}

impl GenAiRequestLimits {
    fn check_text(&self, field: &str, text: &str) -> Result<(), AppError> {
        check_at_most(field, text.chars().count(), self.max_prompt_chars)
    }

    fn check_config(&self, config: Option<&GenerationConfig>) -> Result<(), AppError> {
        match config.and_then(|config| config.max_new_tokens) {
            None => Ok(()),
            Some(tokens) => check_at_most("max_new_tokens", count(tokens), self.max_new_tokens),
        }
    }

    fn check_chat(&self, messages: &[ChatMessageSchema]) -> Result<(), AppError> {
        check_at_most("messages", messages.len(), self.max_chat_messages)?;
        let characters: usize = messages
            .iter()
            .map(|message| message.content.chars().count())
            .sum();
        check_at_most("messages", characters, self.max_prompt_chars)
    }
}

/// The keyword arguments of [`make_genai_router`]. Each backend brings its
/// routes.
///
/// Python's `tags` and `docs_locale` document the routes in OpenAPI, where
/// the Rust router is not documented yet.
#[derive(Clone)]
pub struct GenAiRouterOptions {
    /// Serves `/generate`, `/generate/stream` and `/chat`.
    pub text_generator: Option<Arc<dyn TextBackend>>,
    /// Serves `/embed`.
    pub embedder: Option<Arc<dyn SupportsEmbed>>,
    /// Serves `/rag`.
    pub retriever: Option<Arc<dyn SupportsRetrieve>>,
    /// URL prefix. Default `"/api/genai"`.
    pub prefix: String,
    /// The ceilings of a request.
    pub limits: GenAiRequestLimits,
}

impl Default for GenAiRouterOptions {
    fn default() -> Self {
        Self {
            text_generator: None,
            embedder: None,
            retriever: None,
            prefix: "/api/genai".to_owned(),
            limits: GenAiRequestLimits::default(),
        }
    }
}

impl fmt::Debug for GenAiRouterOptions {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("GenAiRouterOptions")
            .field("text_generator", &self.text_generator.is_some())
            .field("embedder", &self.embedder.is_some())
            .field("retriever", &self.retriever.is_some())
            .field("prefix", &self.prefix)
            .field("limits", &self.limits)
            .finish()
    }
}

/// A backend and the ceilings of its routes.
struct Serving<T: ?Sized> {
    backend: Arc<T>,
    limits: GenAiRequestLimits,
}

impl<T: ?Sized> Clone for Serving<T> {
    fn clone(&self) -> Self {
        Self {
            backend: Arc::clone(&self.backend),
            limits: self.limits,
        }
    }
}

fn options_of(config: Option<GenerationConfig>) -> GenerationOptions {
    GenerationOptions {
        config,
        ..GenerationOptions::default()
    }
}

fn frame(data: String, event: Option<&str>) -> Bytes {
    let mut frame: ServerSentEvent = ServerSentEvent::new(SseData::Text(data));
    frame.event = event.map(str::to_owned);
    Bytes::from(frame.encode())
}

/// Ends the connection of a stream that failed. The failure is in the log.
#[derive(Debug)]
struct StreamFailed;

impl fmt::Display for StreamFailed {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("the generation failed")
    }
}

impl std::error::Error for StreamFailed {}

/// The pieces as SSE, then a `done` event. The status is already sent when
/// the backend fails, so a failure is logged and cuts the connection; a
/// client that leaves drops `pieces`.
pub(super) fn text_events(pieces: GenAiStream<String>) -> Response {
    let events = futures_util::stream::try_unfold(Some(pieces), |pieces| async move {
        let Some(mut pieces) = pieces else {
            return Ok(None);
        };
        match pieces.next().await {
            Some(Ok(piece)) => Ok(Some((frame(piece, None), Some(pieces)))),
            None => Ok(Some((frame(String::new(), Some("done")), None))),
            Some(Err(error)) => {
                let _logged: AppError = error.into();
                Err(StreamFailed)
            }
        }
    });
    sse_response(Body::from_stream(events), SseResponseOptions::default())
}

/// `POST {prefix}/generate`.
async fn generate(
    State(serving): State<Serving<dyn TextBackend>>,
    ValidJson(body): ValidJson<GenerateRequestSchema>,
) -> Result<Json<GenerateResponseSchema>, AppError> {
    serving.limits.check_text("prompt", &body.prompt)?;
    serving.limits.check_config(body.config.as_ref())?;
    let text: String = serving
        .backend
        .generate(&body.prompt, options_of(body.config))
        .await?;
    Ok(Json(GenerateResponseSchema {
        text: strip(&text).to_owned(),
    }))
}

/// `POST {prefix}/generate/stream`.
async fn generate_stream(
    State(serving): State<Serving<dyn TextBackend>>,
    ValidJson(body): ValidJson<GenerateRequestSchema>,
) -> Result<Response, AppError> {
    serving.limits.check_text("prompt", &body.prompt)?;
    serving.limits.check_config(body.config.as_ref())?;
    Ok(text_events(
        serving
            .backend
            .stream(&body.prompt, options_of(body.config)),
    ))
}

/// `POST {prefix}/chat`.
async fn chat(
    State(serving): State<Serving<dyn TextBackend>>,
    ValidJson(body): ValidJson<ChatRequestSchema>,
) -> Result<Json<ChatResponseSchema>, AppError> {
    serving.limits.check_chat(&body.messages)?;
    serving.limits.check_config(body.config.as_ref())?;
    let messages: Vec<ChatMessage> = body
        .messages
        .into_iter()
        .map(|message| ChatMessage::new(ChatRole::from(message.role.as_str()), message.content))
        .collect();
    let reply: String = serving
        .backend
        .chat(&messages, options_of(body.config))
        .await?;
    Ok(Json(ChatResponseSchema {
        reply: strip(&reply).to_owned(),
    }))
}

/// `POST {prefix}/embed`.
async fn embed(
    State(serving): State<Serving<dyn SupportsEmbed>>,
    ValidJson(body): ValidJson<EmbedRequestSchema>,
) -> Result<Json<EmbedResponseSchema>, AppError> {
    check_at_most("texts", body.texts.len(), serving.limits.max_embed_texts)?;
    for text in &body.texts {
        serving.limits.check_text("texts", text)?;
    }
    let vectors: Vec<Vec<f64>> = serving.backend.embed(&body.texts, None).await?;
    Ok(Json(EmbedResponseSchema {
        dimensions: vectors.first().map_or(0, Vec::len),
        vectors,
    }))
}

/// `POST {prefix}/rag`.
async fn rag_context(
    State(serving): State<Serving<dyn SupportsRetrieve>>,
    ValidJson(body): ValidJson<RagRequestSchema>,
) -> Result<Json<RagResponseSchema>, AppError> {
    let top_k: usize = count(body.top_k);
    serving.limits.check_text("query", &body.query)?;
    check_at_most("top_k", top_k, serving.limits.max_top_k)?;
    let context: String = serving.backend.retrieve(&body.query, Some(top_k)).await?;
    Ok(Json(RagResponseSchema {
        context: strip(&context).to_owned(),
    }))
}

/// Build a router with the routes of the backends you give it.
///
/// - `text_generator`: `POST {prefix}/generate`, `POST
///   {prefix}/generate/stream` (SSE, closed by a `done` event) and `POST
///   {prefix}/chat`.
/// - `embedder`: `POST {prefix}/embed`.
/// - `retriever`: `POST {prefix}/rag`.
///
/// The router knows no users and every call spends money: mount it behind a
/// layer that authenticates, and a rate limit. The caller of `/chat` writes
/// every role, `system` included; for a chat with instructions of your own
/// use [`make_ai_chat_router`](super::make_ai_chat_router).
///
/// ```
/// use std::sync::Arc;
///
/// use axum::Router;
/// use tempest_rust_sdk::genai::{GenAiRouterOptions, TextBackend, make_genai_router};
///
/// fn routes(generator: Arc<dyn TextBackend>) -> Router {
///     make_genai_router(GenAiRouterOptions {
///         text_generator: Some(generator),
///         ..GenAiRouterOptions::default()
///     })
///     .expect("a backend was given")
/// }
/// assert!(make_genai_router::<()>(GenAiRouterOptions::default()).is_err());
/// ```
///
/// # Errors
///
/// [`GenAiError::Invalid`] without any backend: the router would be empty.
pub fn make_genai_router<S>(options: GenAiRouterOptions) -> Result<Router<S>, GenAiError>
where
    S: Clone + Send + Sync + 'static,
{
    let GenAiRouterOptions {
        text_generator,
        embedder,
        retriever,
        prefix,
        limits,
    } = options;
    if text_generator.is_none() && embedder.is_none() && retriever.is_none() {
        return Err(GenAiError::Invalid(
            "make_genai_router needs at least one GenAI object (text_generator / embedder / \
             retriever)."
                .to_owned(),
        ));
    }
    let prefix: &str = prefix.trim_end_matches('/');
    let mut router: Router<S> = Router::new();
    if let Some(backend) = text_generator {
        router = router.merge(
            Router::new()
                .route(&format!("{prefix}/generate"), post(generate))
                .route(&format!("{prefix}/generate/stream"), post(generate_stream))
                .route(&format!("{prefix}/chat"), post(chat))
                .with_state(Serving { backend, limits }),
        );
    }
    if let Some(backend) = embedder {
        router = router.merge(
            Router::new()
                .route(&format!("{prefix}/embed"), post(embed))
                .with_state(Serving { backend, limits }),
        );
    }
    if let Some(backend) = retriever {
        router = router.merge(
            Router::new()
                .route(&format!("{prefix}/rag"), post(rag_context))
                .with_state(Serving { backend, limits }),
        );
    }
    Ok(router)
}
