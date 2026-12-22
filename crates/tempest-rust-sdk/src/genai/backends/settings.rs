//! From `HostedGenAiSettings` to the options of a backend.

use super::generator::effort_named;
use super::{
    AnthropicGeneratorOptions, HostedGeneratorOptions, OpenAiCompatGeneratorOptions,
    OpenAiCompatSpeechOptions, StructuredOutputMode,
};
use crate::settings::{
    AnthropicKwargs, DeepSeekKwargs, GeminiKwargs, HostedGenAiKwargs, OpenAiKwargs,
    OpenAiSpeechKwargs,
};

fn mode(name: &str) -> StructuredOutputMode {
    if name == "json_object" {
        StructuredOutputMode::JsonObject
    } else {
        StructuredOutputMode::JsonSchema
    }
}

impl From<AnthropicKwargs> for AnthropicGeneratorOptions {
    fn from(kwargs: AnthropicKwargs) -> Self {
        Self {
            model: kwargs.model,
            base_url: kwargs.base_url,
            ..Self::new(kwargs.api_key)
        }
    }
}

impl From<OpenAiKwargs> for OpenAiCompatGeneratorOptions {
    fn from(kwargs: OpenAiKwargs) -> Self {
        Self {
            base_url: kwargs.base_url,
            provider: kwargs.provider,
            max_tokens_field: kwargs.max_tokens_field,
            structured_output: mode(&kwargs.structured_output),
            ..Self::new(kwargs.model, kwargs.api_key)
        }
    }
}

impl From<OpenAiSpeechKwargs> for OpenAiCompatSpeechOptions {
    fn from(kwargs: OpenAiSpeechKwargs) -> Self {
        Self {
            base_url: kwargs.base_url,
            provider: kwargs.provider,
            ..Self::new(kwargs.model, kwargs.api_key)
        }
    }
}

impl From<DeepSeekKwargs> for OpenAiCompatGeneratorOptions {
    fn from(kwargs: DeepSeekKwargs) -> Self {
        Self {
            base_url: kwargs.base_url,
            provider: kwargs.provider,
            structured_output: mode(&kwargs.structured_output),
            effort_field: kwargs.effort_field,
            accepts_documents: kwargs.accepts_documents,
            ..Self::new(kwargs.model, kwargs.api_key)
        }
    }
}

impl From<GeminiKwargs> for OpenAiCompatGeneratorOptions {
    fn from(kwargs: GeminiKwargs) -> Self {
        Self {
            base_url: kwargs.base_url,
            provider: kwargs.provider,
            structured_output: mode(&kwargs.structured_output),
            effort_values: kwargs
                .effort_values
                .into_iter()
                .filter_map(|(name, value)| Some((effort_named(&name)?, value)))
                .collect(),
            accepts_documents: kwargs.accepts_documents,
            ..Self::new(kwargs.model, kwargs.api_key)
        }
    }
}

impl From<HostedGenAiKwargs> for HostedGeneratorOptions {
    fn from(kwargs: HostedGenAiKwargs) -> Self {
        Self {
            provider: Some(kwargs.provider),
            base_url: Some(kwargs.base_url),
            ..Self::new(kwargs.model, kwargs.api_key)
        }
    }
}
