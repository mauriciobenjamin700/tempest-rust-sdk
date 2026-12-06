//! OpenTelemetry distributed tracing: the Python `api/tracing.py`, behind
//! the `otel` feature.
//!
//! [`setup_tracing`] installs a global tracer provider (resource, sampler,
//! OTLP or console exporter) and wraps the router in
//! [`OpenTelemetryMiddleware`], the request span the Python
//! `FastAPIInstrumentor` attaches. [`Timed`](crate::core::Timed) spans and
//! the `trace_id` / `span_id` of [`JsonFormatter`](crate::core::JsonFormatter)
//! come with the same feature.

mod console;
mod middleware;
mod propagation;

use std::fmt;
use std::sync::{Mutex, PoisonError};

use axum::Router;
use opentelemetry::{KeyValue, global};
use opentelemetry_otlp::WithExportConfig as _;
use opentelemetry_otlp::WithTonicConfig as _;
use opentelemetry_otlp::tonic_types::transport::ClientTlsConfig;
use opentelemetry_sdk::Resource;
use opentelemetry_sdk::trace::{Sampler, SdkTracerProvider, TracerProviderBuilder};

pub use console::ConsoleSpanExporter;
pub use middleware::{OpenTelemetryMiddleware, OpenTelemetryService, REQUEST_TRACER};
pub use propagation::extract_traceparent;

/// A function that receives the tracer provider builder before
/// [`setup_tracing`] builds it: add a span processor, an id generator or
/// span limits.
///
/// Python returns a provider that still accepts `add_span_processor`; the
/// Rust provider is closed once built, so the hook runs before.
pub type ProviderHook = Box<dyn FnOnce(TracerProviderBuilder) -> TracerProviderBuilder + Send>;

/// The keyword arguments of [`setup_tracing`], with the Python defaults.
///
/// `sqlalchemy_engine` and `instrument_httpx` are not here: the database
/// layer is `SeaORM` and the crate has no HTTP client yet.
pub struct TracingOptions {
    /// Logical service name, the `service.name` resource attribute: how the
    /// service shows up in Jaeger, Tempo or Honeycomb.
    pub service_name: String,
    /// OTLP/gRPC collector endpoint (`"http://otel-collector:4317"`).
    /// `None` (default) installs a [`ConsoleSpanExporter`] instead, for
    /// local debugging without a collector.
    pub otlp_endpoint: Option<String>,
    /// Head-based sampling ratio in `[0, 1]`; `1.0` (default) traces every
    /// request, `0.1` about one in ten. A sampled parent from `traceparent`
    /// decides for its children.
    pub sample_ratio: f64,
    /// Extra resource attributes merged over `service.name`, in order
    /// (`("deployment.environment", "prod")`). A `service.name` here wins.
    pub resource_attributes: Vec<(String, String)>,
    /// Plaintext gRPC channel when `true` (default), typical for an
    /// in-cluster collector. An `https://` endpoint always uses TLS.
    /// Ignored without `otlp_endpoint`.
    pub insecure: bool,
    /// Runs on the provider builder before it is built.
    pub configure_provider: Option<ProviderHook>,
}

impl Default for TracingOptions {
    fn default() -> Self {
        Self {
            service_name: String::new(),
            otlp_endpoint: None,
            sample_ratio: 1.0,
            resource_attributes: Vec::new(),
            insecure: true,
            configure_provider: None,
        }
    }
}

impl fmt::Debug for TracingOptions {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("TracingOptions")
            .field("service_name", &self.service_name)
            .field("otlp_endpoint", &self.otlp_endpoint)
            .field("sample_ratio", &self.sample_ratio)
            .field("resource_attributes", &self.resource_attributes)
            .field("insecure", &self.insecure)
            .field("configure_provider", &self.configure_provider.is_some())
            .finish()
    }
}

impl TracingOptions {
    /// Options for `service_name`, every other field at its default.
    #[must_use]
    pub fn new(service_name: &str) -> Self {
        Self {
            service_name: service_name.to_owned(),
            ..Self::default()
        }
    }

    /// The resource every span carries: the SDK's own attributes
    /// (`telemetry.sdk.*`, `OTEL_RESOURCE_ATTRIBUTES`), a random
    /// `service.instance.id` as the Python SDK adds, then `service.name`
    /// and [`resource_attributes`](Self::resource_attributes), the later
    /// key winning.
    ///
    /// ```
    /// use tempest_rust_sdk::api::TracingOptions;
    /// use tempest_rust_sdk::api::opentelemetry::Key;
    ///
    /// let mut options: TracingOptions = TracingOptions::new("orders");
    /// options.resource_attributes.push(("deployment.environment".to_owned(), "prod".to_owned()));
    /// let resource = options.resource();
    /// assert_eq!(resource.get(&Key::from_static_str("service.name")).unwrap().as_str(), "orders");
    /// assert!(resource.get(&Key::from_static_str("service.instance.id")).is_some());
    /// ```
    #[must_use]
    pub fn resource(&self) -> Resource {
        let mut attributes: Vec<KeyValue> = vec![
            KeyValue::new("service.instance.id", uuid::Uuid::new_v4().to_string()),
            KeyValue::new("service.name", self.service_name.clone()),
        ];
        attributes.extend(
            self.resource_attributes
                .iter()
                .map(|(key, value)| KeyValue::new(key.clone(), value.clone())),
        );
        Resource::builder().with_attributes(attributes).build()
    }
}

/// Why [`setup_tracing`] refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TracingConfigError {
    /// `sample_ratio` is outside `[0, 1]` (or `NaN`): Python's
    /// `ValueError`.
    SampleRatio,
    /// The OTLP exporter could not be built (no Tokio runtime, bad
    /// endpoint): the exporter's message.
    Exporter(String),
}

impl fmt::Display for TracingConfigError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::SampleRatio => formatter.write_str("sample_ratio must be between 0.0 and 1.0"),
            Self::Exporter(message) => formatter.write_str(message),
        }
    }
}

impl std::error::Error for TracingConfigError {}

static PROVIDER: Mutex<Option<SdkTracerProvider>> = Mutex::new(None);

/// Install OpenTelemetry tracing and wrap `app` in the request span.
///
/// Builds a tracer provider with [`TracingOptions::resource`], the sampler
/// `ParentBased(TraceIdRatioBased(sample_ratio))` and a batch exporter
/// (OTLP/gRPC to `otlp_endpoint`, or [`ConsoleSpanExporter`]), installs it
/// as the global provider (the one [`Timed`](crate::core::Timed) spans use)
/// and returns `app` with an outermost [`OpenTelemetryMiddleware`].
///
/// One provider per process: when a call already installed one, it is
/// reused and `options` are ignored, as Python reuses an existing
/// `TracerProvider`. Call it last, after the other layers, so the request
/// span covers them; the OTLP exporter needs a running Tokio runtime.
///
/// ```
/// use axum::Router;
/// use axum::routing::get;
/// use tempest_rust_sdk::api::{TracingOptions, setup_tracing};
///
/// let app: Router = Router::new().route("/items/{id}", get(|| async { "ok" }));
/// let (app, provider) = setup_tracing(app, TracingOptions::new("orders")).unwrap();
/// # let _ = (app, provider);
/// ```
///
/// # Errors
///
/// [`TracingConfigError`] when the ratio is out of range or the exporter
/// cannot be built.
pub fn setup_tracing<S>(
    app: Router<S>,
    options: TracingOptions,
) -> Result<(Router<S>, SdkTracerProvider), TracingConfigError>
where
    S: Clone + Send + Sync + 'static,
{
    if !(0.0..=1.0).contains(&options.sample_ratio) {
        return Err(TracingConfigError::SampleRatio);
    }
    let mut installed = PROVIDER.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(existing) = installed.as_ref() {
        return Ok((
            app.layer(OpenTelemetryMiddleware::new(existing)),
            existing.clone(),
        ));
    }
    let provider: SdkTracerProvider = build_provider(options)?;
    global::set_tracer_provider(provider.clone());
    *installed = Some(provider.clone());
    Ok((app.layer(OpenTelemetryMiddleware::new(&provider)), provider))
}

fn build_provider(mut options: TracingOptions) -> Result<SdkTracerProvider, TracingConfigError> {
    let sampler: Sampler =
        Sampler::ParentBased(Box::new(Sampler::TraceIdRatioBased(options.sample_ratio)));
    let mut builder: TracerProviderBuilder = SdkTracerProvider::builder()
        .with_resource(options.resource())
        .with_sampler(sampler);
    builder = match &options.otlp_endpoint {
        None => builder.with_batch_exporter(ConsoleSpanExporter::new()),
        Some(endpoint) => {
            let (target, tls): (String, bool) = otlp_target(endpoint, options.insecure);
            let scheme: &str = if tls { "https" } else { "http" };
            let mut exporter = opentelemetry_otlp::SpanExporter::builder()
                .with_tonic()
                .with_endpoint(format!("{scheme}://{target}"));
            if tls {
                exporter = exporter.with_tls_config(ClientTlsConfig::new().with_native_roots());
            }
            let exporter: opentelemetry_otlp::SpanExporter = exporter
                .build()
                .map_err(|error| TracingConfigError::Exporter(error.to_string()))?;
            builder.with_batch_exporter(exporter)
        }
    };
    if let Some(hook) = options.configure_provider.take() {
        builder = hook(builder);
    }
    Ok(builder.build())
}

/// Where the Python `OTLPSpanExporter` connects, and whether with TLS.
///
/// An `https` scheme forces TLS; otherwise `insecure` decides. The channel
/// target is the URL's authority (`host:port`) when it parses as
/// `scheme://authority`, and the whole string otherwise.
fn otlp_target(endpoint: &str, insecure: bool) -> (String, bool) {
    let (scheme, rest): (&str, &str) = match endpoint.split_once(':') {
        Some((scheme, rest))
            if !scheme.is_empty()
                && scheme.chars().all(|character| {
                    character.is_ascii_alphanumeric() || "+-.".contains(character)
                })
                && scheme.starts_with(|character: char| character.is_ascii_alphabetic()) =>
        {
            (scheme, rest)
        }
        _ => ("", endpoint),
    };
    let scheme: String = scheme.to_ascii_lowercase();
    let tls: bool = scheme == "https" || !insecure;
    let authority: &str = rest.strip_prefix("//").map_or("", |after| {
        after.split(['/', '?', '#']).next().unwrap_or("")
    });
    let target: String = if authority.is_empty() {
        endpoint.to_owned()
    } else {
        authority.to_owned()
    };
    (target, tls)
}

#[cfg(test)]
mod tests {
    use opentelemetry::trace::{Span as _, Tracer as _, TracerProvider as _};
    use opentelemetry_sdk::trace::{InMemorySpanExporter, SdkTracerProvider};
    use serde_json::Value;

    use super::{TracingOptions, build_provider, otlp_target};

    fn recorded_roots(ratio: f64) -> usize {
        let memory: InMemorySpanExporter = InMemorySpanExporter::default();
        let exporter: InMemorySpanExporter = memory.clone();
        let mut options: TracingOptions = TracingOptions::new("svc");
        options.sample_ratio = ratio;
        options.configure_provider = Some(Box::new(move |builder| {
            builder.with_simple_exporter(exporter)
        }));
        let provider: SdkTracerProvider = build_provider(options).expect("provider");
        let tracer = provider.tracer("t");
        for _ in 0..20 {
            tracer.start("root").end();
        }
        memory.get_finished_spans().expect("spans").len()
    }

    #[test]
    fn the_sample_ratio_reaches_the_root_sampler() {
        assert_eq!(recorded_roots(1.0), 20);
        assert_eq!(recorded_roots(0.0), 0);
    }

    const FIXTURES: &str = include_str!("../../../tests/fixtures/otel.json");

    #[test]
    fn the_otlp_target_is_pythons() {
        let fixtures: Value = serde_json::from_str(FIXTURES).expect("fixture JSON");
        let cases: &Vec<Value> = fixtures["otlp_targets"].as_array().expect("targets");
        assert!(!cases.is_empty());
        for case in cases {
            let endpoint: &str = case["endpoint"].as_str().expect("endpoint");
            let insecure: bool = case["insecure"].as_bool().expect("insecure");
            let (target, tls): (String, bool) = otlp_target(endpoint, insecure);
            assert_eq!(
                target,
                case["target"].as_str().expect("target"),
                "{endpoint} insecure={insecure}"
            );
            assert_eq!(
                tls,
                case["tls"].as_bool().expect("tls"),
                "{endpoint} insecure={insecure}"
            );
        }
    }
}
