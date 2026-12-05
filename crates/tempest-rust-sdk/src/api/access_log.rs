//! `AccessLogMiddleware`: one structured log line per HTTP request.

use std::any::Any;
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Instant;

use axum::extract::Request;
use axum::http::header::UPGRADE;
use axum::response::Response;
use tower::{Layer, Service};
use tracing::Level;

use super::client_ip::{get_client_ip_from_scope, latin1};
use super::exempt::PathExemption;
use super::handlers::CatchUnwind;
use crate::core::timing::round_to;
use crate::core::{
    RedactCapabilityUrlOptions, get_request_id, redact_capability_url, with_layer_timings,
};
use crate::schemas::link_headers::unquote;

/// The logger name the lines carry by default.
pub const DEFAULT_ACCESS_LOGGER: &str = "tempest.access";

/// A function applied to the path and to the query string before either
/// reaches the record.
pub type Redactor = Arc<dyn Fn(&str) -> String + Send + Sync>;

/// The keyword arguments of [`AccessLogMiddleware`], with the Python
/// defaults.
#[derive(Clone)]
pub struct AccessLogOptions {
    /// The `logger` key of every line. Defaults to `tempest.access`.
    ///
    /// A `tracing` target is fixed at compile time, so every line is
    /// emitted with the target `tempest.access` and carries this name as
    /// its `logger` field, which [`JsonFormatter`](crate::core::JsonFormatter)
    /// writes in place of the target. Filtering by logger in
    /// [`configure_logging`](crate::core::configure_logging) sees the
    /// target.
    pub logger_name: String,
    /// Level for responses below `500`. Server errors are always `ERROR`.
    pub level: Level,
    /// Paths, matched by **equality**, that produce no line at all.
    pub exempt_paths: Vec<String>,
    /// Path **prefixes** that bypass the middleware. `/api/sse` covers
    /// `/api/sse/stream`: a stream held open for an hour would otherwise be
    /// logged once, on close, as a request that took an hour.
    pub exempt_prefixes: Vec<String>,
    /// Applied to the path and to the query string, separately, after the
    /// capability redaction. Use it whenever a secret of your own can
    /// appear in a URL.
    pub redact: Option<Redactor>,
    /// Single edge-set header naming the client IP (`x-real-ip`), passed to
    /// [`get_client_ip_from_scope`]. Never a bare `X-Forwarded-For`.
    pub trusted_ip_header: Option<String>,
    /// Response header the request id is read from when none is bound in
    /// context. Must match the [`RequestIdMiddleware`](super::RequestIdMiddleware)
    /// header. Defaults to `X-Request-ID`.
    pub request_id_header: String,
    /// Hide the credentials the SDK itself puts in URLs, with
    /// [`redact_capability_url`]. Default `true`: a reset token in the
    /// access log is a takeover for anyone who can read the log.
    pub redact_capability_urls: bool,
    /// Bind a per-request layer accumulator around the app and add
    /// `layers: {"<layer>_ms": <ms>, ...}` to the line, summing every
    /// [`Timed`](crate::core::Timed) /
    /// [`record_layer_timing`](crate::core::record_layer_timing) of the
    /// request. Omitted when nothing was recorded. Default `false`.
    pub include_layer_timings: bool,
}

impl Default for AccessLogOptions {
    fn default() -> Self {
        Self {
            logger_name: DEFAULT_ACCESS_LOGGER.to_owned(),
            level: Level::INFO,
            exempt_paths: Vec::new(),
            exempt_prefixes: Vec::new(),
            redact: None,
            trusted_ip_header: None,
            request_id_header: "X-Request-ID".to_owned(),
            redact_capability_urls: true,
            include_layer_timings: false,
        }
    }
}

impl fmt::Debug for AccessLogOptions {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("AccessLogOptions")
            .field("logger_name", &self.logger_name)
            .field("level", &self.level)
            .field("exempt_paths", &self.exempt_paths)
            .field("exempt_prefixes", &self.exempt_prefixes)
            .field("redact", &self.redact.as_ref().map(|_| "<fn>"))
            .field("trusted_ip_header", &self.trusted_ip_header)
            .field("request_id_header", &self.request_id_header)
            .field("redact_capability_urls", &self.redact_capability_urls)
            .field("include_layer_timings", &self.include_layer_timings)
            .finish()
    }
}

struct Config {
    options: AccessLogOptions,
    exemption: PathExemption,
}

/// Emit one log record per HTTP request, with structured fields.
///
/// The message is human-readable (`GET /api/users 200 12.4ms`), and
/// method, path, query, status, duration and client IP also go out as
/// fields (`http_method`, `http_path`, `http_query`, `http_status`,
/// `duration_ms`, `client_ip`), so they are real keys of the JSON line.
/// `error` is added when the request panicked or the inner service
/// failed, and `request_id` when one is known.
///
/// Level is [`AccessLogOptions::level`] below `500` and `ERROR` from
/// `500` up. A panic is logged with status `500` and resumed, never
/// swallowed.
///
/// The request id comes from the context when this layer sits **inside**
/// [`RequestIdMiddleware`](super::RequestIdMiddleware), and from the
/// response header when it sits outside: registration order does not
/// matter.
///
/// ```
/// use axum::{Router, routing::get};
/// use tempest_rust_sdk::api::{AccessLogMiddleware, AccessLogOptions, RequestIdMiddleware};
///
/// let app: Router = Router::new()
///     .route("/", get(|| async { "ok" }))
///     .layer(AccessLogMiddleware::new(AccessLogOptions {
///         exempt_paths: vec!["/health".to_owned()],
///         ..AccessLogOptions::default()
///     }))
///     .layer(RequestIdMiddleware::default());
/// ```
#[derive(Clone)]
pub struct AccessLogMiddleware {
    config: Arc<Config>,
}

impl fmt::Debug for AccessLogMiddleware {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("AccessLogMiddleware")
            .field("options", &self.config.options)
            .finish()
    }
}

impl Default for AccessLogMiddleware {
    fn default() -> Self {
        Self::new(AccessLogOptions::default())
    }
}

impl AccessLogMiddleware {
    /// A layer with `options`.
    #[must_use]
    pub fn new(options: AccessLogOptions) -> Self {
        let exemption: PathExemption = PathExemption::new(
            options.exempt_paths.clone(),
            options.exempt_prefixes.clone(),
        );
        Self {
            config: Arc::new(Config { options, exemption }),
        }
    }
}

impl<S> Layer<S> for AccessLogMiddleware {
    type Service = AccessLogService<S>;

    fn layer(&self, inner: S) -> Self::Service {
        AccessLogService {
            inner,
            config: Arc::clone(&self.config),
        }
    }
}

/// The service [`AccessLogMiddleware`] wraps around the app.
#[derive(Clone)]
pub struct AccessLogService<S> {
    inner: S,
    config: Arc<Config>,
}

impl<S> fmt::Debug for AccessLogService<S> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("AccessLogService")
            .finish_non_exhaustive()
    }
}

struct Line {
    method: String,
    path: String,
    query: String,
    client_ip: String,
}

struct Outcome {
    status: u16,
    elapsed_ms: f64,
    error: Option<String>,
    header_request_id: Option<String>,
    layers: Option<String>,
}

impl Config {
    fn clean(&self, value: &str) -> String {
        let mut cleaned: String = if self.options.redact_capability_urls {
            redact_capability_url(value, &RedactCapabilityUrlOptions::default())
        } else {
            value.to_owned()
        };
        if let Some(redact) = &self.options.redact {
            cleaned = redact(&cleaned);
        }
        cleaned
    }

    fn header_request_id(&self, response: &Response) -> Option<String> {
        response
            .headers()
            .get_all(self.options.request_id_header.to_ascii_lowercase().as_str())
            .iter()
            .find(|raw| !raw.is_empty())
            .map(|raw| latin1(raw.as_bytes()))
    }

    fn emit(&self, line: &Line, outcome: Outcome) {
        let duration_ms: f64 = (outcome.elapsed_ms * 1000.0).round() / 1000.0;
        let request_id: Option<String> = get_request_id().or(outcome.header_request_id);
        let level: Level = if outcome.status >= 500 {
            Level::ERROR
        } else {
            self.options.level
        };
        let message: String = format!(
            "{} {} {} {:.1}ms",
            line.method, line.path, outcome.status, outcome.elapsed_ms
        );
        macro_rules! access_event {
            ($level:expr) => {
                tracing::event!(
                    target: "tempest.access",
                    $level,
                    logger = self.options.logger_name.as_str(),
                    http_method = line.method.as_str(),
                    http_path = line.path.as_str(),
                    http_query = line.query.as_str(),
                    http_status = outcome.status,
                    duration_ms = duration_ms,
                    client_ip = line.client_ip.as_str(),
                    error = outcome.error.as_deref(),
                    request_id = request_id.as_deref(),
                    layers_json = outcome.layers.as_deref(),
                    "{message}"
                )
            };
        }
        match level {
            Level::TRACE => access_event!(Level::TRACE),
            Level::DEBUG => access_event!(Level::DEBUG),
            Level::INFO => access_event!(Level::INFO),
            Level::WARN => access_event!(Level::WARN),
            Level::ERROR => access_event!(Level::ERROR),
        }
    }
}

type Caught<E> = Result<Result<Response, E>, Box<dyn Any + Send>>;

type BoxFuture<T, E> = Pin<Box<dyn Future<Output = Result<T, E>> + Send>>;

impl<S> Service<Request> for AccessLogService<S>
where
    S: Service<Request, Response = Response> + Send + 'static,
    S::Future: Send + 'static,
    S::Error: Send + 'static,
{
    type Response = Response;
    type Error = S::Error;
    type Future = BoxFuture<Response, S::Error>;

    fn poll_ready(&mut self, context: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        self.inner.poll_ready(context)
    }

    fn call(&mut self, request: Request) -> Self::Future {
        let path: String = unquote(request.uri().path());
        let is_websocket: bool = request
            .headers()
            .get(UPGRADE)
            .is_some_and(|value| value.as_bytes().eq_ignore_ascii_case(b"websocket"));
        if is_websocket || self.config.exemption.matches(&path) {
            return Box::pin(self.inner.call(request));
        }
        let config: Arc<Config> = Arc::clone(&self.config);
        let line: Line = Line {
            method: request.method().as_str().to_owned(),
            path: config.clean(&path),
            query: config.clean(request.uri().query().unwrap_or("")),
            client_ip: get_client_ip_from_scope(
                request.headers(),
                request.extensions(),
                config.options.trusted_ip_header.as_deref(),
            ),
        };
        let started: Instant = Instant::now();
        let future: CatchUnwind<S::Future> = CatchUnwind(Box::pin(self.inner.call(request)));
        Box::pin(async move {
            let (result, timings): (Caught<S::Error>, Vec<(String, f64)>) =
                if config.options.include_layer_timings {
                    with_layer_timings(future).await
                } else {
                    (future.await, Vec::new())
                };
            let layers: Option<String> = layers_json(&timings);
            let elapsed_ms: f64 = started.elapsed().as_secs_f64() * 1000.0;
            let outcome: Outcome = match &result {
                Ok(Ok(response)) => Outcome {
                    status: response.status().as_u16(),
                    elapsed_ms,
                    error: None,
                    header_request_id: config.header_request_id(response),
                    layers: layers.clone(),
                },
                Ok(Err(_)) => Outcome {
                    status: 500,
                    elapsed_ms,
                    error: Some(short_type_name::<S::Error>().to_owned()),
                    header_request_id: None,
                    layers: layers.clone(),
                },
                Err(_) => Outcome {
                    status: 500,
                    elapsed_ms,
                    error: Some("panic".to_owned()),
                    header_request_id: None,
                    layers: layers.clone(),
                },
            };
            config.emit(&line, outcome);
            match result {
                Ok(output) => output,
                Err(panic) => std::panic::resume_unwind(panic),
            }
        })
    }
}

fn layers_json(timings: &[(String, f64)]) -> Option<String> {
    if timings.is_empty() {
        return None;
    }
    let summary: serde_json::Map<String, serde_json::Value> = timings
        .iter()
        .map(|(layer, duration_ms)| {
            (
                format!("{layer}_ms"),
                serde_json::Value::from(round_to(*duration_ms, 3)),
            )
        })
        .collect();
    Some(serde_json::Value::Object(summary).to_string())
}

fn short_type_name<T>() -> &'static str {
    let full: &'static str = std::any::type_name::<T>();
    let base: &'static str = full.split('<').next().unwrap_or(full);
    base.rsplit("::").next().unwrap_or(base)
}
