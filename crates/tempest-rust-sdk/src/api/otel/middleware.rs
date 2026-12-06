//! `OpenTelemetryMiddleware`: one `SERVER` span per HTTP request.

use std::fmt;
use std::future::Future;
use std::net::SocketAddr;
use std::pin::Pin;
use std::task::{Context as TaskContext, Poll};

use axum::extract::{ConnectInfo, MatchedPath, Request};
use axum::http::{HeaderMap, Method, Version};
use axum::response::Response;
use opentelemetry::context::FutureExt as _;
use opentelemetry::trace::{SpanKind, Status, TraceContextExt as _, Tracer as _};
use opentelemetry::{Context, InstrumentationScope, KeyValue};
use opentelemetry_sdk::trace::{SdkTracer, SdkTracerProvider};
use tower::{Layer, Service};

use super::super::client_ip::latin1;
use super::super::handlers::CatchUnwind;
use super::super::server::ServerAddress;
use super::propagation::extract_traceparent;
use crate::schemas::link_headers::{quote_plus, unquote, unquote_plus};

/// The instrumentation scope of the request spans: the name the Python
/// FastAPI instrumentation reports, so a dashboard filtering by scope sees
/// both SDKs.
pub const REQUEST_TRACER: &str = "opentelemetry.instrumentation.fastapi";

/// Query parameters whose value `http.url` never shows.
///
/// Ported from `opentelemetry.util.http`'s `PARAMS_TO_REDACT`.
const PARAMS_TO_REDACT: [&str; 4] = ["AWSAccessKeyId", "Signature", "sig", "X-Goog-Signature"];

/// User agents reported as `user_agent.synthetic.type = "test"`.
///
/// Ported from `opentelemetry.util.http.constants`'s `TEST_PATTERNS`.
const TEST_PATTERNS: [&str; 1] = ["alwayson"];

/// User agents reported as `user_agent.synthetic.type = "bot"`.
///
/// Ported from `opentelemetry.util.http.constants`'s `BOT_PATTERNS`.
const BOT_PATTERNS: [&str; 2] = ["googlebot", "bingbot"];

/// Methods kept as they are in `http.method`; any other is `_OTHER`.
///
/// Ported from `opentelemetry.util.http`'s `sanitize_method`.
const KNOWN_METHODS: [&str; 10] = [
    "GET", "HEAD", "POST", "PUT", "DELETE", "CONNECT", "OPTIONS", "TRACE", "PATCH", "QUERY",
];

/// Trace every request with a `SERVER` span: the Python
/// `FastAPIInstrumentor`, with its default (pre-1.0 HTTP semantic
/// conventions) attributes.
///
/// - The parent comes from `traceparent` ([`extract_traceparent`](super::extract_traceparent)).
/// - The name is `"<METHOD> <route template>"` (`GET /items/{id}`), or the
///   method alone when no route matched; an unknown method is `HTTP`.
/// - The attributes are `http.scheme`, `http.host` and `net.host.port`
///   (from [`ServerAddress`], `0.0.0.0:80` without it), `http.flavor`,
///   `http.target` (the decoded path), `http.url` (credentials and
///   signature parameters redacted), `http.method`, `http.server_name`
///   (the `Host` headers), `http.user_agent`, `user_agent.synthetic.type`,
///   `net.peer.ip` / `net.peer.port` (from `ConnectInfo<SocketAddr>`),
///   `http.route` and, at the end, `http.status_code`.
/// - A `5xx` sets the `ERROR` status. A panic that reaches the layer adds an
///   `exception` event before it unwinds on.
///
/// Apply it with `Router::layer`, so the route template
/// ([`MatchedPath`]) is known; [`setup_tracing`](super::setup_tracing)
/// does.
#[derive(Clone)]
pub struct OpenTelemetryMiddleware {
    tracer: SdkTracer,
}

impl fmt::Debug for OpenTelemetryMiddleware {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("OpenTelemetryMiddleware")
            .finish_non_exhaustive()
    }
}

impl OpenTelemetryMiddleware {
    /// A layer whose spans go to `provider`, under the scope
    /// [`REQUEST_TRACER`].
    #[must_use]
    pub fn new(provider: &SdkTracerProvider) -> Self {
        use opentelemetry::trace::TracerProvider as _;
        Self {
            tracer: provider
                .tracer_with_scope(InstrumentationScope::builder(REQUEST_TRACER).build()),
        }
    }
}

impl<S> Layer<S> for OpenTelemetryMiddleware {
    type Service = OpenTelemetryService<S>;

    fn layer(&self, inner: S) -> Self::Service {
        OpenTelemetryService {
            inner,
            tracer: self.tracer.clone(),
        }
    }
}

/// The service [`OpenTelemetryMiddleware`] wraps around the app.
#[derive(Clone)]
pub struct OpenTelemetryService<S> {
    inner: S,
    tracer: SdkTracer,
}

impl<S> fmt::Debug for OpenTelemetryService<S> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("OpenTelemetryService")
            .finish_non_exhaustive()
    }
}

type BoxFuture<T, E> = Pin<Box<dyn Future<Output = Result<T, E>> + Send>>;

impl<S> Service<Request> for OpenTelemetryService<S>
where
    S: Service<Request, Response = Response> + Send + 'static,
    S::Future: Send + 'static,
    S::Error: Send + 'static,
{
    type Response = Response;
    type Error = S::Error;
    type Future = BoxFuture<Response, S::Error>;

    fn poll_ready(&mut self, context: &mut TaskContext<'_>) -> Poll<Result<(), Self::Error>> {
        self.inner.poll_ready(context)
    }

    fn call(&mut self, request: Request) -> Self::Future {
        let parent: Context = extract_traceparent(request.headers());
        let (name, attributes): (String, Vec<KeyValue>) = request_span(&request);
        let span = self
            .tracer
            .span_builder(name)
            .with_kind(SpanKind::Server)
            .with_attributes(attributes)
            .start_with_context(&self.tracer, &parent);
        let context: Context = parent.with_span(span);
        let future: S::Future = {
            let _guard = context.clone().attach();
            self.inner.call(request)
        };
        let future = CatchUnwind(Box::pin(future.with_context(context.clone())));
        Box::pin(async move {
            let outcome = future.await;
            let span = context.span();
            match &outcome {
                Ok(Ok(response)) => {
                    let status: u16 = response.status().as_u16();
                    span.set_attribute(KeyValue::new("http.status_code", i64::from(status)));
                    if !(100..500).contains(&status) {
                        span.set_status(Status::error(""));
                    }
                }
                Ok(Err(_)) => span.set_status(Status::error("")),
                Err(panic) => {
                    let message: &str = panic
                        .downcast_ref::<&str>()
                        .copied()
                        .or_else(|| panic.downcast_ref::<String>().map(String::as_str))
                        .unwrap_or("<non-string panic payload>");
                    span.add_event(
                        "exception",
                        vec![
                            KeyValue::new("exception.type", "panic"),
                            KeyValue::new("exception.message", message.to_owned()),
                            KeyValue::new("exception.escaped", "False"),
                        ],
                    );
                    span.set_status(Status::error(""));
                }
            }
            span.end();
            match outcome {
                Ok(result) => result,
                Err(panic) => std::panic::resume_unwind(panic),
            }
        })
    }
}

/// The span name and start attributes of `request`, in the order the
/// Python ASGI instrumentation collects them.
fn request_span(request: &Request) -> (String, Vec<KeyValue>) {
    let headers: &HeaderMap = request.headers();
    let server: ServerAddress = request
        .extensions()
        .get::<ServerAddress>()
        .cloned()
        .unwrap_or_else(|| ServerAddress {
            host: "0.0.0.0".to_owned(),
            port: 80,
        });
    let server_host: String = if server.port == 80 {
        server.host.clone()
    } else {
        format!("{}:{}", server.host, server.port)
    };
    let host_headers: Vec<String> = headers
        .get_all("host")
        .iter()
        .map(|value| latin1(value.as_bytes()))
        .collect();
    let url_host: &str = host_headers
        .first()
        .map_or(server_host.as_str(), String::as_str);
    let scheme: &str = request.uri().scheme_str().unwrap_or("http");
    let path: String = unquote(request.uri().path());
    let mut http_url: String = format!("{scheme}://{url_host}{path}");
    if let Some(query) = request.uri().query().filter(|query| !query.is_empty()) {
        http_url.push('?');
        http_url.push_str(&unquote(query));
    }
    let method: String = sanitize_method(request.method());
    let mut attributes: Vec<KeyValue> = vec![KeyValue::new("http.scheme", scheme.to_owned())];
    if !server_host.is_empty() {
        attributes.push(KeyValue::new("http.host", server_host.clone()));
    }
    if server.port != 0 {
        attributes.push(KeyValue::new("net.host.port", i64::from(server.port)));
    }
    attributes.push(KeyValue::new("http.flavor", flavor(request.version())));
    if !path.is_empty() {
        attributes.push(KeyValue::new("http.target", path));
    }
    attributes.push(KeyValue::new("http.url", redact_url(&http_url)));
    attributes.push(KeyValue::new("http.method", method.clone()));
    if !host_headers.is_empty() {
        attributes.push(KeyValue::new("http.server_name", host_headers.join(",")));
    }
    if let Some(user_agent) = headers
        .get("user-agent")
        .map(|value| latin1(value.as_bytes()))
    {
        if !user_agent.is_empty() {
            attributes.push(KeyValue::new("http.user_agent", user_agent.clone()));
        }
        if let Some(kind) = synthetic_type(&user_agent) {
            attributes.push(KeyValue::new("user_agent.synthetic.type", kind));
        }
    }
    if let Some(ConnectInfo(peer)) = request.extensions().get::<ConnectInfo<SocketAddr>>() {
        attributes.push(KeyValue::new("net.peer.ip", peer.ip().to_string()));
        attributes.push(KeyValue::new("net.peer.port", i64::from(peer.port())));
    }
    let span_method: &str = if method == "_OTHER" { "HTTP" } else { &method };
    let name: String = match request.extensions().get::<MatchedPath>() {
        Some(route) => {
            attributes.push(KeyValue::new("http.route", route.as_str().to_owned()));
            format!("{span_method} {}", route.as_str())
        }
        None => span_method.to_owned(),
    };
    (name, attributes)
}

/// Python's `sanitize_method`: upper case, `_OTHER` outside the known set.
fn sanitize_method(method: &Method) -> String {
    let upper: String = method.as_str().to_uppercase();
    if KNOWN_METHODS.contains(&upper.as_str()) {
        upper
    } else {
        "_OTHER".to_owned()
    }
}

/// The ASGI `http_version` of a request.
fn flavor(version: Version) -> &'static str {
    match version {
        Version::HTTP_09 => "0.9",
        Version::HTTP_10 => "1.0",
        Version::HTTP_2 => "2",
        Version::HTTP_3 => "3",
        _ => "1.1",
    }
}

/// Python's `detect_synthetic_user_agent`: test patterns before bot ones.
fn synthetic_type(user_agent: &str) -> Option<&'static str> {
    let lower: String = user_agent.to_lowercase();
    if TEST_PATTERNS.iter().any(|pattern| lower.contains(pattern)) {
        return Some("test");
    }
    if BOT_PATTERNS.iter().any(|pattern| lower.contains(pattern)) {
        return Some("bot");
    }
    None
}

/// Python's `redact_url`: credentials in the authority become
/// `REDACTED:REDACTED`, then the values of [`PARAMS_TO_REDACT`] become
/// `REDACTED`, the query rebuilt by `parse_qs` and `urlencode`.
fn redact_url(url: &str) -> String {
    redact_query_parameters(&remove_url_credentials(url))
}

/// The pieces of Python's `urlsplit`, for a URL that has a scheme.
struct SplitUrl<'a> {
    scheme: &'a str,
    netloc: &'a str,
    path: &'a str,
    query: &'a str,
    fragment: Option<&'a str>,
}

fn split_url(url: &str) -> Option<SplitUrl<'_>> {
    let (scheme, rest): (&str, &str) = url.split_once("://")?;
    let netloc_end: usize = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (netloc, rest): (&str, &str) = rest.split_at(netloc_end);
    let (rest, fragment): (&str, Option<&str>) = match rest.split_once('#') {
        Some((before, fragment)) => (before, Some(fragment)),
        None => (rest, None),
    };
    let (path, query): (&str, &str) = rest.split_once('?').unwrap_or((rest, ""));
    Some(SplitUrl {
        scheme,
        netloc,
        path,
        query,
        fragment: fragment.filter(|fragment| !fragment.is_empty()),
    })
}

fn join_url(parts: &SplitUrl<'_>, netloc: &str, query: &str) -> String {
    let mut url: String = format!("{}://{netloc}{}", parts.scheme, parts.path);
    if !query.is_empty() {
        url.push('?');
        url.push_str(query);
    }
    if let Some(fragment) = parts.fragment {
        url.push('#');
        url.push_str(fragment);
    }
    url
}

fn remove_url_credentials(url: &str) -> String {
    match split_url(url) {
        Some(parts) if !parts.scheme.is_empty() && parts.netloc.contains('@') => {
            let host: &str = parts.netloc.rsplit_once('@').map_or("", |(_, host)| host);
            join_url(&parts, &format!("REDACTED:REDACTED@{host}"), parts.query)
        }
        _ => url.to_owned(),
    }
}

fn redact_query_parameters(url: &str) -> String {
    let Some(parts) = split_url(url) else {
        return url.to_owned();
    };
    if parts.query.is_empty() {
        return url.to_owned();
    }
    let mut params: Vec<(String, Vec<String>)> = Vec::new();
    for pair in parts.query.split('&') {
        let Some((name, value)) = pair.split_once('=') else {
            continue;
        };
        if value.is_empty() {
            continue;
        }
        let name: String = unquote_plus(name);
        let value: String = unquote_plus(value);
        match params.iter_mut().find(|(key, _)| *key == name) {
            Some((_, values)) => values.push(value),
            None => params.push((name, vec![value])),
        }
    }
    if !params
        .iter()
        .any(|(key, _)| PARAMS_TO_REDACT.contains(&key.as_str()))
    {
        return url.to_owned();
    }
    let encoded: Vec<String> = params
        .iter()
        .flat_map(|(key, values)| {
            let redacted: bool = PARAMS_TO_REDACT.contains(&key.as_str());
            let values: Vec<String> = if redacted {
                vec!["REDACTED".to_owned()]
            } else {
                values.clone()
            };
            values
                .into_iter()
                .map(move |value| format!("{}={}", quote_plus(key), quote_plus(&value)))
        })
        .collect();
    join_url(&parts, parts.netloc, &encoded.join("&"))
}

#[cfg(test)]
mod tests {
    use super::redact_url;

    #[test]
    fn urls_without_secrets_are_left_alone() {
        assert_eq!(redact_url("http://h/p?a=1&b="), "http://h/p?a=1&b=");
        assert_eq!(redact_url("http://h/p"), "http://h/p");
    }

    #[test]
    fn signatures_and_credentials_are_redacted() {
        assert_eq!(
            redact_url("http://u:p@h:1/p?x=1&sig=s&x=2&e=#f"),
            "http://REDACTED:REDACTED@h:1/p?x=1&x=2&sig=REDACTED#f"
        );
    }
}
