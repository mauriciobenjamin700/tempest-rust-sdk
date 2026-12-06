//! W3C `traceparent` extraction with the Python propagator's rules.

use std::str::FromStr as _;
use std::sync::LazyLock;

use axum::http::HeaderMap;
use fancy_regex::Regex;
use opentelemetry::Context;
use opentelemetry::trace::{
    SpanContext, SpanId, TraceContextExt as _, TraceFlags, TraceId, TraceState,
};

use super::super::client_ip::latin1;

/// Longest `traceparent` the Python propagator reads.
///
/// Ported from `opentelemetry`'s `TraceContextTextMapPropagator._TRACEPARENT_MAXIMUM_LENGTH`.
const TRACEPARENT_MAXIMUM_LENGTH: usize = 512;

/// Longest combined `tracestate` the Python propagator reads.
///
/// Ported from `opentelemetry`'s `_TRACECONTEXT_MAXIMUM_TRACESTATE_LENGTH`.
const TRACESTATE_MAXIMUM_LENGTH: usize = 512;

/// The header format, Python's `re` semantics: `$` also matches before a
/// final newline.
///
/// Ported from `opentelemetry`'s `TraceContextTextMapPropagator._TRACEPARENT_HEADER_FORMAT`.
const TRACEPARENT_HEADER_FORMAT: &str = r"\A[ \t]*([0-9a-f]{2})-([0-9a-f]{32})-([0-9a-f]{16})-([0-9a-f]{2})(?:(-[^\n]*)|[ \t]*)(?:\n?\z)";

/// The remote parent a request's `traceparent` names, as the context a
/// server span starts from: Python's `propagate.extract` with the default
/// W3C propagator.
///
/// The first `traceparent` header is read, case-sensitive lowercase hex as
/// the regular expression of the Python propagator demands; an all-zero
/// id, version `ff`, version `00` with extra fields or a header over 512
/// characters yields an empty context, and the request starts a new trace.
/// `tracestate` is kept when the headers together fit in 512 characters.
///
/// ```
/// use axum::http::{HeaderMap, HeaderValue};
/// use tempest_rust_sdk::api::extract_traceparent;
/// use tempest_rust_sdk::api::opentelemetry::trace::TraceContextExt;
///
/// let mut headers: HeaderMap = HeaderMap::new();
/// headers.insert(
///     "traceparent",
///     HeaderValue::from_static("00-0af7651916cd43dd8448eb211c80319c-b7ad6b7169203331-01"),
/// );
/// let context = extract_traceparent(&headers);
/// let parent = context.span().span_context().clone();
/// assert_eq!(parent.trace_id().to_string(), "0af7651916cd43dd8448eb211c80319c");
/// assert!(parent.is_sampled() && parent.is_remote());
/// ```
#[must_use]
pub fn extract_traceparent(headers: &HeaderMap) -> Context {
    parse(headers).map_or_else(Context::new, |span_context| {
        Context::new().with_remote_span_context(span_context)
    })
}

static TRACEPARENT_PATTERN: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(TRACEPARENT_HEADER_FORMAT).ok());

fn parse(headers: &HeaderMap) -> Option<SpanContext> {
    let header: String = latin1(headers.get("traceparent")?.as_bytes());
    if header.is_empty() || header.chars().count() > TRACEPARENT_MAXIMUM_LENGTH {
        return None;
    }
    let pattern: &Regex = TRACEPARENT_PATTERN.as_ref()?;
    let captures = pattern.captures(&header).ok()??;
    let version: &str = captures.get(1)?.as_str();
    let trace_id: &str = captures.get(2)?.as_str();
    let span_id: &str = captures.get(3)?.as_str();
    let flags: &str = captures.get(4)?.as_str();
    if trace_id.bytes().all(|digit| digit == b'0') || span_id.bytes().all(|digit| digit == b'0') {
        return None;
    }
    if version == "00"
        && captures
            .get(5)
            .is_some_and(|extra| !extra.as_str().is_empty())
    {
        return None;
    }
    if version == "ff" {
        return None;
    }
    let trace_flags: TraceFlags = TraceFlags::new(u8::from_str_radix(flags, 16).ok()?);
    Some(SpanContext::new(
        TraceId::from_hex(trace_id).ok()?,
        SpanId::from_hex(span_id).ok()?,
        trace_flags & TraceFlags::SAMPLED,
        true,
        trace_state(headers),
    ))
}

fn trace_state(headers: &HeaderMap) -> TraceState {
    let values: Vec<String> = headers
        .get_all("tracestate")
        .iter()
        .map(|value| latin1(value.as_bytes()))
        .collect();
    if values.is_empty() {
        return TraceState::default();
    }
    let joined: String = values.join(",");
    if joined.chars().count() > TRACESTATE_MAXIMUM_LENGTH {
        return TraceState::default();
    }
    TraceState::from_str(&joined).unwrap_or_default()
}
