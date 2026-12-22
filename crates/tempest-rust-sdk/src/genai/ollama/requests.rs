//! The requests of the generator and their cache keys.

use std::sync::{Arc, OnceLock};

use serde_json::Value;

use super::daemon::Daemon;
use super::params::{read_think, read_truncate};
use super::truncation::requested_window;
use super::{Body, ThinkLevel};
use crate::genai::{
    CachedGenerateOptions, ChatMessage, GenAiError, GenAiSpan, GenerationCache, GenerationConfig,
    GenerationOptions, TokenUsage, ToolArguments, ToolCall, cached_generate,
};
#[cfg(feature = "prometheus")]
use crate::genai::{GenAiMetrics, GenAiTrack};
use crate::python::{dumps_ascii, is_truthy, sort_keys, str_value};

/// The names of the generation parameters that Ollama spells its own way.
const OLLAMA_OPTIONS: [(&str, &str); 2] = [
    ("max_new_tokens", "num_predict"),
    ("repetition_penalty", "repeat_penalty"),
];

/// A generator: the daemon and the defaults of every call.
pub(super) struct Engine {
    pub(super) daemon: Daemon,
    pub(super) config: Option<GenerationConfig>,
    pub(super) options: Body,
    pub(super) think: Option<ThinkLevel>,
    pub(super) truncate: Option<bool>,
    pub(super) generation_cache: Option<Arc<dyn GenerationCache>>,
    pub(super) loaded_num_ctx: OnceLock<u64>,
    #[cfg(feature = "prometheus")]
    pub(super) metrics: Option<GenAiMetrics>,
}

/// The parameters of one call over the generator's defaults.
pub(super) struct Call {
    config: Option<GenerationConfig>,
    overrides: Body,
    pub(super) think: Option<ThinkLevel>,
    truncate: Option<bool>,
    images: Vec<Value>,
}

/// The kinds of request.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Endpoint {
    /// `/api/generate`: one prompt.
    Generate,
    /// `/api/chat`: a conversation.
    Chat,
}

impl Endpoint {
    pub(super) const fn path(self) -> &'static str {
        match self {
            Self::Generate => "/api/generate",
            Self::Chat => "/api/chat",
        }
    }

    const fn operation(self) -> &'static str {
        match self {
            Self::Generate => "generate",
            Self::Chat => "chat",
        }
    }

    /// The text of a reply, or of a line of a stream. The reasoning
    /// (`thinking`) is not part of it.
    pub(super) fn text(self, reply: &Body) -> String {
        let text: Option<&Value> = match self {
            Self::Generate => reply.get("response"),
            Self::Chat => reply
                .get("message")
                .and_then(|message| message.get("content")),
        };
        text.filter(|text| is_truthy(text))
            .map(str_value)
            .unwrap_or_default()
    }
}

/// The parameters as Ollama's `options`. `null` takes one out, and
/// `do_sample: false` is a temperature of `0` when none is given.
fn build_options(config: Option<&GenerationConfig>, overrides: &Body) -> Body {
    let mut merged: Body = config.map(GenerationConfig::to_params).unwrap_or_default();
    merged.extend(overrides.clone());
    let sampled_at: bool = merged.contains_key("temperature");
    let mut options: Body = Body::new();
    for (name, value) in merged {
        if value.is_null() {
            continue;
        }
        if name == "do_sample" {
            if value == false && !sampled_at {
                options.insert("temperature".to_owned(), Value::from(0.0));
            }
            continue;
        }
        let name: String = OLLAMA_OPTIONS
            .iter()
            .find(|(known, _)| *known == name)
            .map_or(name, |(_, option)| (*option).to_owned());
        options.insert(name, value);
    }
    options
}

/// The turns as the daemon reads them: the arguments of a tool call go as
/// an object, also when another provider wrote them as JSON text.
fn wire_messages(messages: &[ChatMessage]) -> Value {
    let call = |call: &ToolCall| -> Value {
        let ToolArguments::Text(text) = &call.arguments else {
            return call.to_value();
        };
        match serde_json::from_str(text) {
            Ok(arguments @ Value::Object(_)) => call.with_arguments(arguments),
            _ => call.to_value(),
        }
    };
    messages
        .iter()
        .map(|message| Value::Object(message.to_object(call)))
        .collect()
}

/// What the daemon counted, when it counted both sides.
fn usage(reply: &Body) -> Option<TokenUsage> {
    let input_tokens: u64 = reply.get("prompt_eval_count")?.as_u64()?;
    let output_tokens: u64 = reply.get("eval_count")?.as_u64()?;
    Some(TokenUsage {
        input_tokens,
        output_tokens,
        total_tokens: input_tokens.saturating_add(output_tokens),
        ..TokenUsage::default()
    })
}

impl Engine {
    /// The parameters of a call. `think`, `truncate` and `images` leave the
    /// overrides: the daemon reads them at the top of the body and ignores
    /// them among the options.
    pub(super) fn call(&self, options: GenerationOptions) -> Result<Call, GenAiError> {
        let mut overrides: Body = options.overrides;
        let mut take = |name: &str| overrides.shift_remove(name).unwrap_or(Value::Null);
        let think: Option<ThinkLevel> = read_think(&take("think"))?;
        let truncate: Option<bool> = read_truncate(&take("truncate"))?;
        let images: Vec<Value> = match take("images") {
            Value::Null => Vec::new(),
            Value::Array(images) if images.iter().all(Value::is_string) => images,
            _ => {
                return Err(GenAiError::Invalid(
                    "images must be a list of base64 strings".to_owned(),
                ));
            }
        };
        let config: Option<GenerationConfig> = match (&self.config, options.config) {
            (Some(base), Some(config)) => Some(config.layered_over(base)),
            (base, config) => config.or_else(|| base.clone()),
        };
        Ok(Call {
            config,
            overrides,
            think: think.or(self.think),
            truncate: truncate.or(self.truncate),
            images,
        })
    }

    /// [`call`](Self::call) for a request that has no place for images.
    pub(super) fn call_without_images(
        &self,
        options: GenerationOptions,
    ) -> Result<Call, GenAiError> {
        let call: Call = self.call(options)?;
        if call.images.is_empty() {
            return Ok(call);
        }
        Err(GenAiError::Invalid(
            "images are read by generate() alone; a conversation carries them in the message"
                .to_owned(),
        ))
    }

    /// [`call_without_images`](Self::call_without_images) for a structured
    /// reply.
    pub(super) fn structured_call(
        &self,
        options: GenerationOptions,
        method: &str,
    ) -> Result<Call, GenAiError> {
        if options.overrides.contains_key("format") {
            return Err(GenAiError::Invalid(format!(
                "{method}() sets `format` from the schema argument; passing format= would be \
                 routed into `options` and ignored by the daemon."
            )));
        }
        self.call_without_images(options)
    }

    /// Everything that changes the text, the defaults included: two
    /// generators must not answer from each other's completions.
    fn key_params(&self, call: &Call) -> Body {
        let mut params: Body = Body::new();
        if !self.options.is_empty() {
            params.insert("options".to_owned(), Value::Object(self.options.clone()));
        }
        if let Some(config) = &call.config {
            params.extend(config.to_params());
        }
        params.extend(call.overrides.clone());
        if !call.images.is_empty() {
            params.insert("images".to_owned(), Value::Array(call.images.clone()));
        }
        if let Some(think) = call.think {
            params.insert("think".to_owned(), Value::from(think));
        }
        if let Some(truncate) = call.truncate {
            params.insert("truncate".to_owned(), Value::Bool(truncate));
        }
        params
    }

    fn payload(&self, subject: (&str, Value), stream: bool) -> Body {
        Body::from_iter([
            ("model".to_owned(), Value::from(self.daemon.model.as_str())),
            (subject.0.to_owned(), subject.1),
            ("stream".to_owned(), Value::Bool(stream)),
        ])
    }

    fn apply_call(&self, payload: &mut Body, call: &Call) {
        let mut options: Body = self.options.clone();
        options.extend(build_options(call.config.as_ref(), &call.overrides));
        if !options.is_empty() {
            payload.insert("options".to_owned(), Value::Object(options));
        }
        self.daemon.apply_keep_alive(payload);
        if let Some(think) = call.think {
            payload.insert("think".to_owned(), Value::from(think));
        }
        if let Some(truncate) = call.truncate {
            payload.insert("truncate".to_owned(), Value::Bool(truncate));
        }
    }

    /// The body of `/api/generate`.
    pub(super) fn generate_payload(&self, prompt: &str, call: &Call, stream: bool) -> Body {
        let mut payload: Body = self.payload(("prompt", Value::from(prompt)), stream);
        self.apply_call(&mut payload, call);
        if !call.images.is_empty() {
            payload.insert("images".to_owned(), Value::Array(call.images.clone()));
        }
        payload
    }

    /// The body of `/api/chat`, with one more field (`tools`, `format`)
    /// when the call has one.
    pub(super) fn chat_payload(
        &self,
        messages: &[ChatMessage],
        call: &Call,
        stream: bool,
        field: Option<(&str, Value)>,
    ) -> Body {
        let mut payload: Body = self.payload(("messages", wire_messages(messages)), stream);
        if let Some((name, value)) = field {
            payload.insert(name.to_owned(), value);
        }
        self.apply_call(&mut payload, call);
        payload
    }

    /// Send a request that is not streamed, and record it.
    pub(super) async fn send(&self, endpoint: Endpoint, payload: Body) -> Result<Body, GenAiError> {
        #[cfg(feature = "prometheus")]
        if let Some(metrics) = &self.metrics {
            let track: GenAiTrack<'_> =
                metrics.track(self.daemon.model.as_str(), endpoint.operation());
            return track
                .run(async {
                    let reply: Body = self.exchange(endpoint, payload).await?;
                    track.set_tokens(
                        reply.get("prompt_eval_count").and_then(Value::as_u64),
                        reply.get("eval_count").and_then(Value::as_u64),
                    );
                    Ok(reply)
                })
                .await;
        }
        self.exchange(endpoint, payload).await
    }

    async fn exchange(&self, endpoint: Endpoint, payload: Body) -> Result<Body, GenAiError> {
        let window: Option<u64> = requested_window(&payload);
        let reply: Body = self.daemon.post(endpoint.path(), payload).await?;
        self.warn_if_truncated(window, &reply).await;
        Ok(reply)
    }

    /// The text of a reply, from the cache when the call repeats itself.
    /// `prompt` is what the key is made of.
    pub(super) async fn text(
        &self,
        endpoint: Endpoint,
        prompt: &str,
        call: &Call,
        payload: Body,
    ) -> Result<String, GenAiError> {
        let operation: &str = endpoint.operation();
        cached_generate(
            self.generation_cache.as_deref(),
            &self.daemon.model,
            prompt,
            &self.key_params(call),
            || async move {
                let span: GenAiSpan = GenAiSpan::new(operation, self.daemon.model.as_str());
                span.run(async {
                    let reply: Body = self.send(endpoint, payload).await?;
                    if let Some(usage) = usage(&reply) {
                        span.set_usage(&usage);
                    }
                    Ok(endpoint.text(&reply))
                })
                .await
            },
            CachedGenerateOptions {
                operation: operation.to_owned(),
                ..CachedGenerateOptions::default()
            },
        )
        .await
    }
}

/// The turns as text, for the cache key: the one Python writes.
pub(super) fn messages_key(messages: &[ChatMessage]) -> String {
    dumps_ascii(&sort_keys(&wire_messages(messages)), false)
}
