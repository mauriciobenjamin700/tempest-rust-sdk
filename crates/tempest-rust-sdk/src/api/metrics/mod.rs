//! Prometheus metrics: the `/metrics` endpoint, the request middleware and
//! a factory of application metrics, behind the `prometheus` feature.
//!
//! Port of `tempest_fastapi_sdk.api.routers.metrics`. The text format is
//! written here, not by a metrics crate: it has to be `prometheus_client`'s
//! byte for byte, `_created` series and Python float formatting included
//! (D43).

mod business;
mod exposition;
mod middleware;
mod registry;

pub use business::{
    BusinessMetrics, BusinessMetricsOptions, PrometheusRouterOptions, make_prometheus_registry,
    make_prometheus_router,
};
pub use exposition::CONTENT_TYPE_LATEST;
pub use middleware::{
    DEFAULT_LATENCY_BUCKETS, OTHER_METHOD_LABEL, PrometheusMiddleware, PrometheusMiddlewareOptions,
    PrometheusService, UNMATCHED_ROUTE_LABEL,
};
pub use registry::{CollectorRegistry, Counter, DEFAULT_BUCKETS, Gauge, Histogram, MetricError};
