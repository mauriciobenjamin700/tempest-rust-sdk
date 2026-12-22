//! Prometheus metrics of the inference calls: Python's `GenAIMetrics`.

use std::fmt;
use std::future::Future;
use std::sync::{Mutex, PoisonError};
use std::time::Instant;

use super::tokens::TokenUsage;
use crate::api::{CollectorRegistry, Counter, DEFAULT_BUCKETS, Histogram, MetricError};

/// The keyword arguments of [`GenAiMetrics`], except the registry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GenAiMetricsOptions {
    /// Prefix of every metric name. Default `genai`.
    pub namespace: String,
}

impl Default for GenAiMetricsOptions {
    fn default() -> Self {
        Self {
            namespace: "genai".to_owned(),
        }
    }
}

/// How a call ended: the `status` label.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum GenAiCallStatus {
    /// `"ok"`.
    #[default]
    Ok,
    /// `"error"`: it failed, or it was dropped before it ended.
    Error,
}

impl GenAiCallStatus {
    /// The label value.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Error => "error",
        }
    }
}

/// The keyword arguments of [`GenAiMetrics::record`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct GenAiRecordOptions {
    /// Tokens sent, when known.
    pub tokens_in: Option<u64>,
    /// Tokens produced, when known.
    pub tokens_out: Option<u64>,
    /// How the call ended.
    pub status: GenAiCallStatus,
}

/// Requests, latency and tokens of the inference calls, by model and
/// operation.
///
/// Four series: `genai_requests_total` and `genai_request_seconds`
/// (`model`, `op`, `status`), `genai_tokens_in_total` and
/// `genai_tokens_out_total` (`model`).
///
/// `model` and `op` are labels: each new value is a series Prometheus keeps
/// forever. Give them the model your service configured and a fixed word,
/// never text that came in a request. A cost per user belongs to
/// `AiUsageStore`.
///
/// ```
/// use std::convert::Infallible;
///
/// use tempest_rust_sdk::api::make_prometheus_registry;
/// use tempest_rust_sdk::genai::{GenAiMetrics, GenAiMetricsOptions, TokenUsage};
///
/// # #[tokio::main(flavor = "current_thread")]
/// # async fn main() {
/// let registry = make_prometheus_registry();
/// let metrics = GenAiMetrics::new(&registry, GenAiMetricsOptions::default()).unwrap();
///
/// let track = metrics.track("my-model", "generate");
/// let reply: Result<&str, Infallible> = track
///     .run(async {
///         track.set_usage(&TokenUsage { input_tokens: 12, output_tokens: 3, ..TokenUsage::default() });
///         Ok("hi")
///     })
///     .await;
///
/// assert_eq!(reply, Ok("hi"));
/// assert!(registry.generate_latest().contains(
///     "genai_requests_total{model=\"my-model\",op=\"generate\",status=\"ok\"} 1.0\n"
/// ));
/// # }
/// ```
#[derive(Clone)]
pub struct GenAiMetrics {
    namespace: String,
    requests: Counter,
    latency: Histogram,
    tokens_in: Counter,
    tokens_out: Counter,
}

impl fmt::Debug for GenAiMetrics {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("GenAiMetrics")
            .field("namespace", &self.namespace)
            .finish_non_exhaustive()
    }
}

/// A sample that could not be written is logged: a metric never fails the
/// call it measures.
fn logged(result: Result<(), MetricError>) {
    if let Err(error) = result {
        tracing::error!(%error, "genai metric not recorded");
    }
}

/// Add `tokens` to the series of `model`, unless there is nothing to add.
fn count(counter: &Counter, model: &str, tokens: Option<u64>) {
    #[expect(
        clippy::cast_precision_loss,
        reason = "a Prometheus sample is a float, and a count is far below 2**53"
    )]
    if let Some(tokens) = tokens.filter(|tokens| *tokens > 0) {
        logged(
            counter
                .labels(&[model])
                .and_then(|counter| counter.inc(tokens as f64)),
        );
    }
}

impl GenAiMetrics {
    /// Register the metrics on `registry`.
    ///
    /// # Errors
    ///
    /// [`MetricError`] when one of the names is already registered, or the
    /// namespace is no metric name.
    pub fn new(
        registry: &CollectorRegistry,
        options: GenAiMetricsOptions,
    ) -> Result<Self, MetricError> {
        const CALL_LABELS: [&str; 3] = ["model", "op", "status"];
        let namespace: String = options.namespace;
        Ok(Self {
            requests: Counter::new(
                registry,
                &format!("{namespace}_requests_total"),
                "Total genai inference requests.",
                &CALL_LABELS,
            )?,
            latency: Histogram::new(
                registry,
                &format!("{namespace}_request_seconds"),
                "genai inference request latency in seconds.",
                &CALL_LABELS,
                &DEFAULT_BUCKETS,
            )?,
            tokens_in: Counter::new(
                registry,
                &format!("{namespace}_tokens_in_total"),
                "Total input tokens sent to genai models.",
                &["model"],
            )?,
            tokens_out: Counter::new(
                registry,
                &format!("{namespace}_tokens_out_total"),
                "Total output tokens produced by genai models.",
                &["model"],
            )?,
            namespace,
        })
    }

    /// The prefix of every metric name.
    #[must_use]
    pub fn namespace(&self) -> &str {
        &self.namespace
    }

    /// Record one finished call.
    pub fn record(
        &self,
        model: &str,
        op: &str,
        duration_seconds: f64,
        options: GenAiRecordOptions,
    ) {
        let labels: [&str; 3] = [model, op, options.status.as_str()];
        logged(
            self.requests
                .labels(&labels)
                .and_then(|counter| counter.inc(1.0)),
        );
        logged(
            self.latency
                .labels(&labels)
                .and_then(|histogram| histogram.observe(duration_seconds)),
        );
        self.record_tokens(model, options.tokens_in, options.tokens_out);
    }

    /// Count tokens on their own, for a stream whose usage is known only
    /// after it ended. `None` and `0` add nothing.
    pub fn record_tokens(&self, model: &str, tokens_in: Option<u64>, tokens_out: Option<u64>) {
        count(&self.tokens_in, model, tokens_in);
        count(&self.tokens_out, model, tokens_out);
    }

    /// Time one call of `op` (`generate`, `chat`, `embed`) on `model`. It
    /// starts with [`GenAiTrack::run`].
    #[must_use]
    pub fn track(&self, model: impl Into<String>, op: impl Into<String>) -> GenAiTrack<'_> {
        GenAiTrack {
            metrics: self,
            model: model.into(),
            op: op.into(),
            tokens: Mutex::new((None, None)),
        }
    }
}

/// One call being measured, from [`GenAiMetrics::track`].
#[derive(Debug)]
pub struct GenAiTrack<'a> {
    metrics: &'a GenAiMetrics,
    model: String,
    op: String,
    tokens: Mutex<(Option<u64>, Option<u64>)>,
}

impl GenAiTrack<'_> {
    /// Record the tokens of the call.
    pub fn set_usage(&self, usage: &TokenUsage) {
        self.set_tokens(Some(usage.input_tokens), Some(usage.output_tokens));
    }

    /// Record the tokens of a call whose engine may count only one side.
    pub fn set_tokens(&self, tokens_in: Option<u64>, tokens_out: Option<u64>) {
        *self.tokens.lock().unwrap_or_else(PoisonError::into_inner) = (tokens_in, tokens_out);
    }

    /// Run `future` and record it: its duration, whether it failed and the
    /// tokens of [`set_usage`](Self::set_usage). A future dropped before it
    /// ends counts as an error, as a cancelled one does in Python.
    ///
    /// # Errors
    ///
    /// The future's own error, unchanged.
    pub async fn run<T, E>(&self, future: impl Future<Output = Result<T, E>>) -> Result<T, E> {
        let mut running: Running<'_> = Running {
            track: self,
            started: Instant::now(),
            status: GenAiCallStatus::Error,
        };
        let result: Result<T, E> = future.await;
        if result.is_ok() {
            running.status = GenAiCallStatus::Ok;
        }
        result
    }
}

/// Records the call when it goes away, whichever way it ended.
struct Running<'a> {
    track: &'a GenAiTrack<'a>,
    started: Instant,
    status: GenAiCallStatus,
}

impl Drop for Running<'_> {
    fn drop(&mut self) {
        let (tokens_in, tokens_out): (Option<u64>, Option<u64>) = *self
            .track
            .tokens
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        self.track.metrics.record(
            &self.track.model,
            &self.track.op,
            self.started.elapsed().as_secs_f64(),
            GenAiRecordOptions {
                tokens_in,
                tokens_out,
                status: self.status,
            },
        );
    }
}
