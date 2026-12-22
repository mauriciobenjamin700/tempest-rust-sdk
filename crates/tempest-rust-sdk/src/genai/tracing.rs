//! One OpenTelemetry span per generation: Python's `genai_span`.

use std::fmt;
use std::future::Future;
use std::sync::{Mutex, PoisonError};

use serde_json::Value;

use super::tokens::TokenUsage;

/// The instrumentation scope of the spans.
#[cfg(feature = "otel")]
const GENAI_TRACER: &str = "tempest.genai";

/// An attribute value with the type the JSON one has; `None` for `null`.
#[cfg(feature = "otel")]
fn otel_value(value: &Value) -> Option<opentelemetry::Value> {
    Some(match value {
        Value::Null => return None,
        Value::Bool(flag) => (*flag).into(),
        Value::Number(number) => match (number.as_i64(), number.as_f64()) {
            (Some(integer), _) => integer.into(),
            (None, Some(float)) => float.into(),
            (None, None) => number.to_string().into(),
        },
        Value::String(text) => text.clone().into(),
        Value::Array(_) | Value::Object(_) => value.to_string().into(),
    })
}

/// One span following OpenTelemetry's conventions for generative AI, named
/// `"{operation} {model}"`.
///
/// It goes to the global tracer provider (the `otel` feature); without the
/// feature or a provider it costs nothing. The prompt and the reply are
/// never attributes of it.
///
/// ```
/// use std::convert::Infallible;
///
/// use tempest_rust_sdk::genai::{GenAiSpan, TokenUsage};
///
/// # #[tokio::main(flavor = "current_thread")]
/// # async fn main() {
/// let span: GenAiSpan = GenAiSpan::new("chat", "my-model");
/// let reply: Result<&str, Infallible> = span
///     .run(async {
///         span.set_usage(&TokenUsage { input_tokens: 12, output_tokens: 3, ..TokenUsage::default() });
///         Ok("hi")
///     })
///     .await;
/// assert_eq!(reply, Ok("hi"));
/// # }
/// ```
#[derive(Debug)]
#[cfg_attr(
    not(feature = "otel"),
    expect(dead_code, reason = "only a recorded span reads them")
)]
pub struct GenAiSpan {
    operation: String,
    model: String,
    attributes: Vec<(String, Value)>,
    tokens: Mutex<(Option<u64>, Option<u64>)>,
}

impl GenAiSpan {
    /// A span for `operation` (`generate`, `chat`, `embed`, `retrieve`) on
    /// `model`. It starts with [`run`](Self::run).
    #[must_use]
    pub fn new(operation: impl Into<String>, model: impl Into<String>) -> Self {
        Self {
            operation: operation.into(),
            model: model.into(),
            attributes: Vec::new(),
            tokens: Mutex::new((None, None)),
        }
    }

    /// The span with one more attribute (`gen_ai.request.top_k`). Numbers,
    /// booleans and strings keep their type, `null` is dropped, and anything
    /// else is written as JSON.
    #[must_use]
    pub fn attribute(mut self, name: impl Into<String>, value: impl Into<Value>) -> Self {
        self.attributes.push((name.into(), value.into()));
        self
    }

    /// Record the tokens of the call: `gen_ai.usage.input_tokens` and
    /// `gen_ai.usage.output_tokens`.
    pub fn set_usage(&self, usage: &TokenUsage) {
        *self.tokens.lock().unwrap_or_else(PoisonError::into_inner) =
            (Some(usage.input_tokens), Some(usage.output_tokens));
    }

    /// Run `future` with the span current. A failure is recorded on it,
    /// with the error's `Display`.
    ///
    /// # Errors
    ///
    /// The future's own error, unchanged.
    pub async fn run<T, E: fmt::Display>(
        &self,
        future: impl Future<Output = Result<T, E>>,
    ) -> Result<T, E> {
        self.traced(future).await
    }

    #[cfg(not(feature = "otel"))]
    async fn traced<F: Future>(&self, future: F) -> F::Output {
        future.await
    }

    #[cfg(feature = "otel")]
    async fn traced<T, E: fmt::Display>(
        &self,
        future: impl Future<Output = Result<T, E>>,
    ) -> Result<T, E> {
        use opentelemetry::KeyValue;

        use crate::core::otel::TimedSpan;
        use crate::core::timing::short_type_name;

        let mut attributes: Vec<KeyValue> = vec![
            KeyValue::new("gen_ai.system", "tempest"),
            KeyValue::new("gen_ai.operation.name", self.operation.clone()),
            KeyValue::new("gen_ai.request.model", self.model.clone()),
        ];
        attributes.extend(
            self.attributes
                .iter()
                .filter_map(|(name, value)| Some(KeyValue::new(name.clone(), otel_value(value)?))),
        );
        let span: TimedSpan = TimedSpan::open(
            GENAI_TRACER,
            format!("{} {}", self.operation, self.model),
            attributes,
        );
        let result: Result<T, E> = span.instrument(future).await;
        let (tokens_in, tokens_out): (Option<u64>, Option<u64>) =
            *self.tokens.lock().unwrap_or_else(PoisonError::into_inner);
        for (name, tokens) in [
            ("gen_ai.usage.input_tokens", tokens_in),
            ("gen_ai.usage.output_tokens", tokens_out),
        ] {
            if let Some(tokens) = tokens.and_then(|tokens| i64::try_from(tokens).ok()) {
                span.set_attribute(KeyValue::new(name, tokens));
            }
        }
        if let Err(error) = &result {
            span.fail(short_type_name::<E>(), &error.to_string());
        }
        span.end();
        result
    }
}
