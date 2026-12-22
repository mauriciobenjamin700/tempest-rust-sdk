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
//!
//! Next to them: token accounting ([`TokenUsage`], [`truncate_messages`]),
//! the reading of JSON out of a reply ([`parse_structured`]), a completion
//! cache ([`cached_generate`]), request batching ([`BatchScheduler`]) and
//! OpenTelemetry spans ([`GenAiSpan`]).
//!
//! Nothing here logs a prompt, a completion or a key, and no error shows
//! one: [`GenAiError`] says what failed and where to look.

mod batching;
mod completion;
mod error;
mod generation_cache;
mod hosted;
mod message;
mod protocols;
#[cfg(feature = "cache")]
mod redis_cache;
mod schemas;
mod stream;
mod structured;
mod tokens;
mod tracing;

pub use batching::{BatchError, BatchScheduler, BatchSchedulerOptions};
pub use completion::{
    BuildStructuredCompletionOptions, DEFAULT_DOCUMENT_FILENAME, DOCUMENT_MEDIA_TYPES,
    DocumentPartOptions, Effort, PDF_MEDIA_TYPE, StopReason, StructuredCompletion,
    build_structured_completion, document_part, image_part, is_document_part,
};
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
pub use message::{ChatMessage, ChatRole, MessageContent, ToolArguments, ToolCall};
pub use protocols::{
    ChatBackend, ChatStreamingBackend, CompleteStructuredOptions, GenAiFuture, GenerationOptions,
    StructuredCompletionBackend, StructuredTextBackend, SupportsEmbed, SupportsGenerate,
    SupportsRetrieve, TextBackend, ToolCallingBackend, ToolStreamingBackend,
};
#[cfg(feature = "cache")]
pub use redis_cache::{RedisGenerationCache, RedisGenerationCacheOptions};
pub use schemas::GenerationConfig;
pub use stream::{ChatStreamEvent, GenAiStream, StreamSource};
pub use structured::{
    GenerateStructuredListOptions, StructuredFormatError, extract_json_list, extract_json_object,
    generate_structured_list, parse_structured, parse_structured_list,
};
pub use tokens::{
    DEFAULT_PER_MESSAGE_OVERHEAD, TokenEncoder, TokenUsage, TruncateMessagesOptions,
    count_message_tokens, count_tokens, truncate_messages,
};
pub use tracing::GenAiSpan;
