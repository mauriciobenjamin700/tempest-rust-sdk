//! Text generation: the contracts every backend shares, Python's `genai`.
//!
//! A backend answers a conversation ([`ChatMessage`]) through the traits of
//! this module, so a service typed against them changes engine without
//! changing code:
//!
//! - [`ChatBackend`] and [`ToolCallingBackend`]: what an agent holds.
//! - [`TextBackend`], [`ChatStreamingBackend`], [`ToolStreamingBackend`]:
//!   prompts and replies in pieces.
//! - [`StructuredTextBackend`] and [`StructuredCompletionBackend`]: a reply
//!   parsed into a struct deriving [`Schema`](macro@crate::Schema).
//! - [`SupportsEmbed`] and [`SupportsRetrieve`]: vectors and context.
//! - [`SupportsImageGeneration`], [`SupportsVisionGenerate`],
//!   [`SpeechTranscriber`], [`SpeechSynthesizer`] and
//!   [`SupportsWebRetrieve`]: what the ready-made tools of an agent hold.
//! - [`StreamingSpeechSynthesizer`]: speech in pieces, for a player.
//! - [`ModerationBackend`]: what screens a prompt or a reply.
//!
//! [`rag`] feeds a model with knowledge it was not trained on: chunks,
//! vector stores, retrievers, name search, web search and chat memory.
//!
//! Next to them: token accounting ([`TokenUsage`], [`truncate_messages`]),
//! the reading of JSON out of a reply ([`parse_structured`]), a completion
//! cache ([`cached_generate`]), request batching ([`BatchScheduler`]) and
//! OpenTelemetry spans ([`GenAiSpan`]).
//!
//! The feature `genai-hosted` adds the backends of the hosted providers:
//! `AnthropicGenerator`, `OpenAiCompatGenerator` (`OpenAI`, Gemini,
//! DeepSeek, vLLM), `OpenAiCompatEmbedder` and `hosted_generator`, which
//! picks one by the model id. `OpenAiCompatSpeech` transcribes and speaks
//! over the same API.
//!
//! The feature `genai-ollama` adds `genai::ollama`, the backend of an
//! Ollama daemon, speech included.
//!
//! What the calls cost: `AiUsageStore` keeps one row per call and answers
//! per user, per service and per day (feature `db`), and `GenAiMetrics`
//! publishes requests, latency and tokens to Prometheus (feature
//! `prometheus`).
//!
//! [`AiChatPipeline`] answers one chat turn from end to end, with moderation,
//! memory, web context and tools. With the features `api` and `sse`,
//! `make_ai_chat_router` serves it and `make_genai_router` serves the
//! backends themselves.
//!
//! Nothing here logs a prompt, a completion or a key, and no error shows
//! one: [`GenAiError`] says what failed and where to look.

#[cfg(feature = "genai-hosted")]
mod backends;
mod batching;
mod completion;
mod embedding_prefixes;
mod embeddings;
mod error;
mod generation_cache;
mod hosted;
mod media;
mod message;
#[cfg(feature = "prometheus")]
mod metrics;
mod moderation;
#[cfg(feature = "genai-ollama")]
pub mod ollama;
mod pipeline;
mod protocols;
mod providers;
pub mod rag;
#[cfg(feature = "cache")]
mod redis_cache;
#[cfg(all(feature = "api", feature = "sse"))]
mod router;
mod schemas;
mod speech;
#[cfg(any(feature = "genai-hosted", feature = "genai-ollama"))]
mod speech_http;
mod stream;
mod structured;
mod tokens;
mod tool;
mod tracing;
#[cfg(all(feature = "api", feature = "sse", feature = "storage"))]
mod upload_router;
#[cfg(feature = "db")]
mod usage;

#[cfg(feature = "genai-hosted")]
pub use backends::{
    ANTHROPIC_PROVIDER, ANTHROPIC_STOP_REASONS, ANTHROPIC_VERSION, AnthropicGenerator,
    AnthropicGeneratorOptions, DEFAULT_ANTHROPIC_MAX_TOKENS, DEFAULT_SPEECH_MODEL,
    GenerateWithUsageOptions, HostedGenerator, HostedGeneratorOptions, OPENAI_FINISH_REASONS,
    OpenAiCompatEmbedder, OpenAiCompatEmbedderOptions, OpenAiCompatGenerator,
    OpenAiCompatGeneratorOptions, OpenAiCompatSpeech, OpenAiCompatSpeechOptions,
    OpenAiSynthesizeOptions, OpenAiTranscribeOptions, SPEECH_RESPONSE_FORMAT, STREAM_FORMAT,
    STREAM_RESPONSE_FORMAT, StructuredOutputMode, TRANSCRIPTION_RESPONSE_FORMAT, anthropic_usage,
    hosted_generator, to_anthropic_document, to_anthropic_image, to_anthropic_messages,
    to_anthropic_tools,
};
pub use batching::{BatchError, BatchScheduler, BatchSchedulerOptions};
pub use completion::{
    BuildStructuredCompletionOptions, DEFAULT_DOCUMENT_FILENAME, DOCUMENT_MEDIA_TYPES,
    DocumentPartOptions, Effort, PDF_MEDIA_TYPE, StopReason, StructuredCompletion,
    build_structured_completion, document_part, image_part, is_document_part,
};
pub use embedding_prefixes::{
    EmbeddingPrefixes, MULTILINGUAL_E5_PREFIXES, NOMIC_EMBED_TEXT_PREFIXES,
};
pub use embeddings::cosine_similarity;
pub use error::GenAiError;
pub use generation_cache::{
    CachedGenerateOptions, GenerationCache, InMemoryGenerationCache, cached_generate,
    is_deterministic, make_generation_key,
};
pub use hosted::{
    ANTHROPIC_STREAM_ERROR_STATUS, HostedApiError, HostedErrorKind, sse_data, stream_error,
    strict_json_schema,
};
#[cfg(feature = "http")]
pub use hosted::{hosted_error, raise_for_hosted_status};
pub use media::{
    GeneratedImage, ImageGenerationConfig, SpeechSynthesizer, SpeechTranscriber,
    StreamingSpeechSynthesizer, SupportsImageGeneration, SupportsVisionGenerate,
    SupportsWebRetrieve, SynthesizeOptions, SynthesizeStreamOptions, TranscribeOptions,
    Transcription, TranscriptionSegment, TranscriptionWord,
};
pub use message::{ChatMessage, ChatRole, MessageContent, ToolArguments, ToolCall};
#[cfg(feature = "prometheus")]
pub use metrics::{
    GenAiCallStatus, GenAiMetrics, GenAiMetricsOptions, GenAiRecordOptions, GenAiTrack,
};
pub use moderation::{MAX_BLOCKLIST_BYTES, ModerationBackend, ModerationResult, RuleModerator};
#[cfg(all(feature = "api", feature = "sse"))]
pub use pipeline::{
    AiChatCaller, AiChatRequestSchema, AiChatRouterOptions, AiChatTurnSchema, make_ai_chat_router,
};
pub use pipeline::{
    AiChatPipeline, AiChatPipelineOptions, AiChatRequest, AiChatResult, AiChatToolError,
    HistoryRole, StreamModeration,
};
pub use protocols::{
    ChatBackend, ChatStreamingBackend, CompleteStructuredOptions, GenAiFuture, GenerationOptions,
    StructuredCompletionBackend, StructuredTextBackend, SupportsEmbed, SupportsGenerate,
    SupportsRetrieve, TextBackend, ToolCallingBackend, ToolStreamingBackend,
};
pub use providers::{
    DEFAULT_ANTHROPIC_MODEL, DEFAULT_ANTHROPIC_URL, DEFAULT_DEEPSEEK_MODEL, DEFAULT_DEEPSEEK_URL,
    DEFAULT_GOOGLE_OPENAI_URL, DEFAULT_OPENAI_URL, DOCUMENT_PROVIDERS, GOOGLE_EFFORT_VALUES,
    HOSTED_PROVIDERS, HostedProvider, MODEL_PREFIXES, OPENAI_MAX_TOKENS_FIELD, resolve_provider,
    supports_documents,
};
#[cfg(feature = "cache")]
pub use redis_cache::{RedisGenerationCache, RedisGenerationCacheOptions};
#[cfg(all(feature = "api", feature = "sse"))]
pub use router::{
    ChatMessageSchema, ChatRequestSchema, ChatResponseSchema, EmbedRequestSchema,
    EmbedResponseSchema, GenAiRequestLimits, GenAiRouterOptions, GenerateRequestSchema,
    GenerateResponseSchema, RagRequestSchema, RagResponseSchema, TtsRequestSchema,
    make_genai_router,
};
pub use schemas::GenerationConfig;
pub use speech::{LanguageEnum, PcmAligner};
pub use stream::{ChatStreamEvent, GenAiStream, StreamSource};
pub use structured::{
    GenerateStructuredListOptions, StructuredFormatError, extract_json_list, extract_json_object,
    generate_structured_list, parse_structured, parse_structured_list,
};
pub use tokens::{
    DEFAULT_PER_MESSAGE_OVERHEAD, TokenEncoder, TokenUsage, TruncateMessagesOptions,
    count_message_tokens, count_tokens, truncate_messages,
};
pub(crate) use tool::function_spec;
pub use tool::{Tool, ToolError};
pub use tracing::GenAiSpan;
#[cfg(feature = "db")]
pub use usage::{
    AiUsageError, AiUsageStore, AiUsageStoreOptions, BaseAiUsageModel, DailyUsage, PerDayOptions,
    RecordDuration, RecordUsage, ServiceUsage, SubjectUsage, TopSubjectsOptions, UsageSince,
    UsageTotals, UsageWindow,
};
