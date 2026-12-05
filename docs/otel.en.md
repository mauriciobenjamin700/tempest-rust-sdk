# Tracing (OpenTelemetry)

The `request_id` correlates **logs**; OpenTelemetry correlates **spans**.
With the `otel` feature, a trace follows the request from the client down to
the last layer of the service, and every log line written on the way carries
the `trace_id` and `span_id` of the span it was born in. It is the `[otel]`
extra of `tempest-fastapi-sdk`, with the same span names, the same
attributes and the same `traceparent`.

```toml
[dependencies]
tempest-rust-sdk = { version = "0.1", features = ["otel"] }
```

The `otel` feature turns `api` on too. The OpenTelemetry crates are
re-exported (`tempest_rust_sdk::api::opentelemetry` and
`tempest_rust_sdk::api::opentelemetry_sdk`), at the version the SDK uses.

## Turning tracing on

`setup_tracing` builds the tracer provider, installs it as the global
provider and returns the router wrapped in the request span:

```rust
use axum::Router;
use axum::routing::get;
use tempest_rust_sdk::api::{
    ExceptionHandlerOptions, TracingOptions, register_exception_handlers, setup_tracing,
};

let routes: Router = Router::new().route("/items/{item_id}", get(|| async { "ok" }));
let app: Router = register_exception_handlers(routes, ExceptionHandlerOptions::default());

let mut options: TracingOptions = TracingOptions::new("orders");
options.resource_attributes.push(("deployment.environment".to_owned(), "prod".to_owned()));
let (app, provider) = setup_tracing(app, options).unwrap();
# let _ = (app, provider);
```

What it installs:

- **Resource**: `service.name` (how the service shows up in Jaeger, Tempo or
  Honeycomb), a random `service.instance.id`, the SDK attributes
  (`telemetry.sdk.*`, `OTEL_RESOURCE_ATTRIBUTES`) and your
  `resource_attributes`, which win.
- **Sampler**: `ParentBased(TraceIdRatioBased(sample_ratio))`. `1.0`
  (default) records every request, `0.1` about one in ten; a parent from
  `traceparent` decides for its children. Outside `[0, 1]` it is
  `TracingConfigError::SampleRatio`, with the Python message:
  `sample_ratio must be between 0.0 and 1.0`.
- **Exporter**: without `otlp_endpoint`, the `ConsoleSpanExporter`, which
  prints each span to stdout in the Python format. For debugging without a
  collector.

!!! tip "Call it last"
    The `OpenTelemetryMiddleware` becomes the outermost layer of the router
    at the moment of the call. Call `setup_tracing` after the other layers
    (`register_exception_handlers`, access log, CORS) so the span covers all
    of them.

One provider per process, as in Python: a second call reuses the provider of
the first and ignores the new options, but still wraps the router it got.

## The request span

Each request opens a `SERVER` span under the scope
`opentelemetry.instrumentation.fastapi`, the name Python's
`FastAPIInstrumentor` uses: a dashboard that filters by scope sees both SDKs.

- **Name**: `"<METHOD> <route>"`, with the route template
  (`GET /items/{item_id}`). Without a matched route, the method alone
  (`GET`); a method outside the HTTP list becomes `HTTP`.
- **Parent**: the request's W3C `traceparent` (`extract_traceparent`, with
  the Python propagator's rules: lowercase hex, zero id refused, version `ff`
  refused). Without a valid parent, a new trace starts.
- **Attributes**: the HTTP conventions Python records by default:
  `http.scheme`, `http.host`, `net.host.port`, `http.flavor`, `http.target`
  (decoded path), `http.url` (user and password become `REDACTED:REDACTED`,
  and `sig`, `Signature`, `AWSAccessKeyId` and `X-Goog-Signature` become
  `REDACTED`), `http.method`, `http.server_name`, `http.user_agent`,
  `user_agent.synthetic.type` (`bot` or `test`), `net.peer.ip`,
  `net.peer.port`, `http.route` and `http.status_code`.
- **Status**: a `5xx` marks the span `ERROR`; a `4xx` does not.

`http.host` and `net.host.port` come from the address the server listens on,
the `ServerAddress` that `run_server` puts on every request (ASGI's
`scope["server"]`). Without it, `0.0.0.0` and `80` apply, Python's default.
`net.peer.*` comes from `ConnectInfo<SocketAddr>`, which `run_server` also
provides.

## Layer spans

With the feature on, `Timed::run` opens a child span `"<layer>.<op>"` under
the scope `tempest.timing`, with `tempest.layer` and `tempest.op`. An `Err`
records the `exception` event (`exception.type`, `exception.message`) and the
`ERROR` status `"<Type>: <message>"`:

```rust
use tempest_rust_sdk::core::Timed;

#[derive(Debug)]
struct OutOfStock;

impl std::fmt::Display for OutOfStock {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("sku A-1 is out of stock")
    }
}

# tokio::runtime::Builder::new_current_thread().build().unwrap().block_on(async {
let service: Timed = Timed::new("service").unwrap();
let reserved: Result<(), OutOfStock> = service.run("reserve", async { Err(OutOfStock) }).await;
assert!(reserved.is_err());
# });
```

The error needs `Display`: it is the `str(exc)` Python records as
`exception.message`.

## `trace_id` and `span_id` in the log

`JsonFormatter` adds `trace_id` (32 hex) and `span_id` (16 hex) right after
`request_id` when a valid, recorded span is active. A line written inside the
handler carries the request span; one written inside `Timed::run`, the layer
span:

```json
{"timestamp": "2026-12-05T12:00:00.123456Z", "level": "INFO", "logger": "svc", "message": "handler", "trace_id": "0af7651916cd43dd8448eb211c80319c", "span_id": "53995c3f42cd8ad8"}
```

A span the sampler dropped, or a process without `setup_tracing`, writes
neither key, as in Python.

!!! note "The context is OpenTelemetry's, not `tracing`'s"
    The active span lives in OpenTelemetry's `Context`, which the middleware
    and `Timed` attach while the future runs. A `tokio::spawn` does not
    inherit it: carry it with `opentelemetry::context::FutureExt::with_context`.

## Exporting to a collector

With `otlp_endpoint`, spans leave over OTLP/gRPC in batches. An `https://`
endpoint always uses TLS (system roots); otherwise `insecure: true`
(default) is plaintext, the usual for an in-cluster collector. The exporter
needs a running Tokio runtime:

```rust,no_run
use axum::Router;
use tempest_rust_sdk::api::{ServerOptions, TracingOptions, run_server, setup_tracing};

#[tokio::main]
async fn main() -> std::io::Result<()> {
    let mut options: TracingOptions = TracingOptions::new("orders");
    options.otlp_endpoint = Some("http://otel-collector:4317".to_owned());
    options.sample_ratio = 0.1;
    let (app, provider) = setup_tracing(Router::new(), options).expect("tracing");
    run_server(app, &ServerOptions::default()).await?;
    let _ = provider.shutdown();
    Ok(())
}
```

!!! warning "Shut the provider down"
    The batch exporter keeps spans in memory. Call `provider.shutdown()`
    after the server stops, or the last spans are lost; Python does it in an
    `atexit` hook.

## Testing with an in-memory exporter

The Rust provider is closed once built, so what Python does afterwards with
`provider.add_span_processor(...)` goes in before, through
`configure_provider`. With `opentelemetry_sdk` and its `testing` feature in
your `dev-dependencies`:

```rust
use axum::Router;
use tempest_rust_sdk::api::opentelemetry_sdk::trace::InMemorySpanExporter;
use tempest_rust_sdk::api::{TracingOptions, setup_tracing};

let memory: InMemorySpanExporter = InMemorySpanExporter::default();
let exporter: InMemorySpanExporter = memory.clone();
let mut options: TracingOptions = TracingOptions::new("orders");
options.configure_provider = Some(Box::new(move |builder| builder.with_simple_exporter(exporter)));
let app: Router = Router::new();
let (app, _provider) = setup_tracing(app, options).unwrap();
# let _ = app;
assert!(memory.get_finished_spans().unwrap().is_empty());
```

## Different from Python

| Where | Python | Rust |
| --- | --- | --- |
| `setup_tracing` | Takes the `app`, instruments it in place and returns the provider; warns (`RuntimeWarning`) when called from the lifespan. | Takes the `Router` and returns `(Router, SdkTracerProvider)`; the router is a value, so there is no "too late". Extra processors go in through `configure_provider`. |
| `http send` / `http receive` spans | Two `INTERNAL` spans per request, one per ASGI event. | Not there: tower has no ASGI events. |
| End of the request span | After the last body chunk. | When the response (head) comes back; a long stream is left out of the duration. |
| Propagator | The global one (`OTEL_PROPAGATORS`, default `tracecontext,baggage`). | Always the W3C `traceparent`, with the Python rules; `baggage` is not read. |
| `exception` event | With `exception.stacktrace`; the type carries the module outside builtins. | No stacktrace; the type is the short Rust type name. A panic that reaches the layer is `exception.type = "panic"`. |
| `ConsoleSpanExporter` | Resource attributes in insertion order. | In key order: the Rust SDK's resource is a hash map. `telemetry.sdk.language` is `rust`. |

## Not here yet

- `sqlalchemy_engine` and `instrument_sqlalchemy_engine`: SeaORM has no
  OpenTelemetry instrumentation of its queries.
- `instrument_httpx`: the crate has no HTTP client yet.
- Tracing of `genai` and `queue`: comes with those modules.

## Recap

- `setup_tracing(app, TracingOptions::new("svc"))`, last, turns on the
  global provider and the `SERVER` span of each request.
- The parent comes from `traceparent`; name, attributes and status are
  Python's.
- `Timed::run` opens the layer span; the error becomes an `exception` event.
- Every `JsonFormatter` line inside a recorded span carries `trace_id` and
  `span_id`.
- Without `otlp_endpoint`, spans go to stdout; with it, to the collector.
  Call `provider.shutdown()` at the end.
