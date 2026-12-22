//! The hosted providers over HTTP, behind `genai-hosted`.

mod anthropic;
mod anthropic_wire;
mod generator;
mod http;
mod openai_compat;
mod openai_embedder;
mod openai_speech;
mod openai_wire;
#[cfg(feature = "settings")]
mod settings;

use serde_json::{Map, Value};

use super::completion::StopReason;
use super::error::GenAiError;
use super::message::ChatMessage;
use super::protocols::GenerationOptions;
use super::schemas::GenerationConfig;
use crate::python::repr_str;

pub use anthropic::{
    ANTHROPIC_PROVIDER, ANTHROPIC_STOP_REASONS, ANTHROPIC_VERSION, AnthropicGenerator,
    AnthropicGeneratorOptions, DEFAULT_ANTHROPIC_MAX_TOKENS,
};
pub use anthropic_wire::{
    anthropic_usage, to_anthropic_document, to_anthropic_image, to_anthropic_messages,
    to_anthropic_tools,
};
pub use generator::{HostedGenerator, HostedGeneratorOptions, hosted_generator};
pub use openai_compat::{
    OPENAI_FINISH_REASONS, OpenAiCompatGenerator, OpenAiCompatGeneratorOptions,
    StructuredOutputMode,
};
pub use openai_embedder::{OpenAiCompatEmbedder, OpenAiCompatEmbedderOptions};
pub use openai_speech::{
    DEFAULT_SPEECH_MODEL, OpenAiCompatSpeech, OpenAiCompatSpeechOptions, OpenAiSynthesizeOptions,
    OpenAiTranscribeOptions, SPEECH_RESPONSE_FORMAT, STREAM_FORMAT, STREAM_RESPONSE_FORMAT,
    TRANSCRIPTION_RESPONSE_FORMAT,
};

/// The keyword arguments of a generator's `generate_with_usage`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct GenerateWithUsageOptions {
    /// A `system` turn before the prompt.
    pub system: Option<String>,
    /// The parameters of the generation.
    pub generation: GenerationOptions,
}

impl From<GenerationOptions> for GenerateWithUsageOptions {
    fn from(generation: GenerationOptions) -> Self {
        Self {
            system: None,
            generation,
        }
    }
}

impl From<GenerationConfig> for GenerateWithUsageOptions {
    fn from(config: GenerationConfig) -> Self {
        GenerationOptions::from(config).into()
    }
}

/// A prompt as a conversation.
fn prompt_messages(prompt: &str, system: Option<&str>) -> Vec<ChatMessage> {
    system
        .filter(|system| !system.is_empty())
        .map(ChatMessage::system)
        .into_iter()
        .chain([ChatMessage::user(prompt)])
        .collect()
}

/// Refuse an override of a field the method owns. `reserved` is sorted, as
/// Python lists the names.
fn refuse_reserved(
    reserved: &[&str],
    overrides: &Map<String, Value>,
    owner: &str,
) -> Result<(), GenAiError> {
    let named: Vec<String> = reserved
        .iter()
        .filter(|name| overrides.contains_key(**name))
        .map(|name| repr_str(name))
        .collect();
    if named.is_empty() {
        return Ok(());
    }
    Err(GenAiError::Invalid(format!(
        "[{}] cannot be passed as a generation keyword; the model is fixed at construction and \
         {owner}",
        named.join(", ")
    )))
}

/// A provider's stop reason, normalized.
fn normalized(table: &[(&str, StopReason)], reason: Option<&str>) -> StopReason {
    table
        .iter()
        .find(|(name, _)| Some(*name) == reason)
        .map_or(StopReason::Other, |(_, stop)| *stop)
}
