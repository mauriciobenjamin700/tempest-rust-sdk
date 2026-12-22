//! One chat turn from end to end: Python's `genai.pipeline`.

mod produce;
#[cfg(all(feature = "api", feature = "sse"))]
mod router;
mod tools;
mod types;

use std::fmt;
use std::sync::Arc;

use axum::body::Bytes;
use chrono::{DateTime, Utc};
use serde_json::Value;
use uuid::Uuid;

use self::produce::{Yielder, produce};
#[cfg(all(feature = "api", feature = "sse"))]
pub use self::router::{
    AiChatCaller, AiChatRequestSchema, AiChatRouterOptions, AiChatTurnSchema, make_ai_chat_router,
};
use self::tools::stream_with_tools;
pub use self::types::{
    AiChatRequest, AiChatResult, AiChatToolError, HistoryRole, StreamModeration,
};
#[cfg(feature = "http")]
use super::rag::{ContextOptions, WebSearch, build_context};
use super::rag::{MemoryHit, MemoryMessage, MemorySearch, SearchResult, SupportsChatMemory};
use super::{
    ChatMessage, GenAiError, GenAiStream, GenerationOptions, ModerationBackend, SpeechSynthesizer,
    SynthesizeOptions, TextBackend, TokenEncoder, Tool, TruncateMessagesOptions, truncate_messages,
};
use crate::encoding::encode_base64_standard;
use crate::python::strip;

/// Sources taken from the web for one turn: Python's `WebSearch` default.
#[cfg(feature = "http")]
const WEB_RESULTS: usize = 5;

/// What a pipeline has besides the model. Leave a piece out and its step
/// does not happen.
#[derive(Clone)]
pub struct AiChatPipelineOptions {
    /// Recalls what the person said in other conversations, and remembers
    /// this turn.
    pub memory: Option<Arc<dyn SupportsChatMemory>>,
    /// Answers `use_web_search`.
    #[cfg(feature = "http")]
    pub web_search: Option<WebSearch>,
    /// Answers `speak`.
    pub tts: Option<Arc<dyn SpeechSynthesizer>>,
    /// What the model may call. Ignored by a backend without tools.
    pub tools: Vec<Tool>,
    /// The instruction every turn starts with.
    pub base_system_prompt: String,
    /// Most steps with tools in one turn. Default `5`.
    pub max_tool_iterations: usize,
    /// Counts tokens for `max_context_tokens`: the model's own.
    pub tokenizer: Option<Arc<dyn TokenEncoder + Send + Sync>>,
    /// Drops the oldest turns above this many tokens. It needs the
    /// `tokenizer`.
    pub max_context_tokens: Option<usize>,
    /// Screens the message, its history and the reply.
    pub moderator: Option<Arc<dyn ModerationBackend>>,
    /// What a blocked turn is answered with.
    pub blocked_message: String,
    /// When a streamed reply is screened.
    pub stream_moderation: StreamModeration,
    /// Run the calls a small model writes as JSON in its reply. Default
    /// `true`.
    pub parse_text_tool_calls: bool,
}

impl Default for AiChatPipelineOptions {
    fn default() -> Self {
        Self {
            memory: None,
            #[cfg(feature = "http")]
            web_search: None,
            tts: None,
            tools: Vec::new(),
            base_system_prompt: String::new(),
            max_tool_iterations: 5,
            tokenizer: None,
            max_context_tokens: None,
            moderator: None,
            blocked_message: "Sorry, I can't help with that request.".to_owned(),
            stream_moderation: StreamModeration::default(),
            parse_text_tool_calls: true,
        }
    }
}

impl fmt::Debug for AiChatPipelineOptions {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("AiChatPipelineOptions")
            .field("memory", &self.memory.is_some())
            .field("tts", &self.tts.is_some())
            .field("tools", &self.tools)
            .field("max_tool_iterations", &self.max_tool_iterations)
            .field("max_context_tokens", &self.max_context_tokens)
            .field("moderator", &self.moderator.is_some())
            .field("stream_moderation", &self.stream_moderation)
            .field("parse_text_tool_calls", &self.parse_text_tool_calls)
            .finish_non_exhaustive()
    }
}

struct Pipeline {
    generator: Arc<dyn TextBackend>,
    options: AiChatPipelineOptions,
}

/// The conversation as the model gets it, and what went into it.
struct Prepared {
    messages: Vec<ChatMessage>,
    memory_hits: Vec<MemoryHit>,
    sources: Vec<SearchResult>,
}

/// One chat turn from end to end: moderation, memory, web context, tools
/// and the reply, whole or in pieces.
///
/// The order is fixed: the message and its history are screened before
/// anything reads them; then memory and web enter the `system` turn; the
/// model answers, calling tools on the way; the reply is screened before it
/// goes out; and the turn is remembered at the end. A blocked turn, a turn
/// that failed and a stream the reader left are not remembered.
///
/// Cheap to clone.
///
/// ```
/// # tokio::runtime::Builder::new_current_thread().build().unwrap().block_on(async {
/// use std::sync::Arc;
///
/// use tempest_rust_sdk::genai::{
///     AiChatPipeline, AiChatPipelineOptions, AiChatRequest, RuleModerator, TextBackend,
/// };
/// # use tempest_rust_sdk::genai::{ChatBackend, ChatMessage, GenAiFuture, GenAiStream, GenerationOptions, SupportsGenerate};
/// # struct Echo;
/// # impl SupportsGenerate for Echo {
/// #     fn generate<'a>(&'a self, prompt: &'a str, _: GenerationOptions) -> GenAiFuture<'a, String> {
/// #         Box::pin(async move { Ok(prompt.to_owned()) })
/// #     }
/// # }
/// # impl ChatBackend for Echo {
/// #     fn chat<'a>(&'a self, messages: &'a [ChatMessage], _: GenerationOptions) -> GenAiFuture<'a, String> {
/// #         Box::pin(async move { Ok(messages.last().map(ChatMessage::text).unwrap_or_default()) })
/// #     }
/// # }
/// # impl TextBackend for Echo {
/// #     fn stream(&self, prompt: &str, _: GenerationOptions) -> GenAiStream<String> {
/// #         GenAiStream::from_pieces(vec![Ok(prompt.to_owned())])
/// #     }
/// # }
/// let generator: Arc<dyn TextBackend> = Arc::new(Echo);
/// let pipeline: AiChatPipeline = AiChatPipeline::new(
///     generator,
///     AiChatPipelineOptions {
///         moderator: Some(Arc::new(RuleModerator::new(&["secret"]).unwrap())),
///         ..AiChatPipelineOptions::default()
///     },
/// );
/// let answer = pipeline.respond(AiChatRequest::new("chat-1", "Hello")).await.unwrap();
/// assert_eq!(answer.reply, "Hello");
/// let answer = pipeline.respond(AiChatRequest::new("chat-1", "the secret")).await.unwrap();
/// assert_eq!(answer.reply, "Sorry, I can't help with that request.");
/// # });
/// ```
#[derive(Clone)]
pub struct AiChatPipeline {
    inner: Arc<Pipeline>,
}

impl fmt::Debug for AiChatPipeline {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("AiChatPipeline")
            .field("options", &self.inner.options)
            .finish_non_exhaustive()
    }
}

/// The conversation as one prompt, for a backend that only streams a
/// prompt.
fn flatten_messages(messages: &[ChatMessage]) -> String {
    messages
        .iter()
        .map(|message| format!("{}: {}", message.role.as_str(), message.text()))
        .collect::<Vec<String>>()
        .join("\n\n")
}

impl AiChatPipeline {
    /// A pipeline around `generator`.
    #[must_use]
    pub fn new(generator: Arc<dyn TextBackend>, options: AiChatPipelineOptions) -> Self {
        Self {
            inner: Arc::new(Pipeline { generator, options }),
        }
    }

    /// Whether it remembers, and so needs to know who is talking.
    #[must_use]
    pub fn has_memory(&self) -> bool {
        self.inner.options.memory.is_some()
    }

    /// Answer one turn.
    ///
    /// A flagged message, or a flagged reply, is answered with the
    /// `blocked_message` and is not remembered.
    ///
    /// # Errors
    ///
    /// What the backend, the moderator, the memory search, the web search
    /// or the speech failed with; [`AiChatToolError`] inside
    /// [`GenAiError::Failed`] when a tool did. A turn the memory could not
    /// keep is logged and answered.
    pub async fn respond(&self, request: AiChatRequest) -> Result<AiChatResult, GenAiError> {
        let pipeline: &Pipeline = &self.inner;
        let blocked = || AiChatResult {
            reply: strip(&pipeline.options.blocked_message).to_owned(),
            ..AiChatResult::default()
        };
        if pipeline.input_flagged(&request).await? {
            return Ok(blocked());
        }
        let Prepared {
            mut messages,
            memory_hits,
            sources,
        } = pipeline.prepare(&request).await?;
        let backend = pipeline
            .generator
            .tool_calling()
            .filter(|_| !pipeline.options.tools.is_empty());
        let (reply, tool_calls_made): (String, Vec<String>) = match backend {
            Some(backend) => pipeline.run_tool_loop(backend, &mut messages).await?,
            None => (
                pipeline
                    .generator
                    .chat(&messages, GenerationOptions::default())
                    .await?,
                Vec::new(),
            ),
        };
        if pipeline.flagged(&reply).await? {
            return Ok(AiChatResult {
                sources,
                memory_hits,
                ..blocked()
            });
        }
        let audio_base64: Option<String> = match &pipeline.options.tts {
            Some(tts) if request.speak => {
                let wav: Bytes = tts.synthesize(&reply, SynthesizeOptions::default()).await?;
                Some(encode_base64_standard(&wav))
            }
            _ => None,
        };
        pipeline.index_turn(&request, &reply).await;
        Ok(AiChatResult {
            reply: strip(&reply).to_owned(),
            sources,
            memory_hits,
            tool_calls_made,
            audio_base64,
        })
    }

    /// Answer one turn in pieces.
    ///
    /// Nothing starts before the first [`next`](GenAiStream::next).
    /// Dropping the stream drops the call to the model where it stands, and
    /// the turn is not remembered.
    ///
    /// With a moderator every piece waits for the text up to it to be
    /// screened ([`StreamModeration::Incremental`]); a flagged one is
    /// replaced by the `blocked_message` and ends the stream.
    #[must_use]
    pub fn stream(&self, request: AiChatRequest) -> GenAiStream<String> {
        let pipeline: Arc<Pipeline> = Arc::clone(&self.inner);
        produce(|out| stream_turn(pipeline, request, out))
    }
}

async fn stream_turn(
    pipeline: Arc<Pipeline>,
    request: AiChatRequest,
    out: Yielder<String>,
) -> Result<(), GenAiError> {
    if pipeline.input_flagged(&request).await? {
        out.send(pipeline.options.blocked_message.clone()).await;
        return Ok(());
    }
    let messages: Vec<ChatMessage> = pipeline.prepare(&request).await?.messages;
    let mut pieces: GenAiStream<String> = open_reply(&pipeline, messages).await?;
    let buffered: bool = pipeline.options.moderator.is_some()
        && pipeline.options.stream_moderation == StreamModeration::Buffered;
    let mut reply: String = String::new();
    while let Some(piece) = pieces.next().await {
        let piece: String = piece?;
        reply.push_str(&piece);
        if buffered {
            continue;
        }
        if pipeline.flagged(&reply).await? {
            drop(pieces);
            out.send(pipeline.options.blocked_message.clone()).await;
            return Ok(());
        }
        out.send(piece).await;
    }
    drop(pieces);
    if buffered {
        if pipeline.flagged(&reply).await? {
            out.send(pipeline.options.blocked_message.clone()).await;
            return Ok(());
        }
        if !reply.is_empty() {
            out.send(reply.clone()).await;
        }
    }
    pipeline.index_turn(&request, &reply).await;
    Ok(())
}

/// The best stream the backend has: with tools, of a conversation, or of a
/// prompt. A backend that calls tools but does not stream them runs the
/// tools first and streams the answer after.
async fn open_reply(
    pipeline: &Arc<Pipeline>,
    mut messages: Vec<ChatMessage>,
) -> Result<GenAiStream<String>, GenAiError> {
    if !pipeline.options.tools.is_empty() {
        if pipeline.generator.tool_streaming().is_some() {
            let pipeline: Arc<Pipeline> = Arc::clone(pipeline);
            return Ok(produce(|out| stream_with_tools(pipeline, messages, out)));
        }
        if let Some(backend) = pipeline.generator.tool_calling() {
            pipeline.run_tool_loop(backend, &mut messages).await?;
        }
    }
    let options: GenerationOptions = GenerationOptions::default();
    Ok(match pipeline.generator.chat_streaming() {
        Some(backend) => backend.stream_chat(&messages, options),
        None => pipeline
            .generator
            .stream(&flatten_messages(&messages), options),
    })
}

impl Pipeline {
    async fn flagged(&self, text: &str) -> Result<bool, GenAiError> {
        match &self.options.moderator {
            None => Ok(false),
            Some(moderator) => Ok(moderator.check(text).await?.flagged),
        }
    }

    /// Whether the message, or any turn of the history the caller sent, is
    /// refused.
    async fn input_flagged(&self, request: &AiChatRequest) -> Result<bool, GenAiError> {
        if self.options.moderator.is_none() {
            return Ok(false);
        }
        if self.flagged(&request.content).await? {
            return Ok(true);
        }
        for turn in &request.history {
            if self.flagged(&turn.text()).await? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    #[cfg(feature = "http")]
    async fn web_context(
        &self,
        request: &AiChatRequest,
    ) -> Result<(String, Vec<SearchResult>), GenAiError> {
        match &self.options.web_search {
            Some(web_search) if request.use_web_search => {
                let sources: Vec<SearchResult> =
                    web_search.search(&request.content, WEB_RESULTS).await?;
                let context: String =
                    build_context(&request.content, &sources, ContextOptions::default());
                Ok((context, sources))
            }
            _ => Ok((String::new(), Vec::new())),
        }
    }

    async fn prepare(&self, request: &AiChatRequest) -> Result<Prepared, GenAiError> {
        let memory_hits: Vec<MemoryHit> = match (&self.options.memory, &request.user_id) {
            (Some(memory), Some(user_id)) => {
                memory
                    .search(MemorySearch {
                        exclude_chat_id: Some(&request.chat_id),
                        ..MemorySearch::new(user_id, &request.content)
                    })
                    .await?
            }
            _ => Vec::new(),
        };
        #[cfg(feature = "http")]
        let (context, sources): (String, Vec<SearchResult>) = self.web_context(request).await?;
        #[cfg(not(feature = "http"))]
        let (context, sources): (String, Vec<SearchResult>) = (String::new(), Vec::new());
        let mut messages: Vec<ChatMessage> = self.build_messages(request, &memory_hits, &context);
        if let (Some(tokenizer), Some(max_tokens)) =
            (&self.options.tokenizer, self.options.max_context_tokens)
        {
            messages = truncate_messages(
                &messages,
                max_tokens,
                tokenizer.as_ref(),
                TruncateMessagesOptions::default(),
            );
        }
        Ok(Prepared {
            messages,
            memory_hits,
            sources,
        })
    }

    fn build_messages(
        &self,
        request: &AiChatRequest,
        hits: &[MemoryHit],
        context: &str,
    ) -> Vec<ChatMessage> {
        let mut sections: Vec<String> = Vec::new();
        if !self.options.base_system_prompt.is_empty() {
            sections.push(self.options.base_system_prompt.clone());
        }
        if !hits.is_empty() {
            let lines: Vec<String> = std::iter::once("Relevant memory:".to_owned())
                .chain(hits.iter().map(|hit| format!("- {}", hit.content)))
                .collect();
            sections.push(lines.join("\n"));
        }
        if !context.is_empty() {
            sections.push(format!("Web context:\n{context}"));
        }
        let mut messages: Vec<ChatMessage> = Vec::new();
        if !sections.is_empty() {
            messages.push(ChatMessage::system(sections.join("\n\n")));
        }
        messages.extend(request.history.iter().cloned());
        let mut said: ChatMessage = ChatMessage::user(request.content.as_str());
        if !request.images.is_empty() {
            said.extra
                .insert("images".to_owned(), Value::from(request.images.clone()));
        }
        messages.push(said);
        messages
    }

    /// Remember both sides of the turn under its owner. A failure is
    /// logged: the person already has the answer.
    async fn index_turn(&self, request: &AiChatRequest, reply: &str) {
        let (Some(memory), Some(user_id)) = (&self.options.memory, &request.user_id) else {
            return;
        };
        let created_at: DateTime<Utc> = Utc::now();
        for (role, content) in [
            (HistoryRole::User, request.content.as_str()),
            (HistoryRole::Assistant, reply),
        ] {
            let message_id: String = Uuid::new_v4().to_string();
            let message: MemoryMessage<'_> = MemoryMessage {
                user_id,
                chat_id: &request.chat_id,
                message_id: &message_id,
                role: role.as_str(),
                content,
                created_at,
            };
            if let Err(error) = memory.index(message).await {
                tracing::warn!(
                    role = role.as_str(),
                    chat_id = request.chat_id,
                    error = %error,
                    "AiChatPipeline: a turn could not be remembered"
                );
            }
        }
    }
}
