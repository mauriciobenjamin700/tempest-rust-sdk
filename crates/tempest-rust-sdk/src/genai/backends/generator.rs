//! The generator of a model id, whichever provider serves it.

use std::fmt;

use serde_json::Value;

use super::{
    AnthropicGenerator, AnthropicGeneratorOptions, GenerateWithUsageOptions, OpenAiCompatGenerator,
    OpenAiCompatGeneratorOptions, StructuredOutputMode,
};
use crate::genai::{
    ChatBackend, ChatMessage, ChatStreamingBackend, CompleteStructuredOptions,
    DEFAULT_ANTHROPIC_URL, DEFAULT_DEEPSEEK_URL, DEFAULT_GOOGLE_OPENAI_URL, DEFAULT_OPENAI_URL,
    Effort, GOOGLE_EFFORT_VALUES, GenAiError, GenAiFuture, GenAiStream, GenerationOptions,
    HostedProvider, OPENAI_MAX_TOKENS_FIELD, StructuredCompletion, StructuredCompletionBackend,
    StructuredTextBackend, SupportsGenerate, TextBackend, TokenUsage, ToolCallingBackend,
    ToolStreamingBackend, resolve_provider, supports_documents,
};
use crate::http_client::HttpClient;
use crate::retry::RetryPolicy;
use crate::schemas::input::Schema;

/// The arguments of [`hosted_generator`].
#[derive(Clone)]
pub struct HostedGeneratorOptions {
    /// The model id.
    pub model: String,
    /// The provider's key.
    pub api_key: String,
    /// The provider; `None` reads it off the model id.
    pub provider: Option<HostedProvider>,
    /// The API root; `None` or empty is the provider's own.
    pub base_url: Option<String>,
    /// Seconds each read may take. Default `120`.
    pub timeout: f64,
    /// The retries; `None` is the generator's own default.
    pub retry_policy: Option<RetryPolicy>,
    /// A client of yours; `timeout` and `retry_policy` are then its own.
    pub http_client: Option<HttpClient>,
}

impl HostedGeneratorOptions {
    /// The defaults for `model`.
    #[must_use]
    pub fn new(model: impl Into<String>, api_key: impl Into<String>) -> Self {
        Self {
            model: model.into(),
            api_key: api_key.into(),
            provider: None,
            base_url: None,
            timeout: 120.0,
            retry_policy: None,
            http_client: None,
        }
    }
}

impl fmt::Debug for HostedGeneratorOptions {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("HostedGeneratorOptions")
            .field("model", &self.model)
            .field("api_key", &"***")
            .field("provider", &self.provider)
            .field("base_url", &self.base_url)
            .field("timeout", &self.timeout)
            .finish_non_exhaustive()
    }
}

/// The generator of one provider: what [`hosted_generator`] returns.
///
/// It implements every trait its generator does, so a service changes
/// provider by changing the model id.
#[derive(Debug, Clone)]
pub enum HostedGenerator {
    /// Anthropic.
    Anthropic(AnthropicGenerator),
    /// `OpenAI`, Gemini or DeepSeek.
    OpenAiCompat(OpenAiCompatGenerator),
}

/// The effort whose name is `name`.
pub(super) fn effort_named(name: &str) -> Option<Effort> {
    [
        Effort::Low,
        Effort::Medium,
        Effort::High,
        Effort::Xhigh,
        Effort::Max,
    ]
    .into_iter()
    .find(|effort| effort.as_str() == name)
}

/// The generator that serves a model, set up for its provider.
///
/// ```
/// use tempest_rust_sdk::genai::{
///     GenAiError, HostedGenerator, HostedGeneratorOptions, hosted_generator,
/// };
///
/// let generator: HostedGenerator =
///     hosted_generator(HostedGeneratorOptions::new("claude-opus-5-5", "key"))?;
/// assert!(matches!(generator, HostedGenerator::Anthropic(_)));
/// # Ok::<(), GenAiError>(())
/// ```
///
/// # Errors
///
/// [`GenAiError::Invalid`] for an empty key, or for a model id no provider
/// claims when `provider` is `None`.
pub fn hosted_generator(options: HostedGeneratorOptions) -> Result<HostedGenerator, GenAiError> {
    let HostedGeneratorOptions {
        model,
        api_key,
        provider,
        base_url,
        timeout,
        retry_policy,
        http_client,
    } = options;
    let provider: HostedProvider = match provider {
        Some(provider) => provider,
        None => resolve_provider(&model)?,
    };
    let root: &str = match provider {
        HostedProvider::Anthropic => DEFAULT_ANTHROPIC_URL,
        HostedProvider::Openai => DEFAULT_OPENAI_URL,
        HostedProvider::Google => DEFAULT_GOOGLE_OPENAI_URL,
        HostedProvider::Deepseek => DEFAULT_DEEPSEEK_URL,
    };
    let base_url: String = base_url
        .filter(|url| !url.is_empty())
        .unwrap_or_else(|| root.to_owned());
    if provider == HostedProvider::Anthropic {
        return AnthropicGenerator::new(AnthropicGeneratorOptions {
            model,
            base_url,
            timeout,
            http_client,
            retry_policy,
            ..AnthropicGeneratorOptions::new(api_key)
        })
        .map(HostedGenerator::Anthropic);
    }
    let mut compatible: OpenAiCompatGeneratorOptions = OpenAiCompatGeneratorOptions {
        base_url,
        timeout,
        http_client,
        retry_policy,
        provider: provider.as_str().to_owned(),
        accepts_documents: supports_documents(provider.as_str()),
        ..OpenAiCompatGeneratorOptions::new(model, api_key)
    };
    match provider {
        HostedProvider::Openai => {
            OPENAI_MAX_TOKENS_FIELD.clone_into(&mut compatible.max_tokens_field);
        }
        HostedProvider::Google => {
            compatible.effort_values = GOOGLE_EFFORT_VALUES
                .into_iter()
                .filter_map(|(name, value)| Some((effort_named(name)?, value.to_owned())))
                .collect();
        }
        HostedProvider::Deepseek => {
            compatible.structured_output = StructuredOutputMode::JsonObject;
            compatible.effort_field = None;
        }
        HostedProvider::Anthropic => {}
    }
    OpenAiCompatGenerator::new(compatible).map(HostedGenerator::OpenAiCompat)
}

impl HostedGenerator {
    fn backend(&self) -> &dyn TextBackend {
        match self {
            Self::Anthropic(generator) => generator,
            Self::OpenAiCompat(generator) => generator,
        }
    }

    /// The reply to `messages` and what it cost.
    ///
    /// # Errors
    ///
    /// The ones of [`AnthropicGenerator::chat_with_usage`].
    pub async fn chat_with_usage(
        &self,
        messages: &[ChatMessage],
        options: GenerationOptions,
    ) -> Result<(String, Option<TokenUsage>), GenAiError> {
        match self {
            Self::Anthropic(generator) => generator.chat_with_usage(messages, options).await,
            Self::OpenAiCompat(generator) => generator.chat_with_usage(messages, options).await,
        }
    }

    /// The completion of `prompt` and what it cost.
    ///
    /// # Errors
    ///
    /// The ones of [`AnthropicGenerator::chat_with_usage`].
    pub async fn generate_with_usage(
        &self,
        prompt: &str,
        options: GenerateWithUsageOptions,
    ) -> Result<(String, Option<TokenUsage>), GenAiError> {
        match self {
            Self::Anthropic(generator) => generator.generate_with_usage(prompt, options).await,
            Self::OpenAiCompat(generator) => generator.generate_with_usage(prompt, options).await,
        }
    }
}

impl SupportsGenerate for HostedGenerator {
    fn generate<'a>(
        &'a self,
        prompt: &'a str,
        options: GenerationOptions,
    ) -> GenAiFuture<'a, String> {
        self.backend().generate(prompt, options)
    }
}

impl ChatBackend for HostedGenerator {
    fn chat<'a>(
        &'a self,
        messages: &'a [ChatMessage],
        options: GenerationOptions,
    ) -> GenAiFuture<'a, String> {
        self.backend().chat(messages, options)
    }

    fn tool_calling(&self) -> Option<&dyn ToolCallingBackend> {
        Some(self)
    }
}

impl ToolCallingBackend for HostedGenerator {
    fn chat_with_tools<'a>(
        &'a self,
        messages: &'a [ChatMessage],
        tools: &'a [Value],
        options: GenerationOptions,
    ) -> GenAiFuture<'a, ChatMessage> {
        match self {
            Self::Anthropic(generator) => generator.chat_with_tools(messages, tools, options),
            Self::OpenAiCompat(generator) => generator.chat_with_tools(messages, tools, options),
        }
    }
}

impl TextBackend for HostedGenerator {
    fn stream(&self, prompt: &str, options: GenerationOptions) -> GenAiStream<String> {
        self.backend().stream(prompt, options)
    }

    fn chat_streaming(&self) -> Option<&dyn ChatStreamingBackend> {
        self.backend().chat_streaming()
    }

    fn tool_streaming(&self) -> Option<&dyn ToolStreamingBackend> {
        self.backend().tool_streaming()
    }
}

impl StructuredTextBackend for HostedGenerator {
    async fn chat_structured<T: Schema + Send>(
        &self,
        messages: &[ChatMessage],
        options: GenerationOptions,
    ) -> Result<T, GenAiError> {
        match self {
            Self::Anthropic(generator) => generator.chat_structured(messages, options).await,
            Self::OpenAiCompat(generator) => generator.chat_structured(messages, options).await,
        }
    }
}

impl StructuredCompletionBackend for HostedGenerator {
    async fn complete_structured<T: Schema + Send>(
        &self,
        messages: &[ChatMessage],
        options: CompleteStructuredOptions,
    ) -> Result<StructuredCompletion<T>, GenAiError> {
        match self {
            Self::Anthropic(generator) => generator.complete_structured(messages, options).await,
            Self::OpenAiCompat(generator) => generator.complete_structured(messages, options).await,
        }
    }
}
