//! What both RAG contract tests share: fixture access and the embedders of
//! `scripts/python_genai_rag_fixtures.py`.

#![allow(dead_code)]

use std::sync::{Arc, Mutex, PoisonError};

use serde::Serialize;
use serde_json::{Value, json};
use tempest_rust_sdk::Schema;
use tempest_rust_sdk::genai::rag::Chunk;
use tempest_rust_sdk::genai::{GenAiFuture, SupportsEmbed};

pub fn list(value: &Value) -> &Vec<Value> {
    value.as_array().expect("array")
}

pub fn text(value: &Value) -> &str {
    value.as_str().expect("string")
}

pub fn size(value: &Value) -> usize {
    usize::try_from(value.as_u64().expect("integer")).expect("usize")
}

pub fn size_or(kwargs: &Value, name: &str, default: usize) -> usize {
    kwargs.get(name).map_or(default, size)
}

pub fn float(value: &Value) -> f64 {
    value.as_f64().expect("number")
}

pub fn dump(value: &impl Serialize) -> Value {
    serde_json::to_value(value).expect("serializes")
}

pub fn chunks(value: &Value) -> Vec<Chunk> {
    list(value)
        .iter()
        .map(|chunk| Chunk::model_validate(chunk).expect("chunk"))
        .collect()
}

/// A small count as a float.
pub fn number(count: usize) -> f64 {
    u32::try_from(count).expect("a small count").into()
}

/// Python's `_count`: the letter counts of a text, plus a tenth of its
/// length.
pub fn count(text: &str) -> Vec<f64> {
    let lower: String = text.to_lowercase();
    "aeiourstlmn"
        .chars()
        .map(|letter| number(lower.matches(letter).count()))
        .chain([number(text.chars().count()) / 10.0])
        .collect()
}

/// Python's `CountingEmbedder` and, with `roles`, its `RoleEmbedder`.
#[derive(Default)]
pub struct CountingEmbedder {
    pub roles: bool,
    calls: Mutex<Vec<Value>>,
}

impl CountingEmbedder {
    pub fn new(roles: bool) -> Arc<Self> {
        Arc::new(Self {
            roles,
            calls: Mutex::default(),
        })
    }

    pub fn calls(&self) -> Value {
        Value::Array(
            self.calls
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone(),
        )
    }

    fn answer<'a>(
        &'a self,
        method: &str,
        prefix: &str,
        texts: &[String],
    ) -> GenAiFuture<'a, Vec<Vec<f64>>> {
        let method: &str = if self.roles { method } else { "embed" };
        self.calls
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(json!([method, texts]));
        let prefix: &str = if self.roles { prefix } else { "" };
        let vectors: Vec<Vec<f64>> = texts
            .iter()
            .map(|text| count(&format!("{prefix}{text}")))
            .collect();
        Box::pin(async move { Ok(vectors) })
    }
}

impl SupportsEmbed for CountingEmbedder {
    fn embed<'a>(
        &'a self,
        texts: &'a [String],
        batch_size: Option<usize>,
    ) -> GenAiFuture<'a, Vec<Vec<f64>>> {
        assert_eq!(batch_size, None);
        self.answer("embed", "", texts)
    }

    fn embed_query<'a>(
        &'a self,
        texts: &'a [String],
        batch_size: Option<usize>,
    ) -> GenAiFuture<'a, Vec<Vec<f64>>> {
        assert_eq!(batch_size, None);
        self.answer("embed_query", "nnn ", texts)
    }

    fn embed_passages<'a>(
        &'a self,
        texts: &'a [String],
        batch_size: Option<usize>,
    ) -> GenAiFuture<'a, Vec<Vec<f64>>> {
        assert_eq!(batch_size, None);
        self.answer("embed_passages", "", texts)
    }
}
