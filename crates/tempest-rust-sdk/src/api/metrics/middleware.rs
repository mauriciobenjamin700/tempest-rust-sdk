//! `PrometheusMiddleware`: request count, latency and in-flight series.

use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};

use axum::extract::{MatchedPath, Request};
use axum::http::Method;
use axum::response::Response;
use tower::{Layer, Service};

use super::registry::{CollectorRegistry, Counter, Gauge, Histogram, MetricError};
use crate::core::Clock;

/// The default latency buckets, in seconds: fast I/O services up to about
/// ten seconds without a series per millisecond.
pub const DEFAULT_LATENCY_BUCKETS: [f64; 11] = [
    0.005, 0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1.0, 2.5, 5.0, 10.0,
];

/// The `path` label of a request no route matched: one shared value, so a
/// client cannot mint a series per invented URL.
pub const UNMATCHED_ROUTE_LABEL: &str = "<unmatched>";

/// The `method` label of a method outside RFC 9110 plus `PATCH`.
pub const OTHER_METHOD_LABEL: &str = "OTHER";

const KNOWN_HTTP_METHODS: [&str; 9] = [
    "CONNECT", "DELETE", "GET", "HEAD", "OPTIONS", "PATCH", "POST", "PUT", "TRACE",
];

/// The keyword arguments of Python's `PrometheusMiddleware`.
#[derive(Clone)]
pub struct PrometheusMiddlewareOptions {
    /// Upper bounds of the latency histogram, in seconds.
    pub latency_buckets: Vec<f64>,
    /// The monotonic clock the latency is measured on, in seconds:
    /// Python's `time.perf_counter`. Default: the process monotonic clock.
    pub clock: Clock,
}

impl fmt::Debug for PrometheusMiddlewareOptions {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("PrometheusMiddlewareOptions")
            .field("latency_buckets", &self.latency_buckets)
            .finish_non_exhaustive()
    }
}

impl Default for PrometheusMiddlewareOptions {
    fn default() -> Self {
        Self {
            latency_buckets: DEFAULT_LATENCY_BUCKETS.to_vec(),
            clock: crate::core::monotonic_clock(),
        }
    }
}

struct Metrics {
    requests_total: Counter,
    request_duration: Histogram,
    in_progress: Gauge,
    clock: Clock,
}

/// Tracks every request on three series of the shared registry:
/// `http_requests_total{method, path, status}`,
/// `http_request_duration_seconds{method, path}` and
/// `http_requests_in_progress{method}`.
///
/// `path` is the route template (`/orders/{order_id}`), read from axum's
/// [`MatchedPath`], so apply the layer with `Router::layer`, after the
/// routes; a request no route matched is [`UNMATCHED_ROUTE_LABEL`]. `method`
/// is the request method when it is a standard one and
/// [`OTHER_METHOD_LABEL`] otherwise. Neither label takes a value the client
/// chooses, so the series are bounded by routes × methods × statuses. A
/// request whose response future is dropped (the client went away) counts
/// as status `500`, as Python's `finally`.
#[derive(Clone)]
pub struct PrometheusMiddleware {
    metrics: Arc<Metrics>,
}

impl fmt::Debug for PrometheusMiddleware {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("PrometheusMiddleware")
            .finish_non_exhaustive()
    }
}

impl PrometheusMiddleware {
    /// Declare the three series on `registry`.
    ///
    /// # Errors
    ///
    /// [`MetricError`] when the registry already holds them (a second
    /// middleware on the same registry) or the buckets are invalid.
    pub fn new(
        registry: &CollectorRegistry,
        options: PrometheusMiddlewareOptions,
    ) -> Result<Self, MetricError> {
        let requests_total: Counter = Counter::new(
            registry,
            "http_requests_total",
            "HTTP requests by method, route template, and response status.",
            &["method", "path", "status"],
        )?;
        let request_duration: Histogram = Histogram::new(
            registry,
            "http_request_duration_seconds",
            "HTTP request latency by method and route template (seconds).",
            &["method", "path"],
            &options.latency_buckets,
        )?;
        let in_progress: Gauge = Gauge::new(
            registry,
            "http_requests_in_progress",
            "HTTP requests currently being handled.",
            &["method"],
        )?;
        Ok(Self {
            metrics: Arc::new(Metrics {
                requests_total,
                request_duration,
                in_progress,
                clock: options.clock,
            }),
        })
    }
}

impl<S> Layer<S> for PrometheusMiddleware {
    type Service = PrometheusService<S>;

    fn layer(&self, inner: S) -> Self::Service {
        PrometheusService {
            inner,
            metrics: Arc::clone(&self.metrics),
        }
    }
}

/// The service [`PrometheusMiddleware`] wraps around the routes.
#[derive(Clone)]
pub struct PrometheusService<S> {
    inner: S,
    metrics: Arc<Metrics>,
}

impl<S> fmt::Debug for PrometheusService<S> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("PrometheusService")
            .finish_non_exhaustive()
    }
}

struct InFlight {
    metrics: Arc<Metrics>,
    method: &'static str,
    path: String,
    start: f64,
    status: u16,
}

impl Drop for InFlight {
    fn drop(&mut self) {
        let elapsed: f64 = (self.metrics.clock)() - self.start;
        let method: &str = self.method;
        let status: String = self.status.to_string();
        if let Ok(series) = self
            .metrics
            .requests_total
            .labels(&[method, &self.path, &status])
        {
            let _ = series.inc(1.0);
        }
        if let Ok(series) = self.metrics.request_duration.labels(&[method, &self.path]) {
            let _ = series.observe(elapsed);
        }
        if let Ok(series) = self.metrics.in_progress.labels(&[method]) {
            let _ = series.dec(1.0);
        }
    }
}

fn method_label(method: &Method) -> &'static str {
    KNOWN_HTTP_METHODS
        .iter()
        .find(|known| **known == method.as_str())
        .copied()
        .unwrap_or(OTHER_METHOD_LABEL)
}

type BoxFuture<T, E> = Pin<Box<dyn Future<Output = Result<T, E>> + Send>>;

impl<S> Service<Request> for PrometheusService<S>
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
        let method: &'static str = method_label(request.method());
        let path: String = request.extensions().get::<MatchedPath>().map_or_else(
            || UNMATCHED_ROUTE_LABEL.to_owned(),
            |matched| matched.as_str().to_owned(),
        );
        if let Ok(series) = self.metrics.in_progress.labels(&[method]) {
            let _ = series.inc(1.0);
        }
        let start: f64 = (self.metrics.clock)();
        let mut in_flight: InFlight = InFlight {
            metrics: Arc::clone(&self.metrics),
            method,
            path,
            start,
            status: 500,
        };
        let future: S::Future = self.inner.call(request);
        Box::pin(async move {
            let response: Response = future.await?;
            in_flight.status = response.status().as_u16();
            drop(in_flight);
            Ok(response)
        })
    }
}
