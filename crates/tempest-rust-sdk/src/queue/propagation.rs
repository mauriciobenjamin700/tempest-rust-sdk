//! Trace and request-id propagation across the queue: Python's
//! `tempest_fastapi_sdk.queue.tracing`.
//!
//! [`inject_context`] runs on every publish: the request id of the running
//! request goes in `x-request-id`, and with the `otel` feature the active
//! span in `traceparent` (and `tracestate`). [`consume_span`] is the other
//! half, run around each consume by
//! [`MessageBroker::enable_tracing`](super::MessageBroker::enable_tracing):
//! the publisher's request id is restored for the worker's log lines and,
//! with `otel`, the consume runs in a span **linked** to the publishing
//! trace. Without `otel` only the request id travels.

use std::future::Future;

use serde_json::{Map, Value};

use crate::core::{get_request_id, with_request_id};

/// W3C header carrying the trace and span the message was published from.
pub const TRACEPARENT_HEADER: &str = "traceparent";

/// Header carrying the originating request id, for log correlation.
pub const REQUEST_ID_HEADER: &str = "x-request-id";

/// `messaging.system` attribute value for the AMQP transport.
pub const MESSAGING_SYSTEM: &str = "rabbitmq";

#[cfg(feature = "otel")]
const TRACER_NAME: &str = "tempest.queue";

/// Add the current request id and trace context to `headers`: Python's
/// `inject_context`.
///
/// A request id already in `headers` wins. With the `otel` feature, a valid
/// current span context is written as `traceparent` (`00-<trace>-<span>-<flags>`)
/// and a non-empty trace state as `tracestate`, as the W3C propagator
/// writes them. Outside a request and a trace nothing is added.
pub fn inject_context(headers: &mut Map<String, Value>) {
    if let Some(request_id) = get_request_id().filter(|id| !id.is_empty()) {
        headers
            .entry(REQUEST_ID_HEADER)
            .or_insert(Value::String(request_id));
    }
    #[cfg(feature = "otel")]
    inject_trace(headers);
}

#[cfg(feature = "otel")]
fn inject_trace(headers: &mut Map<String, Value>) {
    use opentelemetry::Context;
    use opentelemetry::trace::TraceContextExt as _;

    let context: Context = Context::current();
    let span = context.span();
    let span_context = span.span_context();
    if !span_context.is_valid() {
        return;
    }
    headers.insert(
        TRACEPARENT_HEADER.to_owned(),
        Value::String(format!(
            "00-{}-{}-{:02x}",
            span_context.trace_id(),
            span_context.span_id(),
            span_context.trace_flags().to_u8()
        )),
    );
    let state: String = span_context.trace_state().header();
    if !state.is_empty() {
        headers.insert("tracestate".to_owned(), Value::String(state));
    }
}

/// The publishing trace context carried by `headers`: Python's
/// `extract_context`.
///
/// `None` when there is no `traceparent`; an unreadable one yields an empty
/// context, as the W3C propagator does.
#[cfg(feature = "otel")]
#[must_use]
pub fn extract_context(headers: &Map<String, Value>) -> Option<opentelemetry::Context> {
    use axum::http::{HeaderMap, HeaderName, HeaderValue};

    let traceparent: &Value = headers.get(TRACEPARENT_HEADER)?;
    let mut map: HeaderMap = HeaderMap::new();
    for (name, value) in [
        (TRACEPARENT_HEADER, Some(traceparent)),
        ("tracestate", headers.get("tracestate")),
    ] {
        if let Some(Value::String(text)) = value
            && let Ok(header) = HeaderValue::from_str(text)
        {
            map.insert(HeaderName::from_static(name), header);
        }
    }
    Some(crate::api::extract_traceparent(&map))
}

/// Run `future` as the consume of one message on `channel`: Python's
/// `consume_span`.
///
/// The `x-request-id` header, when present, is the request id while
/// `future` runs and is gone after it. With the `otel` feature the future
/// runs inside a `"<channel> process"` span with the messaging attributes,
/// **linked** to the publishing trace rather than parented by it, and an
/// error result marks the span `ERROR`.
///
/// # Errors
///
/// Whatever `future` returns, unchanged.
pub async fn consume_span<F, T, E>(
    channel: &str,
    headers: &Map<String, Value>,
    future: F,
) -> Result<T, E>
where
    F: Future<Output = Result<T, E>>,
    E: std::fmt::Display,
{
    #[cfg(feature = "otel")]
    let future = traced(channel, headers, future);
    #[cfg(not(feature = "otel"))]
    let _ = channel;
    match headers.get(REQUEST_ID_HEADER) {
        Some(Value::String(request_id)) if !request_id.is_empty() => {
            with_request_id(request_id.clone(), future).await
        }
        _ => future.await,
    }
}

#[cfg(feature = "otel")]
async fn traced<F, T, E>(channel: &str, headers: &Map<String, Value>, future: F) -> Result<T, E>
where
    F: Future<Output = Result<T, E>>,
    E: std::fmt::Display,
{
    use opentelemetry::context::FutureExt as _;
    use opentelemetry::trace::{Link, Status, TraceContextExt as _, Tracer as _};
    use opentelemetry::{Context, KeyValue, global};

    let mut links: Vec<Link> = Vec::new();
    if let Some(parent) = extract_context(headers) {
        let span_context = parent.span().span_context().clone();
        if span_context.is_valid() {
            links.push(Link::with_context(span_context));
        }
    }
    let tracer = global::tracer(TRACER_NAME);
    let span = tracer
        .span_builder(format!("{channel} process"))
        .with_links(links)
        .with_attributes([
            KeyValue::new("messaging.system", MESSAGING_SYSTEM),
            KeyValue::new("messaging.destination.name", channel.to_owned()),
            KeyValue::new("messaging.operation", "process"),
        ])
        .start_with_context(&tracer, &Context::current());
    let context: Context = Context::current_with_span(span);
    let result: Result<T, E> = future.with_context(context.clone()).await;
    let span = context.span();
    if let Err(error) = &result {
        let message: String = error.to_string();
        span.add_event(
            "exception",
            vec![KeyValue::new("exception.message", message.clone())],
        );
        span.set_status(Status::error(message));
    }
    span.end();
    result
}
