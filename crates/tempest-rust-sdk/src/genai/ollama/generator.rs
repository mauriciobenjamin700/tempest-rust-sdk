//! The generator.

use std::fmt;
use std::num::NonZeroU32;
use std::sync::{Arc, OnceLock};

use serde_json::{Map, Value};

use super::daemon::{Connection, Daemon};
use super::requests::{Call, Endpoint, Engine, messages_key};
use super::schema::require_every_property;
use super::stream::{event_stream, text_stream};
use super::{Body, DEFAULT_OLLAMA_URL, DEFAULT_TIMEOUT, KeepAlive, OllamaError, ThinkLevel};
#[cfg(feature = "prometheus")]
use crate::genai::GenAiMetrics;
use crate::genai::{
    ChatBackend, ChatMessage, ChatStreamEvent, ChatStreamingBackend, GenAiError, GenAiFuture,
    GenAiSpan, GenAiStream, GenerationCache, GenerationConfig, GenerationOptions,
    StructuredTextBackend, SupportsGenerate, TextBackend, ToolCallingBackend, ToolStreamingBackend,
    extract_json_object, parse_structured,
};
use crate::http_client::HttpClient;
use crate::python::strip;
use crate::retry::RetryPolicy;
use crate::schemas::input::Schema;

/// The arguments of [`OllamaGenerator`].
#[derive(Clone)]
pub struct OllamaGeneratorOptions {
    /// The model tag, already pulled (`llama3.2`).
    pub model: String,
    /// Where the daemon is. Default [`DEFAULT_OLLAMA_URL`].
    pub base_url: String,
    /// Seconds a connect, and each read, may take. Default `120`.
    pub timeout: f64,
    /// How long the model stays in memory; `None` is the daemon's default.
    pub keep_alive: Option<KeepAlive>,
    /// A client of yours; `timeout` and `retry_policy` are then its own.
    pub http_client: Option<HttpClient>,
    /// The retries. Default: the client's, without repeating a read that
    /// timed out, since the daemon starts the generation over.
    pub retry_policy: Option<RetryPolicy>,
    /// Where the replies of the calls that repeat themselves are kept.
    pub generation_cache: Option<Arc<dyn GenerationCache>>,
    /// Parameters of every call, under its own.
    pub config: Option<GenerationConfig>,
    /// The context window in tokens. `None` is the daemon's default, 4096
    /// unless it was configured; a longer prompt is cut to about half the
    /// window and a warning is logged.
    pub num_ctx: Option<NonZeroU32>,
    /// Ollama's own `options` on every request (`num_thread`, `num_gpu`),
    /// under the ones of the call.
    pub options: Map<String, Value>,
    /// Reasoning of every call; `None` is the model's default.
    pub think: Option<ThinkLevel>,
    /// `false` refuses a prompt longer than the window
    /// ([`ContextExceeded`](super::OllamaErrorKind::ContextExceeded))
    /// instead of cutting it. `None` is the daemon's default, `true`.
    pub truncate: Option<bool>,
    /// Where to record each call that is not a stream: `generate` for a
    /// prompt, `chat` for a conversation. A reply from the cache is no call.
    #[cfg(feature = "prometheus")]
    pub metrics: Option<GenAiMetrics>,
}

impl OllamaGeneratorOptions {
    /// The defaults for `model`.
    #[must_use]
    pub fn new(model: impl Into<String>) -> Self {
        Self {
            model: model.into(),
            base_url: DEFAULT_OLLAMA_URL.to_owned(),
            timeout: DEFAULT_TIMEOUT,
            keep_alive: None,
            http_client: None,
            retry_policy: None,
            generation_cache: None,
            config: None,
            num_ctx: None,
            options: Map::new(),
            think: None,
            truncate: None,
            #[cfg(feature = "prometheus")]
            metrics: None,
        }
    }
}

impl fmt::Debug for OllamaGeneratorOptions {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("OllamaGeneratorOptions")
            .field("model", &self.model)
            .field("timeout", &self.timeout)
            .field("keep_alive", &self.keep_alive)
            .field("config", &self.config)
            .field("num_ctx", &self.num_ctx)
            .field("options", &self.options)
            .field("think", &self.think)
            .field("truncate", &self.truncate)
            .finish_non_exhaustive()
    }
}

/// Text generation on an Ollama daemon: Python's `OllamaGenerator`.
///
/// It implements every text trait of [`genai`](crate::genai). Cheap to
/// clone; clones share the connections.
///
/// `think`, `truncate` and `images` go in the call as
/// [`OllamaCallOptions`](super::OllamaCallOptions), or by name in
/// [`GenerationOptions::overrides`]. The reasoning of a model never mixes
/// with its reply; [`chat_with_tools`](ToolCallingBackend::chat_with_tools)
/// keeps it under `thinking` in [`ChatMessage::extra`].
#[derive(Clone)]
pub struct OllamaGenerator {
    engine: Arc<Engine>,
}

impl fmt::Debug for OllamaGenerator {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("OllamaGenerator")
            .field("model", &self.engine.daemon.model)
            .field("options", &self.engine.options)
            .field("think", &self.engine.think)
            .field("truncate", &self.engine.truncate)
            .finish_non_exhaustive()
    }
}

/// The turns of a prompt with an instruction.
fn prompt_messages(prompt: &str, system: Option<&str>) -> Vec<ChatMessage> {
    system
        .filter(|system| !system.is_empty())
        .map(ChatMessage::system)
        .into_iter()
        .chain([ChatMessage::user(prompt)])
        .collect()
}

impl OllamaGenerator {
    /// Build the generator. Nothing is sent.
    ///
    /// # Errors
    ///
    /// [`GenAiError::Invalid`] when `num_ctx` is given twice, as a field
    /// and among `options`, or the HTTP client cannot be built.
    pub fn new(options: OllamaGeneratorOptions) -> Result<Self, GenAiError> {
        let mut defaults: Body = options.options;
        if let Some(num_ctx) = options.num_ctx {
            if defaults.contains_key("num_ctx") {
                return Err(GenAiError::Invalid(
                    "num_ctx given both as an argument and in options".to_owned(),
                ));
            }
            defaults.insert("num_ctx".to_owned(), Value::from(num_ctx.get()));
        }
        Ok(Self {
            engine: Arc::new(Engine {
                daemon: Daemon::new(Connection {
                    model: options.model,
                    base_url: options.base_url,
                    timeout: options.timeout,
                    keep_alive: options.keep_alive,
                    http_client: options.http_client,
                    retry_policy: options.retry_policy,
                })?,
                config: options.config,
                options: defaults,
                think: options.think,
                truncate: options.truncate,
                generation_cache: options.generation_cache,
                loaded_num_ctx: OnceLock::new(),
                #[cfg(feature = "prometheus")]
                metrics: options.metrics,
            }),
        })
    }

    /// The model tag.
    #[must_use]
    pub fn model(&self) -> &str {
        &self.engine.daemon.model
    }

    /// The reply to `prompt` as a `T`, after an optional `system` turn.
    ///
    /// The daemon constrains the reply to the schema of `T`, every field
    /// required, so the prompt does not have to ask for JSON. Put the
    /// instruction in `system`, apart from a long document in `prompt`.
    ///
    /// # Errors
    ///
    /// [`GenAiError::Invalid`] when the call sets `format`,
    /// [`GenAiError::Ollama`] when the daemon fails, answers nothing or
    /// ignores the schema, and [`GenAiError::Schema`] when the JSON is not
    /// a `T`.
    pub async fn generate_structured<T: Schema + Send>(
        &self,
        prompt: &str,
        system: Option<&str>,
        options: GenerationOptions,
    ) -> Result<T, GenAiError> {
        let call: Call = self
            .engine
            .structured_call(options, "generate_structured")?;
        let messages: Vec<ChatMessage> = prompt_messages(prompt, system);
        self.structured("generate_structured", &messages, &call, true)
            .await
    }

    async fn structured<T: Schema + Send>(
        &self,
        operation: &str,
        messages: &[ChatMessage],
        call: &Call,
        refuse_empty: bool,
    ) -> Result<T, GenAiError> {
        let model: &str = self.model();
        let format: Value = require_every_property(T::model_json_schema());
        let payload: Body =
            self.engine
                .chat_payload(messages, call, false, Some(("format", format)));
        GenAiSpan::new(operation, model)
            .run(async {
                let reply: Body = self.engine.send(Endpoint::Chat, payload).await?;
                let content: String = Endpoint::Chat.text(&reply);
                if refuse_empty && strip(&content).is_empty() {
                    return Err(OllamaError::no_content(model, reply.get("eval_count")).into());
                }
                if extract_json_object(&content).is_none() {
                    return Err(OllamaError::format_ignored(model, &content, call.think).into());
                }
                parse_structured(&content)
            })
            .await
    }
}

impl SupportsGenerate for OllamaGenerator {
    fn generate<'a>(
        &'a self,
        prompt: &'a str,
        options: GenerationOptions,
    ) -> GenAiFuture<'a, String> {
        Box::pin(async move {
            let call: Call = self.engine.call(options)?;
            let payload: Body = self.engine.generate_payload(prompt, &call, false);
            self.engine
                .text(Endpoint::Generate, prompt, &call, payload)
                .await
        })
    }
}

impl ChatBackend for OllamaGenerator {
    fn chat<'a>(
        &'a self,
        messages: &'a [ChatMessage],
        options: GenerationOptions,
    ) -> GenAiFuture<'a, String> {
        Box::pin(async move {
            let call: Call = self.engine.call_without_images(options)?;
            let payload: Body = self.engine.chat_payload(messages, &call, false, None);
            self.engine
                .text(Endpoint::Chat, &messages_key(messages), &call, payload)
                .await
        })
    }

    fn tool_calling(&self) -> Option<&dyn ToolCallingBackend> {
        Some(self)
    }
}

impl ToolCallingBackend for OllamaGenerator {
    fn chat_with_tools<'a>(
        &'a self,
        messages: &'a [ChatMessage],
        tools: &'a [Value],
        options: GenerationOptions,
    ) -> GenAiFuture<'a, ChatMessage> {
        Box::pin(async move {
            let call: Call = self.engine.call_without_images(options)?;
            let tools: Value = Value::Array(tools.to_vec());
            let payload: Body =
                self.engine
                    .chat_payload(messages, &call, false, Some(("tools", tools)));
            let mut reply: Body = self.engine.send(Endpoint::Chat, payload).await?;
            let mut message: Body = match reply.shift_remove("message") {
                Some(Value::Object(message)) => message,
                _ => Body::new(),
            };
            message
                .entry("role")
                .or_insert_with(|| Value::from("assistant"));
            Ok(ChatMessage::from_object(message))
        })
    }
}

impl TextBackend for OllamaGenerator {
    fn stream(&self, prompt: &str, options: GenerationOptions) -> GenAiStream<String> {
        text_stream(
            &self.engine,
            Endpoint::Generate,
            self.engine.call_without_images(options),
            |call| self.engine.generate_payload(prompt, call, true),
        )
    }

    fn chat_streaming(&self) -> Option<&dyn ChatStreamingBackend> {
        Some(self)
    }

    fn tool_streaming(&self) -> Option<&dyn ToolStreamingBackend> {
        Some(self)
    }
}

impl ChatStreamingBackend for OllamaGenerator {
    fn stream_chat(
        &self,
        messages: &[ChatMessage],
        options: GenerationOptions,
    ) -> GenAiStream<String> {
        text_stream(
            &self.engine,
            Endpoint::Chat,
            self.engine.call_without_images(options),
            |call| self.engine.chat_payload(messages, call, true, None),
        )
    }
}

impl ToolStreamingBackend for OllamaGenerator {
    fn stream_chat_with_tools(
        &self,
        messages: &[ChatMessage],
        tools: &[Value],
        options: GenerationOptions,
    ) -> GenAiStream<ChatStreamEvent> {
        event_stream(
            &self.engine,
            self.engine.call_without_images(options),
            |call| {
                let tools: Value = Value::Array(tools.to_vec());
                self.engine
                    .chat_payload(messages, call, true, Some(("tools", tools)))
            },
        )
    }
}

impl StructuredTextBackend for OllamaGenerator {
    async fn chat_structured<T: Schema + Send>(
        &self,
        messages: &[ChatMessage],
        options: GenerationOptions,
    ) -> Result<T, GenAiError> {
        let call: Call = self.engine.structured_call(options, "chat_structured")?;
        self.structured("chat", messages, &call, false).await
    }
}
