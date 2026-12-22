//! `HostedGenAISettings`: keys, endpoints and models of the hosted
//! generation providers.

use std::fmt;

use indexmap::IndexMap;
use serde_json::Value;

use crate::genai::{
    DEFAULT_ANTHROPIC_MODEL, DEFAULT_ANTHROPIC_URL, DEFAULT_DEEPSEEK_MODEL, DEFAULT_DEEPSEEK_URL,
    DEFAULT_GOOGLE_OPENAI_URL, DEFAULT_OPENAI_URL, OPENAI_MAX_TOKENS_FIELD, resolve_provider,
};
pub use crate::genai::{GOOGLE_EFFORT_VALUES, HostedProvider};
use crate::python::{repr_str, strip};
use crate::settings::{
    AnthropicKwargs, DeepSeekKwargs, GeminiKwargs, HostedGenAiKwargs, OpenAiKwargs,
    OpenAiSpeechKwargs, SecretStr, Settings, SettingsField,
};

impl SettingsField for HostedProvider {}

/// Why a hosted provider's options cannot be built: the Python
/// `ValueError` of the `*_kwargs()` methods.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostedGenAiError(pub String);

impl fmt::Display for HostedGenAiError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for HostedGenAiError {}

/// [`resolve_provider`], its message in this module's error.
fn provider_of(model: &str) -> Result<HostedProvider, HostedGenAiError> {
    resolve_provider(model).map_err(|error| HostedGenAiError(error.to_string()))
}

/// Keys, endpoints and models of the hosted providers: the Python
/// `HostedGenAISettings`. Each field reads the variable of the same name in
/// upper case.
///
/// With `GENAI_PROVIDER` set, every model goes to that provider, with
/// `GENAI_API_KEY` / `GENAI_BASE_URL` falling back to the provider's own
/// fields; in `ENV=production` it needs a key in one of them.
#[derive(Debug, Clone, PartialEq, Eq, Settings)]
#[settings(production_violations = Self::provider_without_key)]
pub struct HostedGenAiSettings {
    /// `GENAI_PROVIDER`: the one provider every model goes to; empty or
    /// unset resolves the provider from each model id. Default: `None`.
    #[settings(before = Self::blank_provider_is_unset)]
    pub genai_provider: Option<HostedProvider>,
    /// `GENAI_API_KEY`: key for `GENAI_PROVIDER`. Default: `""`.
    #[settings(default)]
    pub genai_api_key: SecretStr,
    /// `GENAI_BASE_URL`: API root for `GENAI_PROVIDER`. Default: `""`.
    #[settings(default)]
    pub genai_base_url: String,
    /// `ANTHROPIC_API_KEY`. Default: `""`.
    #[settings(default)]
    pub anthropic_api_key: SecretStr,
    /// `ANTHROPIC_BASE_URL`. Default: `https://api.anthropic.com`.
    #[settings(default = DEFAULT_ANTHROPIC_URL)]
    pub anthropic_base_url: String,
    /// `ANTHROPIC_MODEL`. Default: `claude-opus-5-5`.
    #[settings(default = DEFAULT_ANTHROPIC_MODEL)]
    pub anthropic_model: String,
    /// `OPENAI_API_KEY`. Default: `""`.
    #[settings(default)]
    pub openai_api_key: SecretStr,
    /// `OPENAI_BASE_URL`. Default: `https://api.openai.com/v1`.
    #[settings(default = DEFAULT_OPENAI_URL)]
    pub openai_base_url: String,
    /// `OPENAI_MODEL`: required by
    /// [`openai_kwargs`](Self::openai_kwargs). Default: `""`.
    #[settings(default)]
    pub openai_model: String,
    /// `OPENAI_STT_MODEL`: required by
    /// [`openai_speech_kwargs`](Self::openai_speech_kwargs). Default: `""`.
    #[settings(default)]
    pub openai_stt_model: String,
    /// `DEEPSEEK_API_KEY`. Default: `""`.
    #[settings(default)]
    pub deepseek_api_key: SecretStr,
    /// `DEEPSEEK_BASE_URL`. Default: `https://api.deepseek.com`.
    #[settings(default = DEFAULT_DEEPSEEK_URL)]
    pub deepseek_base_url: String,
    /// `DEEPSEEK_MODEL`. Default: `deepseek-flash`.
    #[settings(default = DEFAULT_DEEPSEEK_MODEL)]
    pub deepseek_model: String,
    /// `GOOGLE_API_KEY`. Default: `""`.
    #[settings(default)]
    pub google_api_key: SecretStr,
    /// `GOOGLE_BASE_URL`: Gemini's OpenAI-compatible root. Default:
    /// `https://generativelanguage.googleapis.com/v1beta/openai`.
    #[settings(default = DEFAULT_GOOGLE_OPENAI_URL)]
    pub google_base_url: String,
    /// `GOOGLE_MODEL`: required by
    /// [`gemini_kwargs`](Self::gemini_kwargs). Default: `""`.
    #[settings(default)]
    pub google_model: String,
}

impl HostedGenAiSettings {
    /// Read an empty or blank `GENAI_PROVIDER` as unset, and strip the rest.
    fn blank_provider_is_unset(value: &Value) -> Value {
        match value {
            Value::String(text) if strip(text).is_empty() => Value::Null,
            Value::String(text) => Value::from(strip(text)),
            other => other.clone(),
        }
    }

    /// The provider's own key and API root.
    fn provider_credentials(&self, provider: HostedProvider) -> (&str, &str) {
        match provider {
            HostedProvider::Anthropic => (
                self.anthropic_api_key.get_secret_value(),
                &self.anthropic_base_url,
            ),
            HostedProvider::Openai => (
                self.openai_api_key.get_secret_value(),
                &self.openai_base_url,
            ),
            HostedProvider::Google => (
                self.google_api_key.get_secret_value(),
                &self.google_base_url,
            ),
            HostedProvider::Deepseek => (
                self.deepseek_api_key.get_secret_value(),
                &self.deepseek_base_url,
            ),
        }
    }

    /// The key `GENAI_PROVIDER` will be called with: `GENAI_API_KEY`, or
    /// the provider's own when empty; `""` without a provider.
    #[must_use]
    pub fn genai_effective_api_key(&self) -> &str {
        let Some(provider) = self.genai_provider else {
            return "";
        };
        let key: &str = self.genai_api_key.get_secret_value();
        if key.is_empty() {
            self.provider_credentials(provider).0
        } else {
            key
        }
    }

    /// Refuse a chosen provider with no key to call it.
    fn provider_without_key(&self, mut violations: Vec<String>) -> Vec<String> {
        if let Some(provider) = self.genai_provider
            && self.genai_effective_api_key().is_empty()
        {
            violations.push(format!(
                "GENAI_API_KEY: empty with GENAI_PROVIDER={provider} (and {}_API_KEY empty too)",
                provider.as_str().to_uppercase()
            ));
        }
        violations
    }

    /// The Anthropic generator's options.
    #[must_use]
    pub fn anthropic_kwargs(&self) -> AnthropicKwargs {
        AnthropicKwargs {
            model: self.anthropic_model.clone(),
            api_key: self.anthropic_api_key.get_secret_value().to_owned(),
            base_url: self.anthropic_base_url.clone(),
        }
    }

    /// The OpenAI generator's options: `max_completion_tokens` and
    /// `json_schema`.
    ///
    /// # Errors
    ///
    /// When `OPENAI_MODEL` is empty.
    pub fn openai_kwargs(&self) -> Result<OpenAiKwargs, HostedGenAiError> {
        if self.openai_model.is_empty() {
            return Err(HostedGenAiError(
                "OPENAI_MODEL is empty; set it to the OpenAI model id to call.".to_owned(),
            ));
        }
        Ok(OpenAiKwargs {
            model: self.openai_model.clone(),
            api_key: self.openai_api_key.get_secret_value().to_owned(),
            base_url: self.openai_base_url.clone(),
            provider: "openai".to_owned(),
            max_tokens_field: OPENAI_MAX_TOKENS_FIELD.to_owned(),
            structured_output: "json_schema".to_owned(),
        })
    }

    /// The OpenAI transcriber's options: the key and root of
    /// [`openai_kwargs`](Self::openai_kwargs), with `OPENAI_STT_MODEL`.
    ///
    /// # Errors
    ///
    /// When `OPENAI_STT_MODEL` is empty.
    pub fn openai_speech_kwargs(&self) -> Result<OpenAiSpeechKwargs, HostedGenAiError> {
        if self.openai_stt_model.is_empty() {
            return Err(HostedGenAiError(
                "OPENAI_STT_MODEL is empty; set it to the transcription model id the server \
                 serves."
                    .to_owned(),
            ));
        }
        Ok(OpenAiSpeechKwargs {
            model: self.openai_stt_model.clone(),
            api_key: self.openai_api_key.get_secret_value().to_owned(),
            base_url: self.openai_base_url.clone(),
            provider: "openai".to_owned(),
        })
    }

    /// The DeepSeek generator's options: `json_object`, no effort field, no
    /// documents.
    #[must_use]
    pub fn deepseek_kwargs(&self) -> DeepSeekKwargs {
        DeepSeekKwargs {
            model: self.deepseek_model.clone(),
            api_key: self.deepseek_api_key.get_secret_value().to_owned(),
            base_url: self.deepseek_base_url.clone(),
            provider: "deepseek".to_owned(),
            structured_output: "json_object".to_owned(),
            effort_field: None,
            accepts_documents: false,
        }
    }

    /// The Gemini generator's options: `json_schema`,
    /// [`GOOGLE_EFFORT_VALUES`], no documents.
    ///
    /// # Errors
    ///
    /// When `GOOGLE_MODEL` is empty.
    pub fn gemini_kwargs(&self) -> Result<GeminiKwargs, HostedGenAiError> {
        if self.google_model.is_empty() {
            return Err(HostedGenAiError(
                "GOOGLE_MODEL is empty; set it to the Gemini model id to call.".to_owned(),
            ));
        }
        let effort_values: IndexMap<String, String> = GOOGLE_EFFORT_VALUES
            .iter()
            .map(|(effort, value)| ((*effort).to_owned(), (*value).to_owned()))
            .collect();
        Ok(GeminiKwargs {
            model: self.google_model.clone(),
            api_key: self.google_api_key.get_secret_value().to_owned(),
            base_url: self.google_base_url.clone(),
            provider: "google".to_owned(),
            structured_output: "json_schema".to_owned(),
            effort_values,
            accepts_documents: false,
        })
    }

    /// `hosted_generator`'s options for `model`.
    ///
    /// Without `GENAI_PROVIDER`, the provider is `provider` or, when `None`
    /// or empty, the one the model id names. With it, that provider takes
    /// every model, and a `provider` or a model id that names another one
    /// is refused instead of switching silently.
    ///
    /// # Errors
    ///
    /// When the provider cannot be resolved, is unknown, or disagrees with
    /// `GENAI_PROVIDER`.
    pub fn hosted_kwargs(
        &self,
        model: &str,
        provider: Option<&str>,
    ) -> Result<HostedGenAiKwargs, HostedGenAiError> {
        if let Some(chosen) = self.genai_provider {
            if let Some(provider) = provider
                && provider != chosen.as_str()
            {
                return Err(HostedGenAiError(format!(
                    "provider={} disagrees with GENAI_PROVIDER={}; one service calls one hosted \
                     provider.",
                    repr_str(provider),
                    repr_str(chosen.as_str())
                )));
            }
            if let Ok(inferred) = resolve_provider(model)
                && inferred != chosen
            {
                return Err(HostedGenAiError(format!(
                    "model {} belongs to {} but GENAI_PROVIDER={}; set a {chosen} model id or \
                     change GENAI_PROVIDER.",
                    repr_str(model),
                    repr_str(inferred.as_str()),
                    repr_str(chosen.as_str())
                )));
            }
            let (own_key, own_url) = self.provider_credentials(chosen);
            let override_key: &str = self.genai_api_key.get_secret_value();
            let api_key: &str = if override_key.is_empty() {
                own_key
            } else {
                override_key
            };
            let base_url: &str = if self.genai_base_url.is_empty() {
                own_url
            } else {
                &self.genai_base_url
            };
            return Ok(HostedGenAiKwargs {
                model: model.to_owned(),
                api_key: api_key.to_owned(),
                base_url: base_url.to_owned(),
                provider: chosen,
            });
        }
        let resolved: HostedProvider = match provider.filter(|provider| !provider.is_empty()) {
            Some(name) => HostedProvider::from_name(name).ok_or_else(|| {
                HostedGenAiError(format!(
                    "unknown hosted provider {}; expected one of ['anthropic', 'deepseek', \
                     'google', 'openai'].",
                    repr_str(name)
                ))
            })?,
            None => provider_of(model)?,
        };
        let (api_key, base_url) = self.provider_credentials(resolved);
        Ok(HostedGenAiKwargs {
            model: model.to_owned(),
            api_key: api_key.to_owned(),
            base_url: base_url.to_owned(),
            provider: resolved,
        })
    }
}
