//! Anthropic's Messages API.

use std::fmt;
use std::num::NonZeroU32;
use std::sync::Arc;

use serde_json::{Map, Value, json};

use super::anthropic_wire::{
    AnthropicReader, anthropic_usage, arguments, to_anthropic_messages, to_anthropic_tools,
};
use super::http::{Body, Connection, EventStream, HostedHttp};
use super::openai_wire::text_or_empty;
use super::{GenerateWithUsageOptions, normalized, prompt_messages, refuse_reserved};
use crate::genai::{
    BuildStructuredCompletionOptions, ChatBackend, ChatMessage, ChatStreamingBackend,
    CompleteStructuredOptions, DEFAULT_ANTHROPIC_MODEL, DEFAULT_ANTHROPIC_URL, GenAiError,
    GenAiFuture, GenAiSpan, GenAiStream, GenerationConfig, GenerationOptions, StopReason,
    StructuredCompletion, StructuredCompletionBackend, StructuredTextBackend, SupportsGenerate,
    TextBackend, TokenUsage, ToolArguments, ToolCall, ToolCallingBackend,
    build_structured_completion, parse_structured, strict_json_schema,
};
use crate::http_client::HttpClient;
use crate::python::{is_truthy, str_value};
use crate::retry::RetryPolicy;
use crate::schemas::input::Schema;

/// The name of the provider in the errors.
pub const ANTHROPIC_PROVIDER: &str = "anthropic";

/// The `anthropic-version` header.
pub const ANTHROPIC_VERSION: &str = "2023-06-01";

/// The output budget of a call that does not set one: the API requires it.
pub const DEFAULT_ANTHROPIC_MAX_TOKENS: u32 = 16_000;

/// `stop_reason` of the Messages API, normalized. Anything else is
/// [`StopReason::Other`].
pub const ANTHROPIC_STOP_REASONS: [(&str, StopReason); 5] = [
    ("end_turn", StopReason::End),
    ("stop_sequence", StopReason::End),
    ("max_tokens", StopReason::MaxTokens),
    ("refusal", StopReason::Refusal),
    ("tool_use", StopReason::ToolUse),
];

/// The statuses repeated by default: the usual ones and `529`, overloaded.
const RETRY_STATUSES: [u16; 6] = [429, 500, 502, 503, 504, 529];

/// Parameters the API does not have.
const DROPPED_PARAMS: [&str; 3] = ["do_sample", "repetition_penalty", "seed"];

const RESERVED_BODY_KEYS: [&str; 5] = ["messages", "model", "stream", "system", "tools"];

/// The arguments of [`AnthropicGenerator`].
#[derive(Clone)]
pub struct AnthropicGeneratorOptions {
    /// The model id. Default [`DEFAULT_ANTHROPIC_MODEL`].
    pub model: String,
    /// The key, sent as `x-api-key`.
    pub api_key: String,
    /// The API root. Default [`DEFAULT_ANTHROPIC_URL`].
    pub base_url: String,
    /// Seconds each read may take. Default `120`.
    pub timeout: f64,
    /// Output budget. Default [`DEFAULT_ANTHROPIC_MAX_TOKENS`].
    pub max_tokens: NonZeroU32,
    /// Parameters of every call, under the ones of the call.
    pub config: Option<GenerationConfig>,
    /// Fields on every body, under the ones of the call.
    pub extra_body: Map<String, Value>,
    /// Headers on every request, under the key and the version.
    pub extra_headers: Vec<(String, String)>,
    /// The API version. Default [`ANTHROPIC_VERSION`].
    pub anthropic_version: String,
    /// A client of yours; `timeout` and `retry_policy` are then its own.
    pub http_client: Option<HttpClient>,
    /// The retries. Default: `429`, `500`, `502`, `503`, `504` and `529`,
    /// without repeating a read that timed out, since the generation was
    /// billed.
    pub retry_policy: Option<RetryPolicy>,
}

impl AnthropicGeneratorOptions {
    /// The defaults, for [`DEFAULT_ANTHROPIC_MODEL`].
    #[must_use]
    pub fn new(api_key: impl Into<String>) -> Self {
        Self {
            model: DEFAULT_ANTHROPIC_MODEL.to_owned(),
            api_key: api_key.into(),
            base_url: DEFAULT_ANTHROPIC_URL.to_owned(),
            timeout: 120.0,
            max_tokens: NonZeroU32::MIN.saturating_add(DEFAULT_ANTHROPIC_MAX_TOKENS - 1),
            config: None,
            extra_body: Map::new(),
            extra_headers: Vec::new(),
            anthropic_version: ANTHROPIC_VERSION.to_owned(),
            http_client: None,
            retry_policy: None,
        }
    }
}

impl fmt::Debug for AnthropicGeneratorOptions {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("AnthropicGeneratorOptions")
            .field("model", &self.model)
            .field("api_key", &"***")
            .field("base_url", &self.base_url)
            .field("timeout", &self.timeout)
            .field("max_tokens", &self.max_tokens)
            .field("config", &self.config)
            .field("anthropic_version", &self.anthropic_version)
            .finish_non_exhaustive()
    }
}

struct Inner {
    options: AnthropicGeneratorOptions,
    url: String,
    http: Arc<HostedHttp>,
}

/// A text generator over Anthropic's Messages API: Python's
/// `AnthropicGenerator`.
///
/// It takes the same messages, parts and tools as the other backends and
/// translates them. Cloning it is cheap and shares the connections.
#[derive(Clone)]
pub struct AnthropicGenerator {
    inner: Arc<Inner>,
}

impl fmt::Debug for AnthropicGenerator {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_tuple("AnthropicGenerator")
            .field(&self.inner.options)
            .finish()
    }
}

/// The text blocks of a reply, joined.
fn reply_text(payload: &Body) -> String {
    blocks(payload, "text")
        .map(|block| text_or_empty(block.get("text")))
        .collect()
}

/// The blocks of a reply of one type.
fn blocks<'a>(payload: &'a Body, kind: &'static str) -> impl Iterator<Item = &'a Value> {
    payload
        .get("content")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(move |block| block.get("type").is_some_and(|value| value == kind))
}

impl AnthropicGenerator {
    /// Build the generator. Nothing is sent.
    ///
    /// # Errors
    ///
    /// [`GenAiError::Invalid`] for an empty `api_key`.
    pub fn new(mut options: AnthropicGeneratorOptions) -> Result<Self, GenAiError> {
        if options.api_key.is_empty() {
            return Err(GenAiError::Invalid(
                "AnthropicGenerator requires an api_key; it was empty. Read it from \
                 settings/environment at construction time."
                    .to_owned(),
            ));
        }
        let http: HostedHttp = HostedHttp::new(Connection {
            provider: ANTHROPIC_PROVIDER.to_owned(),
            api_key: options.api_key.clone(),
            http_client: options.http_client.take(),
            timeout: options.timeout,
            retry_policy: options.retry_policy.clone().unwrap_or_else(|| RetryPolicy {
                retry_on_read_timeout: false,
                retry_statuses: RETRY_STATUSES.into(),
                ..RetryPolicy::default()
            }),
            extra_headers: std::mem::take(&mut options.extra_headers),
            own_headers: vec![
                ("x-api-key".to_owned(), options.api_key.clone()),
                (
                    "anthropic-version".to_owned(),
                    options.anthropic_version.clone(),
                ),
            ],
        })?;
        Ok(Self {
            inner: Arc::new(Inner {
                url: format!("{}/v1/messages", options.base_url.trim_end_matches('/')),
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

    /// The URL of the Messages API.
    #[must_use]
    pub fn url(&self) -> &str {
        &self.inner.url
    }

    fn body(
        &self,
        messages: &[ChatMessage],
        config: Option<GenerationConfig>,
        overrides: Map<String, Value>,
        stream: bool,
    ) -> Result<Body, GenAiError> {
        let options: &AnthropicGeneratorOptions = &self.inner.options;
        refuse_reserved(
            &RESERVED_BODY_KEYS,
            &overrides,
            "the conversation, system prompt, tools and stream flag are set by the method you \
             call.",
        )?;
        let layered: Option<GenerationConfig> = match (&options.config, config) {
            (Some(base), Some(call)) => Some(call.layered_over(base)),
            (base, call) => call.or_else(|| base.clone()),
        };
        let mut params: Map<String, Value> = layered
            .as_ref()
            .map(GenerationConfig::to_params)
            .unwrap_or_default();
        params.extend(overrides);
        let (system, turns) = to_anthropic_messages(messages)?;
        let mut body: Body = options.extra_body.clone();
        body.insert("model".to_owned(), Value::from(options.model.as_str()));
        body.insert("messages".to_owned(), Value::Array(turns));
        body.insert(
            "max_tokens".to_owned(),
            Value::from(options.max_tokens.get()),
        );
        if let Some(system) = system {
            body.insert("system".to_owned(), Value::from(system));
        }
        if stream {
            body.insert("stream".to_owned(), Value::Bool(true));
        }
        for (name, value) in params {
            if value.is_null()
                || DROPPED_PARAMS.contains(&name.as_str())
                || (name == "stop" && !is_truthy(&value))
            {
                continue;
            }
            let name: String = match name.as_str() {
                "max_new_tokens" => "max_tokens".to_owned(),
                "stop" => "stop_sequences".to_owned(),
                _ => name,
            };
            body.insert(name, value);
        }
        Ok(body)
    }

    /// The body of a structured call, `effort` next to the schema in
    /// `output_config`.
    fn structured_body<T: Schema>(
        &self,
        messages: &[ChatMessage],
        options: &CompleteStructuredOptions,
        conflict: &str,
    ) -> Result<Body, GenAiError> {
        if options.overrides.contains_key("output_config") {
            return Err(GenAiError::Invalid(conflict.to_owned()));
        }
        let mut body: Body = self.body(
            messages,
            options.config.clone(),
            options.overrides.clone(),
            false,
        )?;
        let mut output_config: Map<String, Value> = match body.get("output_config") {
            Some(Value::Object(output_config)) => output_config.clone(),
            _ => Map::new(),
        };
        output_config.insert(
            "format".to_owned(),
            json!({
                "type": "json_schema",
                "schema": strict_json_schema(&T::model_json_schema()),
            }),
        );
        if let Some(effort) = options.effort {
            output_config.insert("effort".to_owned(), Value::from(effort.as_str()));
        }
        body.insert("output_config".to_owned(), Value::Object(output_config));
        Ok(body)
    }

    /// Send `body` inside the span of the call.
    async fn send(&self, body: Body) -> Result<(Body, Option<TokenUsage>), GenAiError> {
        let span: GenAiSpan = GenAiSpan::new("chat", self.model());
        span.run(async {
            let payload: Body = self.inner.http.post(&self.inner.url, body).await?;
            let usage: Option<TokenUsage> = anthropic_usage(payload.get("usage"));
            if let Some(usage) = &usage {
                span.set_usage(usage);
            }
            Ok((payload, usage))
        })
        .await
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
        let body: Body = self.body(messages, options.config, options.overrides, false)?;
        let (payload, usage): (Body, Option<TokenUsage>) = self.send(body).await?;
        Ok((reply_text(&payload), usage))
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
        self.chat_with_usage(&messages, options.generation).await
    }
}

impl SupportsGenerate for AnthropicGenerator {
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

impl ChatBackend for AnthropicGenerator {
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

impl ToolCallingBackend for AnthropicGenerator {
    fn chat_with_tools<'a>(
        &'a self,
        messages: &'a [ChatMessage],
        tools: &'a [Value],
        options: GenerationOptions,
    ) -> GenAiFuture<'a, ChatMessage> {
        Box::pin(async move {
            let mut body: Body = self.body(messages, options.config, options.overrides, false)?;
            if !tools.is_empty() {
                body.insert("tools".to_owned(), Value::Array(to_anthropic_tools(tools)));
            }
            let (payload, _) = self.send(body).await?;
            let mut turn: ChatMessage = ChatMessage::assistant(reply_text(&payload));
            turn.tool_calls = blocks(&payload, "tool_use")
                .map(|block| ToolCall {
                    id: Some(text_or_empty(block.get("id"))),
                    kind: Some("function".to_owned()),
                    name: text_or_empty(block.get("name")),
                    arguments: ToolArguments::Object(match block.get("input") {
                        Some(Value::Object(input)) => input.clone(),
                        Some(Value::String(text)) => arguments(&ToolArguments::Text(text.clone())),
                        _ => Map::new(),
                    }),
                    extra: Map::new(),
                })
                .collect();
            Ok(turn)
        })
    }
}

impl TextBackend for AnthropicGenerator {
    fn stream(&self, prompt: &str, options: GenerationOptions) -> GenAiStream<String> {
        self.stream_chat(&prompt_messages(prompt, None), options)
    }

    fn chat_streaming(&self) -> Option<&dyn ChatStreamingBackend> {
        Some(self)
    }
}

impl ChatStreamingBackend for AnthropicGenerator {
    fn stream_chat(
        &self,
        messages: &[ChatMessage],
        options: GenerationOptions,
    ) -> GenAiStream<String> {
        GenAiStream::new(EventStream::new(
            Arc::clone(&self.inner.http),
            self.inner.url.clone(),
            self.body(messages, options.config, options.overrides, true),
            AnthropicReader,
        ))
    }
}

impl StructuredTextBackend for AnthropicGenerator {
    async fn chat_structured<T: Schema + Send>(
        &self,
        messages: &[ChatMessage],
        options: GenerationOptions,
    ) -> Result<T, GenAiError> {
        let options: CompleteStructuredOptions = CompleteStructuredOptions {
            config: options.config,
            overrides: options.overrides,
            ..CompleteStructuredOptions::default()
        };
        let body: Body = self.structured_body::<T>(
            messages,
            &options,
            "chat_structured() sets output_config.format from the schema argument; set other \
             output_config fields through extra_body.",
        )?;
        let (payload, _) = self.send(body).await?;
        parse_structured(&reply_text(&payload))
    }
}

impl StructuredCompletionBackend for AnthropicGenerator {
    async fn complete_structured<T: Schema + Send>(
        &self,
        messages: &[ChatMessage],
        options: CompleteStructuredOptions,
    ) -> Result<StructuredCompletion<T>, GenAiError> {
        let mut body: Body = self.structured_body::<T>(
            messages,
            &options,
            "complete_structured() sets output_config from the schema and effort arguments; set \
             other output_config fields through extra_body.",
        )?;
        if let Some(max_tokens) = options.max_tokens {
            body.insert("max_tokens".to_owned(), Value::from(max_tokens));
        }
        if options.cache_system
            && let Some(system) = body.get_mut("system")
            && system.is_string()
        {
            *system = json!([{
                "type": "text",
                "text": system.take(),
                "cache_control": {"type": "ephemeral"},
            }]);
        }
        let (payload, usage): (Body, Option<TokenUsage>) = self.send(body).await?;
        let provider_stop_reason: Option<String> = payload
            .get("stop_reason")
            .filter(|reason| !reason.is_null())
            .map(str_value);
        Ok(build_structured_completion(
            reply_text(&payload),
            BuildStructuredCompletionOptions {
                usage,
                stop_reason: normalized(&ANTHROPIC_STOP_REASONS, provider_stop_reason.as_deref()),
                provider_stop_reason,
            },
        ))
    }
}
