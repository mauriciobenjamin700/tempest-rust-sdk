//! The parameters of a call that are Ollama's own.

use serde_json::Value;

use crate::genai::{GenAiError, GenerationConfig, GenerationOptions};
use crate::python::repr_value;

/// The `think` field: reasoning on or off, or how much of it.
///
/// The levels are for the models that have them (`gpt-oss`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ThinkLevel {
    /// `true`.
    On,
    /// `false`.
    Off,
    /// `"low"`.
    Low,
    /// `"medium"`.
    Medium,
    /// `"high"`.
    High,
}

impl From<bool> for ThinkLevel {
    fn from(think: bool) -> Self {
        if think { Self::On } else { Self::Off }
    }
}

impl From<ThinkLevel> for Value {
    fn from(think: ThinkLevel) -> Self {
        match think {
            ThinkLevel::On => Self::Bool(true),
            ThinkLevel::Off => Self::Bool(false),
            ThinkLevel::Low => Self::from("low"),
            ThinkLevel::Medium => Self::from("medium"),
            ThinkLevel::High => Self::from("high"),
        }
    }
}

/// Read an override called `think`; `null` is not set.
pub(super) fn read_think(value: &Value) -> Result<Option<ThinkLevel>, GenAiError> {
    match value {
        Value::Null => return Ok(None),
        Value::Bool(think) => return Ok(Some(ThinkLevel::from(*think))),
        Value::String(level) => {
            for think in [ThinkLevel::Low, ThinkLevel::Medium, ThinkLevel::High] {
                if Value::from(think) == level.as_str() {
                    return Ok(Some(think));
                }
            }
        }
        _ => {}
    }
    Err(GenAiError::Invalid(format!(
        "think must be None, a bool or one of ['high', 'low', 'medium'], got {}",
        repr_value(value)
    )))
}

/// Read an override called `truncate`; `null` is not set.
pub(super) fn read_truncate(value: &Value) -> Result<Option<bool>, GenAiError> {
    match value {
        Value::Null => Ok(None),
        Value::Bool(truncate) => Ok(Some(*truncate)),
        other => Err(GenAiError::Invalid(format!(
            "truncate must be None or a bool, got {}",
            repr_value(other)
        ))),
    }
}

/// How long the daemon keeps the model in memory after a call.
#[derive(Debug, Clone, PartialEq)]
pub enum KeepAlive {
    /// A duration as the daemon writes it: `"5m"`, `"24h"`.
    Duration(String),
    /// Seconds. `0` unloads the model at once, a negative number never
    /// does.
    Seconds(f64),
}

impl From<&str> for KeepAlive {
    fn from(duration: &str) -> Self {
        Self::Duration(duration.to_owned())
    }
}

impl From<f64> for KeepAlive {
    fn from(seconds: f64) -> Self {
        Self::Seconds(seconds)
    }
}

/// Seconds past this are written as a float: `2^53`.
const WHOLE_SECONDS: f64 = 9_007_199_254_740_992.0;

impl From<&KeepAlive> for Value {
    fn from(keep_alive: &KeepAlive) -> Self {
        match keep_alive {
            KeepAlive::Duration(duration) => Self::from(duration.as_str()),
            KeepAlive::Seconds(seconds)
                if seconds.fract() == 0.0 && seconds.abs() < WHOLE_SECONDS =>
            {
                #[expect(clippy::cast_possible_truncation, reason = "whole and below 2^53")]
                Self::from(*seconds as i64)
            }
            KeepAlive::Seconds(seconds) => Self::from(*seconds),
        }
    }
}

/// The parameters of one call: Python's `think=`, `truncate=` and
/// `images=`, next to the ones of every backend.
///
/// It turns into [`GenerationOptions`], so it goes through the traits, a
/// `dyn` backend included.
///
/// ```
/// use tempest_rust_sdk::genai::GenerationOptions;
/// use tempest_rust_sdk::genai::ollama::{OllamaCallOptions, ThinkLevel};
///
/// let options: GenerationOptions = OllamaCallOptions {
///     think: Some(ThinkLevel::High),
///     ..OllamaCallOptions::default()
/// }
/// .into();
/// assert_eq!(options.overrides["think"], "high");
/// ```
#[derive(Debug, Clone, Default, PartialEq)]
pub struct OllamaCallOptions {
    /// The parameters of the generation.
    pub generation: GenerationOptions,
    /// Reasoning; `None` is the generator's default.
    pub think: Option<ThinkLevel>,
    /// `false` refuses a prompt longer than the window instead of cutting
    /// it; `None` is the generator's default.
    pub truncate: Option<bool>,
    /// Base64 images, for
    /// [`generate`](crate::genai::SupportsGenerate::generate) alone: a
    /// conversation carries them in the turn, under `images` in
    /// [`ChatMessage::extra`](crate::genai::ChatMessage::extra).
    pub images: Vec<String>,
}

impl From<GenerationConfig> for OllamaCallOptions {
    fn from(config: GenerationConfig) -> Self {
        Self {
            generation: config.into(),
            ..Self::default()
        }
    }
}

impl From<OllamaCallOptions> for GenerationOptions {
    fn from(options: OllamaCallOptions) -> Self {
        let mut generation: Self = options.generation;
        let given: [(&str, Option<Value>); 3] = [
            ("think", options.think.map(Value::from)),
            ("truncate", options.truncate.map(Value::from)),
            (
                "images",
                (!options.images.is_empty()).then(|| Value::from(options.images)),
            ),
        ];
        for (name, value) in given {
            if let Some(value) = value {
                generation.overrides.insert(name.to_owned(), value);
            }
        }
        generation
    }
}
