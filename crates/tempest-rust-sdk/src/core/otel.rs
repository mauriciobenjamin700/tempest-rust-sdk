//! The OpenTelemetry side of `core`, behind the `otel` feature: the ids
//! [`JsonFormatter`](super::JsonFormatter) writes and the span of
//! [`Timed::run`](super::Timed::run).
//!
//! Spans live in OpenTelemetry's own [`Context`], a thread-local that
//! [`FutureExt::with_context`] sets while a future is polled, the role the
//! Python `contextvars` play. Nothing here touches the `tracing` crate.

use std::future::Future;

use opentelemetry::context::FutureExt as _;
use opentelemetry::context::WithContext;
use opentelemetry::trace::{SpanContext, Status, TraceContextExt, Tracer as _};
use opentelemetry::{Context, KeyValue, global};

/// The instrumentation scope of the [`Timed`](super::Timed) spans, the
/// Python `_TRACER_NAME`.
pub(crate) const TIMING_TRACER: &str = "tempest.timing";

/// The active OpenTelemetry `(trace_id, span_id)` as lowercase hex, the
/// Python `_active_trace_ids`.
///
/// `None` unless a valid, recording span is current: a span the sampler
/// dropped, or the no-op span of a process without a tracer provider,
/// leaves both keys out of the log line.
pub(crate) fn active_trace_ids() -> Option<(String, String)> {
    let context: Context = Context::current();
    let span = context.span();
    if !span.is_recording() {
        return None;
    }
    let span_context: &SpanContext = span.span_context();
    if !span_context.is_valid() {
        return None;
    }
    Some((
        span_context.trace_id().to_string(),
        span_context.span_id().to_string(),
    ))
}

/// The span one [`Timed::run`](super::Timed::run) call opens, as a child of
/// the current context.
pub(crate) struct TimedSpan {
    context: Context,
}

impl TimedSpan {
    /// Open `"<layer>.<op>"` with `tempest.layer` and `tempest.op`, from the
    /// global tracer provider: a no-op span until one is installed.
    pub(crate) fn start(layer: &str, op: &str) -> Self {
        Self::open(
            TIMING_TRACER,
            format!("{layer}.{op}"),
            vec![
                KeyValue::new("tempest.layer", layer.to_owned()),
                KeyValue::new("tempest.op", op.to_owned()),
            ],
        )
    }

    /// Open the span `name` of the instrumentation scope `scope`.
    pub(crate) fn open(scope: &'static str, name: String, attributes: Vec<KeyValue>) -> Self {
        let tracer = global::tracer(scope);
        let parent: Context = Context::current();
        let span = tracer
            .span_builder(name)
            .with_attributes(attributes)
            .start_with_context(&tracer, &parent);
        Self {
            context: parent.with_span(span),
        }
    }

    /// Poll `future` with this span current.
    pub(crate) fn instrument<F: Future>(&self, future: F) -> WithContext<F> {
        future.with_context(self.context.clone())
    }

    /// Add an attribute.
    pub(crate) fn set_attribute(&self, attribute: KeyValue) {
        self.context.span().set_attribute(attribute);
    }

    /// Record a failure the way the Python span does: one `exception` event
    /// (`exception.type`, `exception.message`, `exception.escaped`) and the
    /// `ERROR` status `"<type>: <message>"`.
    pub(crate) fn fail(&self, type_name: &str, message: &str) {
        let span = self.context.span();
        span.add_event(
            "exception",
            vec![
                KeyValue::new("exception.type", type_name.to_owned()),
                KeyValue::new("exception.message", message.to_owned()),
                KeyValue::new("exception.escaped", "False"),
            ],
        );
        span.set_status(Status::error(format!("{type_name}: {message}")));
    }

    /// Run `body` with this span current, so a log line written there
    /// carries its ids.
    pub(crate) fn in_scope<R>(&self, body: impl FnOnce() -> R) -> R {
        let _guard = self.context.clone().attach();
        body()
    }

    /// End the span.
    pub(crate) fn end(self) {
        self.context.span().end();
    }
}
