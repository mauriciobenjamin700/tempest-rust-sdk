//! `make_prometheus_registry`, `make_prometheus_router` and
//! `BusinessMetrics`.

use std::collections::HashMap;
use std::fmt;
use std::sync::{Mutex, PoisonError};

use axum::Router;
use axum::http::header::CONTENT_TYPE;
use axum::routing::get;

use super::exposition::CONTENT_TYPE_LATEST;
use super::registry::{CollectorRegistry, Counter, DEFAULT_BUCKETS, Gauge, Histogram, MetricError};

/// A fresh registry, decoupled from any process-wide default so tests do
/// not share series: share it between the [`PrometheusMiddleware`](super::PrometheusMiddleware),
/// your own metrics and [`make_prometheus_router`].
#[must_use]
pub fn make_prometheus_registry() -> CollectorRegistry {
    CollectorRegistry::new()
}

/// The keyword arguments of Python's `make_prometheus_router`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrometheusRouterOptions {
    /// The endpoint path. Default `/metrics`.
    pub path: String,
}

impl Default for PrometheusRouterOptions {
    fn default() -> Self {
        Self {
            path: "/metrics".to_owned(),
        }
    }
}

/// `GET <path>`: the registry in the Prometheus text format.
///
/// The endpoint is **open by default**, and metric labels leak the route
/// structure. Gate it with a header check on the returned router, as
/// Python's `dependencies=`:
///
/// ```
/// use axum::Router;
/// use tempest_rust_sdk::api::{
///     PrometheusRouterOptions, TokenAuth, TokenOptions, make_prometheus_registry,
///     make_prometheus_router,
/// };
///
/// let gate = TokenAuth::new("scrape-secret", TokenOptions::default()).unwrap();
/// let metrics: Router = make_prometheus_router(make_prometheus_registry(), &PrometheusRouterOptions::default())
///     .route_layer(gate);
/// ```
pub fn make_prometheus_router(
    registry: CollectorRegistry,
    options: &PrometheusRouterOptions,
) -> Router {
    Router::new().route(
        &options.path,
        get(move || {
            let registry: CollectorRegistry = registry.clone();
            async move {
                (
                    [(CONTENT_TYPE, CONTENT_TYPE_LATEST)],
                    registry.generate_latest(),
                )
            }
        }),
    )
}

#[derive(Clone)]
enum Cached {
    Counter(Counter),
    Gauge(Gauge),
    Histogram(Histogram),
}

impl Cached {
    const fn kind(&self) -> &'static str {
        match self {
            Self::Counter(_) => "counter",
            Self::Gauge(_) => "gauge",
            Self::Histogram(_) => "histogram",
        }
    }
}

/// The keyword arguments of Python's `BusinessMetrics`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BusinessMetricsOptions {
    /// Prefix of every metric name (`"shop"` makes `shop_orders_total`).
    pub namespace: String,
}

/// A factory of application metrics on the shared registry, so they show
/// up on the same `/metrics` as the request series.
///
/// Creation is de-duplicated by full name: asking again for a name returns
/// the same metric instead of failing with `Duplicated timeseries`.
///
/// ```
/// use tempest_rust_sdk::api::{BusinessMetrics, BusinessMetricsOptions, make_prometheus_registry};
///
/// let registry = make_prometheus_registry();
/// let metrics = BusinessMetrics::new(&registry, BusinessMetricsOptions { namespace: "shop".to_owned() });
/// let orders = metrics.counter("orders_total", "Orders placed", &["status"]).unwrap();
/// orders.labels(&["paid"]).unwrap().inc(1.0).unwrap();
/// assert!(registry.generate_latest().contains("shop_orders_total{status=\"paid\"} 1.0\n"));
/// ```
pub struct BusinessMetrics {
    registry: CollectorRegistry,
    /// The prefix applied to every metric name.
    pub namespace: String,
    metrics: Mutex<HashMap<String, Cached>>,
}

impl fmt::Debug for BusinessMetrics {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("BusinessMetrics")
            .field("namespace", &self.namespace)
            .finish_non_exhaustive()
    }
}

impl BusinessMetrics {
    /// Bind the factory to `registry`.
    #[must_use]
    pub fn new(registry: &CollectorRegistry, options: BusinessMetricsOptions) -> Self {
        Self {
            registry: registry.clone(),
            namespace: options.namespace,
            metrics: Mutex::new(HashMap::new()),
        }
    }

    fn full_name(&self, name: &str) -> String {
        if self.namespace.is_empty() {
            name.to_owned()
        } else {
            format!("{}_{name}", self.namespace)
        }
    }

    fn get_or_create(
        &self,
        name: &str,
        expected: &'static str,
        create: impl FnOnce(&str) -> Result<Cached, MetricError>,
    ) -> Result<Cached, MetricError> {
        let full: String = self.full_name(name);
        let mut metrics = self.metrics.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(cached) = metrics.get(&full) {
            if cached.kind() != expected {
                return Err(MetricError::new(format!(
                    "{full} is already registered as a {}, not a {expected}",
                    cached.kind()
                )));
            }
            return Ok(cached.clone());
        }
        let metric: Cached = create(&full)?;
        metrics.insert(full, metric.clone());
        Ok(metric)
    }

    /// Register, or fetch, a counter.
    ///
    /// # Errors
    ///
    /// [`MetricError`] when the name is refused, clashes with another
    /// metric of the registry, or already names a gauge or histogram of
    /// this factory.
    pub fn counter(
        &self,
        name: &str,
        documentation: &str,
        labelnames: &[&str],
    ) -> Result<Counter, MetricError> {
        match self.get_or_create(name, "counter", |full| {
            Counter::new(&self.registry, full, documentation, labelnames).map(Cached::Counter)
        })? {
            Cached::Counter(counter) => Ok(counter),
            Cached::Gauge(_) | Cached::Histogram(_) => unreachable!("kind checked"),
        }
    }

    /// Register, or fetch, a gauge.
    ///
    /// # Errors
    ///
    /// As [`counter`](Self::counter).
    pub fn gauge(
        &self,
        name: &str,
        documentation: &str,
        labelnames: &[&str],
    ) -> Result<Gauge, MetricError> {
        match self.get_or_create(name, "gauge", |full| {
            Gauge::new(&self.registry, full, documentation, labelnames).map(Cached::Gauge)
        })? {
            Cached::Gauge(gauge) => Ok(gauge),
            Cached::Counter(_) | Cached::Histogram(_) => unreachable!("kind checked"),
        }
    }

    /// Register, or fetch, a histogram. `buckets` defaults to
    /// [`DEFAULT_BUCKETS`].
    ///
    /// # Errors
    ///
    /// As [`counter`](Self::counter), plus invalid buckets.
    pub fn histogram(
        &self,
        name: &str,
        documentation: &str,
        labelnames: &[&str],
        buckets: Option<&[f64]>,
    ) -> Result<Histogram, MetricError> {
        match self.get_or_create(name, "histogram", |full| {
            Histogram::new(
                &self.registry,
                full,
                documentation,
                labelnames,
                buckets.unwrap_or(&DEFAULT_BUCKETS),
            )
            .map(Cached::Histogram)
        })? {
            Cached::Histogram(histogram) => Ok(histogram),
            Cached::Counter(_) | Cached::Gauge(_) => unreachable!("kind checked"),
        }
    }
}
