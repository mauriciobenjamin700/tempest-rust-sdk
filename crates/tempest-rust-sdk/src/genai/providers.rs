//! Which hosted provider a model belongs to, and what each one accepts.

use std::fmt;

use serde::Serialize;
use serde_json::{Map, Value};

use super::error::GenAiError;
use crate::python::{repr_str, strip};
use crate::schemas::Loc;
use crate::schemas::input::{FromInput, InputErrors, JsonSchemaGenerator, literal};

/// The API root of Anthropic.
pub const DEFAULT_ANTHROPIC_URL: &str = "https://api.anthropic.com";
/// The Anthropic model called when none is named.
pub const DEFAULT_ANTHROPIC_MODEL: &str = "claude-opus-5-5";
/// The API root of `OpenAI`.
pub const DEFAULT_OPENAI_URL: &str = "https://api.openai.com/v1";
/// The API root of DeepSeek.
pub const DEFAULT_DEEPSEEK_URL: &str = "https://api.deepseek.com";
/// The DeepSeek model called when none is named.
pub const DEFAULT_DEEPSEEK_MODEL: &str = "deepseek-flash";
/// The API root of Gemini's `OpenAI`-compatible endpoint.
pub const DEFAULT_GOOGLE_OPENAI_URL: &str =
    "https://generativelanguage.googleapis.com/v1beta/openai";
/// The body field `OpenAI` reads the output budget from; it marks
/// `max_tokens` deprecated.
pub const OPENAI_MAX_TOKENS_FIELD: &str = "max_completion_tokens";

/// Effort values translated to Gemini's `reasoning_effort`: `xhigh` and
/// `max` have no Gemini spelling, so they ask for the highest one it has.
pub const GOOGLE_EFFORT_VALUES: [(&str, &str); 5] = [
    ("low", "low"),
    ("medium", "medium"),
    ("high", "high"),
    ("xhigh", "high"),
    ("max", "high"),
];

/// Every hosted provider.
pub const HOSTED_PROVIDERS: [HostedProvider; 4] = [
    HostedProvider::Anthropic,
    HostedProvider::Openai,
    HostedProvider::Google,
    HostedProvider::Deepseek,
];

/// The providers that read a [`document_part`](super::document_part).
pub const DOCUMENT_PROVIDERS: [HostedProvider; 2] =
    [HostedProvider::Anthropic, HostedProvider::Openai];

/// Model-id prefixes and the provider each belongs to, checked in order.
pub const MODEL_PREFIXES: [(&str, HostedProvider); 8] = [
    ("claude-", HostedProvider::Anthropic),
    ("gpt-", HostedProvider::Openai),
    ("chatgpt-", HostedProvider::Openai),
    ("o1", HostedProvider::Openai),
    ("o3", HostedProvider::Openai),
    ("o4", HostedProvider::Openai),
    ("gemini-", HostedProvider::Google),
    ("deepseek-", HostedProvider::Deepseek),
];

/// A hosted generation provider, the Python
/// `Literal["anthropic", "openai", "google", "deepseek"]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum HostedProvider {
    /// `anthropic`.
    Anthropic,
    /// `openai`.
    Openai,
    /// `google`.
    Google,
    /// `deepseek`.
    Deepseek,
}

impl HostedProvider {
    /// The provider's name, as configured.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Anthropic => "anthropic",
            Self::Openai => "openai",
            Self::Google => "google",
            Self::Deepseek => "deepseek",
        }
    }

    /// The provider named `name`, exactly.
    #[must_use]
    pub fn from_name(name: &str) -> Option<Self> {
        HOSTED_PROVIDERS
            .into_iter()
            .find(|provider| provider.as_str() == name)
    }
}

impl fmt::Display for HostedProvider {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

impl FromInput for HostedProvider {
    fn from_input(input: &Value, loc: &[Loc], errors: &mut InputErrors) -> Option<Self> {
        let choices: [(&str, Self); 4] =
            HOSTED_PROVIDERS.map(|provider| (provider.as_str(), provider));
        literal(input, &choices, loc, errors)
    }

    fn json_schema(_generator: &mut JsonSchemaGenerator) -> Map<String, Value> {
        Map::from_iter([
            (
                "enum".to_owned(),
                Value::from(HOSTED_PROVIDERS.map(Self::as_str).to_vec()),
            ),
            ("type".to_owned(), Value::from("string")),
        ])
    }

    fn json_default(&self) -> Option<Value> {
        Some(Value::from(self.as_str()))
    }
}

/// The provider of a model id, by its prefix.
///
/// ```
/// use tempest_rust_sdk::genai::{HostedProvider, resolve_provider};
///
/// assert_eq!(resolve_provider("gemini-pro").unwrap(), HostedProvider::Google);
/// assert!(resolve_provider("llama-4").is_err());
/// ```
///
/// # Errors
///
/// [`GenAiError::Invalid`] for an id no provider claims.
pub fn resolve_provider(model: &str) -> Result<HostedProvider, GenAiError> {
    let normalized: String = strip(model).to_lowercase();
    MODEL_PREFIXES
        .iter()
        .find(|(prefix, _)| normalized.starts_with(prefix))
        .map(|(_, provider)| *provider)
        .ok_or_else(|| {
            GenAiError::Invalid(format!(
                "cannot tell the provider of model {} from its id; pass provider= explicitly \
                 (anthropic, openai, google, deepseek).",
                repr_str(model)
            ))
        })
}

/// Whether the provider named `provider` reads a
/// [`document_part`](super::document_part). An unknown name does not.
#[must_use]
pub fn supports_documents(provider: &str) -> bool {
    HostedProvider::from_name(provider)
        .is_some_and(|provider| DOCUMENT_PROVIDERS.contains(&provider))
}
