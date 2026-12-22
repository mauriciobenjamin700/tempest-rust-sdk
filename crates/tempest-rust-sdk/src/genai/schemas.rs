//! The generation parameters: Python's `GenerationConfig`.

use serde::Serialize;
use serde_json::{Map, Value};

/// Typed generation parameters, the ones of Python's `GenerationConfig`.
///
/// Only the fields that are set travel. An unset one (`None`, or an empty
/// `stop`) falls through to the generator's own default, so a partial
/// config layers on top of it.
///
/// ```
/// use tempest_rust_sdk::Schema;
/// use tempest_rust_sdk::genai::GenerationConfig;
///
/// let config: GenerationConfig = GenerationConfig {
///     max_new_tokens: Some(512),
///     temperature: Some(0.2),
///     ..GenerationConfig::default()
/// };
/// assert_eq!(config.to_generate_kwargs().len(), 2);
///
/// let refused = GenerationConfig::model_validate(&serde_json::json!({"temperature": 3}));
/// assert!(refused.is_err());
/// ```
#[derive(Debug, Clone, Default, PartialEq, Serialize, crate::Schema)]
pub struct GenerationConfig {
    /// Maximum number of tokens to generate, above `0`.
    #[schema(
        gt = 0,
        title = "Max new tokens",
        description = "Maximum number of tokens to generate."
    )]
    pub max_new_tokens: Option<i64>,
    /// Sampling temperature, `0` to `2`; lower is more deterministic.
    #[schema(
        ge = 0,
        le = 2,
        title = "Temperature",
        description = "Sampling temperature; lower is more deterministic."
    )]
    pub temperature: Option<f64>,
    /// Nucleus sampling probability mass, `0` to `1`.
    #[schema(
        ge = 0,
        le = 1,
        title = "Top-p",
        description = "Nucleus sampling probability mass."
    )]
    pub top_p: Option<f64>,
    /// Top-k sampling cutoff; `0` disables it.
    #[schema(
        ge = 0,
        title = "Top-k",
        description = "Top-k sampling cutoff (0 disables)."
    )]
    pub top_k: Option<i64>,
    /// Penalty for repeated tokens, above `0`; `1` is none.
    #[schema(
        gt = 0,
        title = "Repetition penalty",
        description = "Penalty for repeated tokens (1.0 = no penalty)."
    )]
    pub repetition_penalty: Option<f64>,
    /// Sample, or decode greedily.
    #[schema(
        title = "Do sample",
        description = "Sample (True) or greedy-decode (False)."
    )]
    pub do_sample: Option<bool>,
    /// Seed of a reproducible sampling.
    #[schema(title = "Seed", description = "RNG seed for reproducible sampling.")]
    pub seed: Option<i64>,
    /// Strings that end the generation early.
    #[schema(
        default,
        title = "Stop strings",
        description = "Strings that end generation early."
    )]
    pub stop: Vec<String>,
}

impl GenerationConfig {
    /// The set fields by name, in declaration order.
    pub(super) fn to_params(&self) -> Map<String, Value> {
        let entries: [(&str, Option<Value>); 8] = [
            ("max_new_tokens", self.max_new_tokens.map(Value::from)),
            ("temperature", self.temperature.map(Value::from)),
            ("top_p", self.top_p.map(Value::from)),
            ("top_k", self.top_k.map(Value::from)),
            (
                "repetition_penalty",
                self.repetition_penalty.map(Value::from),
            ),
            ("do_sample", self.do_sample.map(Value::from)),
            ("seed", self.seed.map(Value::from)),
            (
                "stop",
                (!self.stop.is_empty()).then(|| Value::from(self.stop.clone())),
            ),
        ];
        entries
            .into_iter()
            .filter_map(|(name, value)| value.map(|value| (name.to_owned(), value)))
            .collect()
    }

    /// The set fields as generation keywords, without `seed` and `stop`,
    /// which a backend applies on its own.
    #[must_use]
    pub fn to_generate_kwargs(&self) -> Map<String, Value> {
        let mut params: Map<String, Value> = self.to_params();
        params.shift_remove("seed");
        params.shift_remove("stop");
        params
    }

    /// This config over `base`, field by field: a field set here wins, an
    /// unset one comes from `base`. Python's `_layer_config`.
    #[must_use]
    pub fn layered_over(&self, base: &Self) -> Self {
        Self {
            max_new_tokens: self.max_new_tokens.or(base.max_new_tokens),
            temperature: self.temperature.or(base.temperature),
            top_p: self.top_p.or(base.top_p),
            top_k: self.top_k.or(base.top_k),
            repetition_penalty: self.repetition_penalty.or(base.repetition_penalty),
            do_sample: self.do_sample.or(base.do_sample),
            seed: self.seed.or(base.seed),
            stop: if self.stop.is_empty() {
                base.stop.clone()
            } else {
                self.stop.clone()
            },
        }
    }
}
