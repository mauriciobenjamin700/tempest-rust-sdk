//! What a backend implements: the protocols of Python's `genai` and
//! `agents`.
//!
//! Python asks an object at run time whether it has `chat_with_tools`. Here
//! the required trait has a method that answers the capability,
//! [`ChatBackend::tool_calling`], so one `Arc<dyn ChatBackend>` is enough
//! for an agent and the answer cannot disagree with what is implemented.

use std::future::Future;

use serde_json::{Map, Value};

use super::completion::{Effort, StructuredCompletion};
use super::error::GenAiError;
use super::message::ChatMessage;
use super::schemas::GenerationConfig;
use super::stream::{ChatStreamEvent, GenAiStream};
use crate::core::BoxFuture;
use crate::schemas::input::Schema;

/// What a call to a backend returns.
pub type GenAiFuture<'a, T> = BoxFuture<'a, Result<T, GenAiError>>;

/// The parameters of one generation: Python's `config=` and `**kwargs`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct GenerationOptions {
    /// The typed parameters.
    pub config: Option<GenerationConfig>,
    /// More parameters by name, winning over `config`: the ones of
    /// [`GenerationConfig`] or the provider's own. `null` takes a
    /// parameter out of the call, a default included.
    pub overrides: Map<String, Value>,
}

impl From<GenerationConfig> for GenerationOptions {
    fn from(config: GenerationConfig) -> Self {
        Self {
            config: Some(config),
            overrides: Map::new(),
        }
    }
}

/// A backend that continues a prompt.
pub trait SupportsGenerate: Send + Sync {
    /// The completion of `prompt`.
    fn generate<'a>(
        &'a self,
        prompt: &'a str,
        options: GenerationOptions,
    ) -> GenAiFuture<'a, String>;
}

/// A backend that answers a conversation: what an agent needs.
///
/// ```
/// use std::sync::Arc;
///
/// use tempest_rust_sdk::genai::{ChatBackend, ChatMessage, GenAiFuture, GenerationOptions};
///
/// struct Echo;
///
/// impl ChatBackend for Echo {
///     fn chat<'a>(
///         &'a self,
///         messages: &'a [ChatMessage],
///         _options: GenerationOptions,
///     ) -> GenAiFuture<'a, String> {
///         Box::pin(async move { Ok(messages.last().map(ChatMessage::text).unwrap_or_default()) })
///     }
/// }
///
/// let backend: Arc<dyn ChatBackend> = Arc::new(Echo);
/// assert!(backend.tool_calling().is_none());
/// ```
pub trait ChatBackend: Send + Sync {
    /// The reply to `messages`, oldest first.
    fn chat<'a>(
        &'a self,
        messages: &'a [ChatMessage],
        options: GenerationOptions,
    ) -> GenAiFuture<'a, String>;

    /// This backend with tools, or `None` when it cannot call them. A
    /// backend implementing [`ToolCallingBackend`] returns `Some(self)`.
    fn tool_calling(&self) -> Option<&dyn ToolCallingBackend> {
        None
    }
}

/// A backend whose model can ask for tools.
pub trait ToolCallingBackend: ChatBackend {
    /// The reply to `messages` with `tools` available: an `assistant` turn
    /// with the text, the calls, or both.
    ///
    /// A tool is `{"type": "function", "function": {"name",
    /// "description", "parameters"}}`.
    fn chat_with_tools<'a>(
        &'a self,
        messages: &'a [ChatMessage],
        tools: &'a [Value],
        options: GenerationOptions,
    ) -> GenAiFuture<'a, ChatMessage>;
}

/// A complete text backend: prompt, conversation and pieces.
pub trait TextBackend: SupportsGenerate + ChatBackend {
    /// The completion of `prompt`, in pieces.
    fn stream(&self, prompt: &str, options: GenerationOptions) -> GenAiStream<String>;

    /// This backend streaming a conversation, or `None` when it only
    /// streams a prompt.
    fn chat_streaming(&self) -> Option<&dyn ChatStreamingBackend> {
        None
    }

    /// This backend streaming with tools, or `None` when it cannot.
    fn tool_streaming(&self) -> Option<&dyn ToolStreamingBackend> {
        None
    }
}

/// A backend that streams a conversation, `system` turn and all.
pub trait ChatStreamingBackend: Send + Sync {
    /// The reply to `messages`, in pieces.
    fn stream_chat(
        &self,
        messages: &[ChatMessage],
        options: GenerationOptions,
    ) -> GenAiStream<String>;
}

/// A backend that streams a reply with tools attached, in one generation.
pub trait ToolStreamingBackend: Send + Sync {
    /// The reply to `messages` with `tools` available: the text as it
    /// arrives and, when the model asked for tools, one
    /// [`ChatStreamEvent::ToolCalls`] last.
    fn stream_chat_with_tools(
        &self,
        messages: &[ChatMessage],
        tools: &[Value],
        options: GenerationOptions,
    ) -> GenAiStream<ChatStreamEvent>;
}

/// A backend that answers with a struct.
///
/// The schema is a type parameter, as in Python, so this trait is used as a
/// bound and not as `dyn`.
pub trait StructuredTextBackend: Send + Sync {
    /// The reply to `messages`, parsed into `T`.
    ///
    /// # Errors
    ///
    /// [`GenAiError::NoJson`] and [`GenAiError::Schema`] when the reply is
    /// not a `T`, and what the call itself fails with.
    fn chat_structured<T: Schema + Send>(
        &self,
        messages: &[ChatMessage],
        options: GenerationOptions,
    ) -> impl Future<Output = Result<T, GenAiError>> + Send;
}

/// The keyword arguments of
/// [`complete_structured`](StructuredCompletionBackend::complete_structured).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct CompleteStructuredOptions {
    /// Reasoning effort; `None` is the provider's default.
    pub effort: Option<Effort>,
    /// Ask the provider to cache the system turn. Default `false`.
    pub cache_system: bool,
    /// Output budget of this call.
    pub max_tokens: Option<u32>,
    /// The typed parameters.
    pub config: Option<GenerationConfig>,
    /// More parameters by name, as in [`GenerationOptions::overrides`].
    pub overrides: Map<String, Value>,
}

/// A backend that answers with a struct and says what the call cost and why
/// it stopped.
pub trait StructuredCompletionBackend: Send + Sync {
    /// The outcome of a reply constrained to `T`. A refusal, a reply cut at
    /// the budget and a reply that is not a `T` are outcomes, not errors.
    ///
    /// # Errors
    ///
    /// Only what the call itself fails with.
    fn complete_structured<T: Schema + Send>(
        &self,
        messages: &[ChatMessage],
        options: CompleteStructuredOptions,
    ) -> impl Future<Output = Result<StructuredCompletion<T>, GenAiError>> + Send;
}

/// Turns texts into vectors, one per text.
pub trait SupportsEmbed: Send + Sync {
    /// One vector per text, in order. `batch_size` is how many texts go in
    /// one call; `None` is the embedder's own default.
    fn embed<'a>(
        &'a self,
        texts: &'a [String],
        batch_size: Option<usize>,
    ) -> GenAiFuture<'a, Vec<Vec<f64>>>;

    /// One vector per search query. An embedder whose model tells queries
    /// from passages overrides it; the default is [`embed`](Self::embed).
    fn embed_query<'a>(
        &'a self,
        texts: &'a [String],
        batch_size: Option<usize>,
    ) -> GenAiFuture<'a, Vec<Vec<f64>>> {
        self.embed(texts, batch_size)
    }

    /// One vector per passage of the corpus, as
    /// [`embed_query`](Self::embed_query).
    fn embed_passages<'a>(
        &'a self,
        texts: &'a [String],
        batch_size: Option<usize>,
    ) -> GenAiFuture<'a, Vec<Vec<f64>>> {
        self.embed(texts, batch_size)
    }

    /// The model behind the vectors, as the spans name it
    /// (`gen_ai.request.model`): Python's `model_id` attribute. `None`, the
    /// default, is an embedder without one.
    fn model_id(&self) -> Option<&str> {
        None
    }
}

/// Query in, block of context for the prompt out.
pub trait SupportsRetrieve: Send + Sync {
    /// Search the corpus. `top_k` is how many passages to take; `None` is
    /// the retriever's own default.
    fn retrieve<'a>(&'a self, query: &'a str, top_k: Option<usize>) -> GenAiFuture<'a, String>;
}
