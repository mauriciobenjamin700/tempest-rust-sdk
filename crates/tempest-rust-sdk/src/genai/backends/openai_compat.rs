//! `OpenAI` and every server that speaks its chat API (DeepSeek, Gemini,
//! vLLM, TGI).

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::sync::Arc;

use serde_json::{Map, Value, json};

use super::http::{Body, Connection, EventStream, HostedHttp};
use super::openai_wire::{
    TextReader, ToolReader, assistant_turn, carries_document, content, first_choice, text_or_empty,
    wire_messages,
};
use super::{GenerateWithUsageOptions, prompt_messages, refuse_reserved};
use crate::genai::{
    BuildStructuredCompletionOptions, ChatBackend, ChatMessage, ChatStreamEvent,
    ChatStreamingBackend, CompleteStructuredOptions, DEFAULT_OPENAI_URL, Effort, GenAiError,
    GenAiFuture, GenAiStream, GenerationConfig, GenerationOptions, StopReason,
    StructuredCompletion, StructuredCompletionBackend, StructuredTextBackend, SupportsGenerate,
    TextBackend, TokenUsage, ToolCallingBackend, ToolStreamingBackend, build_structured_completion,
    parse_structured,
};
#[cfg(feature = "prometheus")]
use crate::genai::{GenAiMetrics, GenAiTrack};
use crate::http_client::HttpClient;
use crate::python::{dumps_ascii, is_truthy, repr_str, str_value};
use crate::retry::RetryPolicy;
use crate::schemas::input::Schema;

/// `finish_reason` of the `OpenAI` wire, normalized. Anything else is
/// [`StopReason::Other`].
pub const OPENAI_FINISH_REASONS: [(&str, StopReason); 4] = [
    ("stop", StopReason::End),
    ("length", StopReason::MaxTokens),
    ("content_filter", StopReason::Refusal),
    ("tool_calls", StopReason::ToolUse),
];

/// Parameters only a local engine reads, dropped unless
/// [`OpenAiCompatGeneratorOptions::forward_params`] names them.
const HF_ONLY_PARAMS: [&str; 3] = ["do_sample", "top_k", "repetition_penalty"];

/// The `op` of a conversation, and of a prompt.
const CHAT_OP: &str = "chat";
const GENERATE_OP: &str = "generate";

const RESERVED_BODY_KEYS: [&str; 3] = ["messages", "model", "stream"];

/// How many characters of the schema's name go on the wire.
const SCHEMA_NAME_CHARS: usize = 64;

/// How a server is asked for JSON.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum StructuredOutputMode {
    /// `response_format: json_schema`, with the schema.
    #[default]
    JsonSchema,
    /// `response_format: json_object`, with the schema in a last `system`
    /// turn: DeepSeek.
    JsonObject,
}

/// The arguments of [`OpenAiCompatGenerator`].
#[derive(Clone)]
pub struct OpenAiCompatGeneratorOptions {
    /// The model id.
    pub model: String,
    /// The key, sent as `Authorization: Bearer`.
    pub api_key: String,
    /// The API root. Default [`DEFAULT_OPENAI_URL`].
    pub base_url: String,
    /// Seconds each read may take. Default `120`.
    pub timeout: f64,
    /// Fields on every body, under the ones of the call.
    pub extra_body: Map<String, Value>,
    /// Headers on every request, under `Authorization`.
    pub extra_headers: Vec<(String, String)>,
    /// A client of yours; `timeout` and `retry_policy` are then its own.
    pub http_client: Option<HttpClient>,
    /// The retries. Default: the client's, without repeating a read that
    /// timed out, since the generation was billed.
    pub retry_policy: Option<RetryPolicy>,
    /// `do_sample`, `top_k` or `repetition_penalty`, for a server that
    /// reads them (vLLM).
    pub forward_params: BTreeSet<String>,
    /// The name in the errors. Default `"openai-compatible"`.
    pub provider: String,
    /// The body field of the output budget. Default `"max_tokens"`.
    pub max_tokens_field: String,
    /// How to ask for JSON. Default [`StructuredOutputMode::JsonSchema`].
    pub structured_output: StructuredOutputMode,
    /// The body field of the effort; `None` sends none. Default
    /// `"reasoning_effort"`.
    pub effort_field: Option<String>,
    /// The provider's spelling of an effort, when it is another one.
    pub effort_values: BTreeMap<Effort, String>,
    /// Whether the provider reads a
    /// [`document_part`](crate::genai::document_part). Default `true`.
    pub accepts_documents: bool,
    /// Where to record each call that is not a stream: `generate` for a
    /// prompt, `chat` for a conversation.
    #[cfg(feature = "prometheus")]
    pub metrics: Option<GenAiMetrics>,
}

impl OpenAiCompatGeneratorOptions {
    /// The defaults for `model`.
    #[must_use]
    pub fn new(model: impl Into<String>, api_key: impl Into<String>) -> Self {
        Self {
            model: model.into(),
            api_key: api_key.into(),
            base_url: DEFAULT_OPENAI_URL.to_owned(),
            timeout: 120.0,
            extra_body: Map::new(),
            extra_headers: Vec::new(),
            http_client: None,
            retry_policy: None,
            forward_params: BTreeSet::new(),
            provider: "openai-compatible".to_owned(),
            max_tokens_field: "max_tokens".to_owned(),
            structured_output: StructuredOutputMode::JsonSchema,
            effort_field: Some("reasoning_effort".to_owned()),
            effort_values: BTreeMap::new(),
            accepts_documents: true,
            #[cfg(feature = "prometheus")]
            metrics: None,
        }
    }
}

impl fmt::Debug for OpenAiCompatGeneratorOptions {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("OpenAiCompatGeneratorOptions")
            .field("model", &self.model)
            .field("api_key", &"***")
            .field("base_url", &self.base_url)
            .field("timeout", &self.timeout)
            .field("provider", &self.provider)
            .field("max_tokens_field", &self.max_tokens_field)
            .field("structured_output", &self.structured_output)
            .field("effort_field", &self.effort_field)
            .field("effort_values", &self.effort_values)
            .field("accepts_documents", &self.accepts_documents)
            .finish_non_exhaustive()
    }
}

/// The parts a call reads, shared with its streams.
struct Inner {
    options: OpenAiCompatGeneratorOptions,
    base_url: String,
    http: Arc<HostedHttp>,
}

/// A text generator over an `OpenAI`-compatible chat API: Python's
/// `OpenAICompatGenerator`.
///
/// Cloning it is cheap and shares the connections.
#[derive(Clone)]
pub struct OpenAiCompatGenerator {
    inner: Arc<Inner>,
}

impl fmt::Debug for OpenAiCompatGenerator {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_tuple("OpenAiCompatGenerator")
            .field(&self.inner.options)
            .finish()
    }
}

impl OpenAiCompatGenerator {
    /// Build the generator. Nothing is sent.
    ///
    /// # Errors
    ///
    /// [`GenAiError::Invalid`] for an empty `api_key`.
    pub fn new(mut options: OpenAiCompatGeneratorOptions) -> Result<Self, GenAiError> {
        if options.api_key.is_empty() {
            return Err(GenAiError::Invalid(
                "OpenAICompatGenerator requires an api_key; it was empty. Read it from \
                 settings/environment at construction time."
                    .to_owned(),
            ));
        }
        let http: HostedHttp = HostedHttp::new(Connection {
            provider: options.provider.clone(),
            api_key: options.api_key.clone(),
            http_client: options.http_client.take(),
            timeout: options.timeout,
            retry_policy: options.retry_policy.clone().unwrap_or_else(|| RetryPolicy {
                retry_on_read_timeout: false,
                ..RetryPolicy::default()
            }),
            extra_headers: std::mem::take(&mut options.extra_headers),
            own_headers: vec![(
                "Authorization".to_owned(),
                format!("Bearer {}", options.api_key),
            )],
        })?;
        Ok(Self {
            inner: Arc::new(Inner {
                base_url: options.base_url.trim_end_matches('/').to_owned(),
                options,
                http: Arc::new(http),
            }),
        })
    }

    /// The model id.
    #[must_use]
    pub fn model(&self) -> &str {
        &self.inner.options.model
    }

    /// The name in the errors.
    #[must_use]
    pub fn provider(&self) -> &str {
        &self.inner.options.provider
    }

    fn url(&self) -> String {
        format!("{}/chat/completions", self.inner.base_url)
    }

    fn body(
        &self,
        messages: &[ChatMessage],
        config: Option<&GenerationConfig>,
        overrides: Map<String, Value>,
        stream: bool,
    ) -> Result<Body, GenAiError> {
        let options: &OpenAiCompatGeneratorOptions = &self.inner.options;
        refuse_reserved(
            &RESERVED_BODY_KEYS,
            &overrides,
            "the messages and stream flag are set by the method you call.",
        )?;
        if !options.accepts_documents && carries_document(messages) {
            return Err(GenAiError::Invalid(format!(
                "provider {} documents no PDF input on its OpenAI-compatible chat endpoint, so \
                 the document_part was not sent. Check supports_documents(provider) at boot, or \
                 use a provider that accepts documents (anthropic, openai).",
                repr_str(&options.provider)
            )));
        }
        let mut params: Map<String, Value> =
            config.map(GenerationConfig::to_params).unwrap_or_default();
        params.extend(overrides);
        let greedy: bool = params.get("temperature").is_none_or(Value::is_null);
        let mut body: Body = options.extra_body.clone();
        body.insert("model".to_owned(), Value::from(options.model.as_str()));
        body.insert("messages".to_owned(), wire_messages(messages));
        body.insert("stream".to_owned(), Value::Bool(stream));
        for (name, value) in params {
            if value.is_null() || (name == "stop" && !is_truthy(&value)) {
                continue;
            }
            if HF_ONLY_PARAMS.contains(&name.as_str()) && !options.forward_params.contains(&name) {
                if name == "do_sample" && value == Value::Bool(false) && greedy {
                    body.insert("temperature".to_owned(), Value::from(0.0));
                }
                continue;
            }
            let name: String = if name == "max_new_tokens" {
                options.max_tokens_field.clone()
            } else {
                name
            };
            body.insert(name, value);
        }
        Ok(body)
    }

    fn structured_body<T: Schema>(
        &self,
        method: &str,
        messages: &[ChatMessage],
        config: Option<&GenerationConfig>,
        overrides: Map<String, Value>,
    ) -> Result<Body, GenAiError> {
        if overrides.contains_key("response_format") {
            return Err(GenAiError::Invalid(format!(
                "{method}() sets response_format from the schema argument; passing it as a \
                 keyword would replace it."
            )));
        }
        let schema: Value = T::model_json_schema();
        let (mut body, format): (Body, Value) = match self.inner.options.structured_output {
            StructuredOutputMode::JsonObject => {
                let mut turns: Vec<ChatMessage> = messages.to_vec();
                turns.push(ChatMessage::system(format!(
                    "Answer with a single JSON object that validates against this JSON schema, \
                     and nothing else:\n{}",
                    dumps_ascii(&schema, false)
                )));
                (
                    self.body(&turns, config, overrides, false)?,
                    json!({"type": "json_object"}),
                )
            }
            StructuredOutputMode::JsonSchema => {
                let name: String = T::schema_name()
                    .chars()
                    .take(SCHEMA_NAME_CHARS)
                    .map(|character| match character {
                        'a'..='z' | 'A'..='Z' | '0'..='9' | '_' | '-' => character,
                        _ => '_',
                    })
                    .collect();
                (
                    self.body(messages, config, overrides, false)?,
                    json!({"type": "json_schema", "json_schema": {"name": name, "schema": schema}}),
                )
            }
        };
        body.insert("response_format".to_owned(), format);
        Ok(body)
    }

    /// Send one call and record it as `op`. A refused argument never gets
    /// here, so it counts as no request.
    async fn post(
        &self,
        #[cfg_attr(
            not(feature = "prometheus"),
            expect(unused_variables, reason = "only a metric reads it")
        )]
        op: &'static str,
        body: Body,
    ) -> Result<Body, GenAiError> {
        #[cfg(feature = "prometheus")]
        if let Some(metrics) = &self.inner.options.metrics {
            let track: GenAiTrack<'_> = metrics.track(self.model(), op);
            return track
                .run(async {
                    let payload: Body = self.inner.http.post(&self.url(), body).await?;
                    if let Some(usage) = TokenUsage::from_payload(payload.get("usage")) {
                        track.set_usage(&usage);
                    }
                    Ok(payload)
                })
                .await;
        }
        self.inner.http.post(&self.url(), body).await
    }

    async fn measured(
        &self,
        op: &'static str,
        messages: &[ChatMessage],
        options: GenerationOptions,
    ) -> Result<(String, Option<TokenUsage>), GenAiError> {
        let body: Body = self.body(messages, options.config.as_ref(), options.overrides, false)?;
        let payload: Body = self.post(op, body).await?;
        Ok((
            content(&payload),
            TokenUsage::from_payload(payload.get("usage")),
        ))
    }

    /// The reply to `messages` and what it cost, `None` when the provider
    /// did not say.
    ///
    /// # Errors
    ///
    /// [`GenAiError::Hosted`] for an error of the provider,
    /// [`GenAiError::Failed`] for the network and [`GenAiError::Invalid`]
    /// for a parameter the call refuses.
    pub async fn chat_with_usage(
        &self,
        messages: &[ChatMessage],
        options: GenerationOptions,
    ) -> Result<(String, Option<TokenUsage>), GenAiError> {
        self.measured(CHAT_OP, messages, options).await
    }

    /// The completion of `prompt` and what it cost.
    ///
    /// # Errors
    ///
    /// The ones of [`chat_with_usage`](Self::chat_with_usage).
    pub async fn generate_with_usage(
        &self,
        prompt: &str,
        options: GenerateWithUsageOptions,
    ) -> Result<(String, Option<TokenUsage>), GenAiError> {
        let messages: Vec<ChatMessage> = prompt_messages(prompt, options.system.as_deref());
        self.measured(GENERATE_OP, &messages, options.generation)
            .await
    }
}

impl SupportsGenerate for OpenAiCompatGenerator {
    fn generate<'a>(
        &'a self,
        prompt: &'a str,
        options: GenerationOptions,
    ) -> GenAiFuture<'a, String> {
        Box::pin(async move {
            let options: GenerateWithUsageOptions = options.into();
            Ok(self.generate_with_usage(prompt, options).await?.0)
        })
    }
}

impl ChatBackend for OpenAiCompatGenerator {
    fn chat<'a>(
        &'a self,
        messages: &'a [ChatMessage],
        options: GenerationOptions,
    ) -> GenAiFuture<'a, String> {
        Box::pin(async move { Ok(self.chat_with_usage(messages, options).await?.0) })
    }

    fn tool_calling(&self) -> Option<&dyn ToolCallingBackend> {
        Some(self)
    }
}

impl ToolCallingBackend for OpenAiCompatGenerator {
    fn chat_with_tools<'a>(
        &'a self,
        messages: &'a [ChatMessage],
        tools: &'a [Value],
        options: GenerationOptions,
    ) -> GenAiFuture<'a, ChatMessage> {
        Box::pin(async move {
            let mut body: Body =
                self.body(messages, options.config.as_ref(), options.overrides, false)?;
            if !tools.is_empty() {
                body.insert("tools".to_owned(), Value::Array(tools.to_vec()));
            }
            Ok(assistant_turn(&self.post(CHAT_OP, body).await?))
        })
    }
}

impl TextBackend for OpenAiCompatGenerator {
    fn stream(&self, prompt: &str, options: GenerationOptions) -> GenAiStream<String> {
        self.stream_chat(&prompt_messages(prompt, None), options)
    }

    fn chat_streaming(&self) -> Option<&dyn ChatStreamingBackend> {
        Some(self)
    }

    fn tool_streaming(&self) -> Option<&dyn ToolStreamingBackend> {
        Some(self)
    }
}

impl ChatStreamingBackend for OpenAiCompatGenerator {
    fn stream_chat(
        &self,
        messages: &[ChatMessage],
        options: GenerationOptions,
    ) -> GenAiStream<String> {
        GenAiStream::new(EventStream::new(
            Arc::clone(&self.inner.http),
            self.url(),
            self.body(messages, options.config.as_ref(), options.overrides, true),
            TextReader {
                provider: self.provider().to_owned(),
            },
        ))
    }
}

impl ToolStreamingBackend for OpenAiCompatGenerator {
    fn stream_chat_with_tools(
        &self,
        messages: &[ChatMessage],
        tools: &[Value],
        options: GenerationOptions,
    ) -> GenAiStream<ChatStreamEvent> {
        let body: Result<Body, GenAiError> = self
            .body(messages, options.config.as_ref(), options.overrides, true)
            .map(|mut body| {
                if !tools.is_empty() {
                    body.insert("tools".to_owned(), Value::Array(tools.to_vec()));
                }
                body
            });
        GenAiStream::new(EventStream::new(
            Arc::clone(&self.inner.http),
            self.url(),
            body,
            ToolReader {
                provider: self.provider().to_owned(),
                calls: BTreeMap::new(),
            },
        ))
    }
}

impl StructuredTextBackend for OpenAiCompatGenerator {
    async fn chat_structured<T: Schema + Send>(
        &self,
        messages: &[ChatMessage],
        options: GenerationOptions,
    ) -> Result<T, GenAiError> {
        let body: Body = self.structured_body::<T>(
            "chat_structured",
            messages,
            options.config.as_ref(),
            options.overrides,
        )?;
        parse_structured(&content(&self.post(CHAT_OP, body).await?))
    }
}

impl StructuredCompletionBackend for OpenAiCompatGenerator {
    async fn complete_structured<T: Schema + Send>(
        &self,
        messages: &[ChatMessage],
        options: CompleteStructuredOptions,
    ) -> Result<StructuredCompletion<T>, GenAiError> {
        let mut overrides: Map<String, Value> = options.overrides;
        if let Some(max_tokens) = options.max_tokens {
            overrides.insert("max_new_tokens".to_owned(), Value::from(max_tokens));
        }
        let mut body: Body = self.structured_body::<T>(
            "complete_structured",
            messages,
            options.config.as_ref(),
            overrides,
        )?;
        if let (Some(effort), Some(field)) = (options.effort, &self.inner.options.effort_field) {
            let value: &str = self
                .inner
                .options
                .effort_values
                .get(&effort)
                .map_or(effort.as_str(), String::as_str);
            body.insert(field.clone(), Value::from(value));
        }
        let payload: Body = self.post(CHAT_OP, body).await?;
        let choice: Option<&Value> = first_choice(&payload);
        let provider_stop_reason: Option<String> = choice
            .and_then(|choice| choice.get("finish_reason"))
            .filter(|reason| !reason.is_null())
            .map(str_value);
        let refused: bool =
            !text_or_empty(choice.and_then(|choice| choice.pointer("/message/refusal"))).is_empty();
        let stop_reason: StopReason = if refused {
            StopReason::Refusal
        } else {
            super::normalized(&OPENAI_FINISH_REASONS, provider_stop_reason.as_deref())
        };
        Ok(build_structured_completion(
            content(&payload),
            BuildStructuredCompletionOptions {
                usage: TokenUsage::from_payload(payload.get("usage")),
                stop_reason,
                provider_stop_reason,
            },
        ))
    }
}
