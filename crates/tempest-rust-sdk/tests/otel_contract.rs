//! Contract tests: the `otel` feature traces what the Python `[otel]`
//! integration traces.
//!
//! `tests/fixtures/otel.json` is recorded by `scripts/python_otel_fixtures.py`
//! with an `InMemorySpanExporter` on the provider `setup_tracing` returned.
//! Random span ids are labels in order of appearance (`s0`, `s1`...); a
//! trace id is kept only when it came from `traceparent`. The Rust side
//! labels its own spans the same way and compares names, kinds, scopes,
//! parents, attributes, status, events and the JSON log lines.
#![cfg(feature = "otel")]

use std::collections::HashMap;
use std::io::{self, Write};
use std::net::SocketAddr;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, UNIX_EPOCH};

use axum::Router;
use axum::body::Body;
use axum::extract::{ConnectInfo, Path, Request};
use axum::http::{HeaderMap, HeaderValue};
use axum::response::{IntoResponse, Json, Response};
use axum::routing::{get, post};
use fancy_regex::Regex;
use opentelemetry::trace::{
    SpanContext, SpanId, SpanKind, Status, TraceContextExt, TraceFlags, TraceId, TraceState,
};
use opentelemetry::{InstrumentationScope, Key, KeyValue, Value as OtelValue};
use opentelemetry_sdk::Resource;
use opentelemetry_sdk::trace::{
    InMemorySpanExporter, Sampler, SamplingDecision, ShouldSample, SpanData, SpanEvents,
    SpanExporter, SpanLinks,
};
use serde_json::{Map, Value, json};
use tempest_rust_sdk::api::{
    ConsoleSpanExporter, ExceptionHandlerOptions, REQUEST_TRACER, ServerAddress,
    TracingConfigError, TracingOptions, extract_traceparent, register_exception_handlers,
    setup_tracing,
};
use tempest_rust_sdk::core::{JsonFormatter, Timed};
use tempest_rust_sdk::{AppError, NotFoundException};
use tower::ServiceExt;
use tracing_subscriber::Registry;
use tracing_subscriber::layer::SubscriberExt;

const FIXTURES: &str = include_str!("fixtures/otel.json");

const PARENT_TRACE_ID: &str = "0af7651916cd43dd8448eb211c80319c";
const PARENT_SPAN_ID: &str = "b7ad6b7169203331";

fn fixtures() -> Value {
    serde_json::from_str(FIXTURES).expect("fixture JSON")
}

#[derive(Clone, Default)]
struct Capture(Arc<Mutex<Vec<u8>>>);

impl Capture {
    fn take(&self) -> String {
        let mut buffer = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let text: String = String::from_utf8(buffer.clone()).expect("UTF-8");
        buffer.clear();
        text
    }
}

impl Write for Capture {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[derive(Default)]
struct Labels(HashMap<String, String>);

impl Labels {
    fn label(&mut self, span_id: &str) -> String {
        if span_id == PARENT_SPAN_ID {
            return span_id.to_owned();
        }
        let next: String = format!("s{}", self.0.len());
        self.0.entry(span_id.to_owned()).or_insert(next).clone()
    }
}

fn trace_label(trace_id: &str) -> String {
    if trace_id == PARENT_TRACE_ID {
        trace_id.to_owned()
    } else {
        "generated".to_owned()
    }
}

fn otel_json(value: &OtelValue) -> Value {
    match value {
        OtelValue::Bool(flag) => Value::Bool(*flag),
        OtelValue::I64(number) => Value::from(*number),
        OtelValue::F64(number) => Value::from(*number),
        OtelValue::String(text) => Value::from(text.as_str()),
        other => Value::from(other.to_string()),
    }
}

fn key_values(attributes: &[KeyValue]) -> Vec<(String, Value)> {
    attributes
        .iter()
        .map(|pair| (pair.key.as_str().to_owned(), otel_json(&pair.value)))
        .collect()
}

fn ordered(object: &Value) -> Vec<(String, Value)> {
    object
        .as_object()
        .expect("object")
        .iter()
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect()
}

fn kind_name(kind: &SpanKind) -> &'static str {
    match kind {
        SpanKind::Server => "SERVER",
        SpanKind::Client => "CLIENT",
        SpanKind::Producer => "PRODUCER",
        SpanKind::Consumer => "CONSUMER",
        SpanKind::Internal => "INTERNAL",
    }
}

fn describe(span: &SpanData, labels: &mut Labels) -> Value {
    let (status, description): (&str, Value) = match &span.status {
        Status::Unset => ("UNSET", Value::Null),
        Status::Ok => ("OK", Value::Null),
        Status::Error { description } if description.is_empty() => ("ERROR", Value::Null),
        Status::Error { description } => ("ERROR", Value::from(description.as_ref())),
    };
    let span_id: String = labels.label(&span.span_context.span_id().to_string());
    let parent: Value = if span.parent_span_id == SpanId::INVALID {
        Value::Null
    } else {
        Value::from(labels.label(&span.parent_span_id.to_string()))
    };
    json!({
        "name": span.name,
        "kind": kind_name(&span.span_kind),
        "scope": span.instrumentation_scope.name(),
        "trace_id": trace_label(&span.span_context.trace_id().to_string()),
        "span_id": span_id,
        "parent_id": parent,
        "attributes": key_values(&span.attributes),
        "status": status,
        "status_description": description,
        "events": span.events.iter().map(|event| json!({
            "name": event.name,
            "attributes": key_values(&event.attributes),
        })).collect::<Vec<Value>>(),
    })
}

fn python_span(span: &Value) -> Value {
    let mut described: Value = span.clone();
    described["attributes"] = json!(ordered(&span["attributes"]));
    described["events"] = Value::Array(
        span["events"]
            .as_array()
            .expect("events")
            .iter()
            .map(
                |event| json!({"name": event["name"], "attributes": ordered(&event["attributes"])}),
            )
            .collect(),
    );
    described
}

fn log_lines(text: &str, logger: &str, labels: &mut Labels) -> Vec<Vec<(String, Value)>> {
    let duration: Regex = Regex::new(r" [0-9.]+ms$").expect("pattern");
    text.lines()
        .map(|line| serde_json::from_str::<Map<String, Value>>(line).expect("JSON line"))
        .filter(|payload| payload["logger"] == logger)
        .map(|mut payload| {
            payload.shift_remove("timestamp");
            payload.shift_remove("duration_ms");
            let message: String = payload["message"].as_str().expect("message").to_owned();
            payload["message"] = Value::from(duration.replace(&message, " <ms>").into_owned());
            if let Some(trace_id) = payload.get("trace_id").and_then(Value::as_str) {
                let trace: String = trace_label(trace_id);
                let span: String = labels.label(payload["span_id"].as_str().expect("span_id"));
                payload["trace_id"] = Value::from(trace);
                payload["span_id"] = Value::from(span);
            }
            payload.into_iter().collect()
        })
        .collect()
}

fn python_lines(lines: &Value) -> Vec<Vec<(String, Value)>> {
    lines
        .as_array()
        .expect("lines")
        .iter()
        .map(ordered)
        .collect()
}

#[derive(Debug)]
struct ValueError(&'static str);

impl std::fmt::Display for ValueError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.0)
    }
}

async fn item(Path(item_id): Path<i64>) -> Result<Json<Value>, AppError> {
    tracing::info!(target: "svc", "handler");
    Timed::new("service")
        .expect("layer")
        .run("work", async {
            tracing::info!(target: "svc", "inside");
            Ok::<i64, AppError>(1)
        })
        .await?;
    Ok(Json(json!({"id": item_id})))
}

async fn missing() -> Result<(), AppError> {
    Err(NotFoundException {
        message: Some("Item not found".to_owned()),
        ..Default::default()
    }
    .into())
}

async fn fail() -> Response {
    panic!("secret detail")
}

async fn timed_error() -> Json<Value> {
    let outcome: Result<i64, ValueError> = Timed::new("service")
        .expect("layer")
        .run("explode", async { Err(ValueError("kaboom")) })
        .await;
    assert!(outcome.is_err());
    Json(json!({"status": "recovered"}))
}

async fn boom() -> Response {
    panic!("kaboom")
}

async fn echo(Path(name): Path<String>) -> Json<Value> {
    Json(json!({"name": name}))
}

fn routes() -> Router {
    let routes: Router = Router::new()
        .route("/items/{item_id}", get(item))
        .route("/missing", get(missing))
        .route("/fail", post(fail))
        .route("/timed-error", get(timed_error))
        .route("/echo/{name}", get(echo));
    register_exception_handlers(routes, ExceptionHandlerOptions::default())
}

async fn send(app: &Router, case: &Value) -> Response {
    let mut request = Request::builder()
        .method(case["method"].as_str().expect("method"))
        .uri(case["path"].as_str().expect("path"));
    for (name, value) in case["headers"].as_object().expect("headers") {
        request = request.header(name, value.as_str().expect("header"));
    }
    let mut request: Request = request.body(Body::empty()).expect("request");
    request
        .extensions_mut()
        .insert(ConnectInfo(SocketAddr::from(([10, 0, 0, 1], 5000))));
    request.extensions_mut().insert(ServerAddress {
        host: "testserver".to_owned(),
        port: 80,
    });
    app.clone()
        .oneshot(request)
        .await
        .expect("infallible")
        .into_response()
}

#[tokio::test]
async fn requests_timed_calls_and_logs_match_python() {
    let fixtures: Value = fixtures();
    let memory: InMemorySpanExporter = InMemorySpanExporter::default();
    let console: Capture = Capture::default();
    let exporter: InMemorySpanExporter = memory.clone();
    let console_writer: Capture = console.clone();
    let mut options: TracingOptions = TracingOptions::new("svc");
    options.resource_attributes = vec![("deployment.environment".to_owned(), "test".to_owned())];
    options.configure_provider = Some(Box::new(move |builder| {
        builder
            .with_simple_exporter(exporter)
            .with_simple_exporter(ConsoleSpanExporter::with_writer(console_writer))
    }));
    let (app, _provider) = setup_tracing(routes(), options).expect("tracing");

    let logs: Capture = Capture::default();
    let writer: Capture = logs.clone();
    let subscriber =
        Registry::default().with(JsonFormatter::default().layer(move || writer.clone()));
    let _guard: tracing::subscriber::DefaultGuard = tracing::subscriber::set_default(subscriber);

    check_requests(&app, &memory, &logs, &fixtures).await;
    check_outside_request(&memory, &logs, &fixtures).await;
    check_first_resource(&console, &fixtures);
    check_second_call(&memory, &console, &fixtures).await;
}

async fn check_requests(
    app: &Router,
    memory: &InMemorySpanExporter,
    logs: &Capture,
    fixtures: &Value,
) {
    let cases: &Vec<Value> = fixtures["requests"].as_array().expect("requests");
    for case in cases {
        let name: &str = case["name"].as_str().expect("name");
        memory.reset();
        logs.take();
        let response: Response = send(app, case).await;
        assert_eq!(
            u64::from(response.status().as_u16()),
            case["status"],
            "{name}"
        );
        let spans: Vec<SpanData> = memory.get_finished_spans().expect("spans");
        assert!(
            spans.iter().all(|span| !span.name.ends_with(" http send")),
            "D11: no ASGI send spans ({name})"
        );
        let mut labels: Labels = Labels::default();
        let rust: Vec<Value> = spans
            .iter()
            .map(|span| describe(span, &mut labels))
            .collect();
        let mut python: Vec<Value> = case["spans"]
            .as_array()
            .expect("spans")
            .iter()
            .map(python_span)
            .collect();
        if name == "unhandled exception" {
            for span in &mut python {
                if let Some(events) = span["events"].as_array_mut() {
                    for event in events {
                        if let Some(attributes) = event["attributes"].as_array_mut() {
                            for pair in attributes {
                                if pair[0] == "exception.type" && pair[1] == "RuntimeError" {
                                    pair[1] = Value::from("panic");
                                }
                            }
                        }
                    }
                }
            }
        }
        assert_eq!(rust, python, "{name}");
        let text: String = logs.take();
        assert_eq!(
            log_lines(&text, "svc", &mut labels),
            python_lines(&case["logs"]),
            "{name}"
        );
        assert_eq!(
            log_lines(&text, "tempest.timing", &mut labels),
            python_lines(&case["timing_logs"]),
            "{name}"
        );
    }
    assert_eq!(cases.len(), 13);
}

async fn check_outside_request(memory: &InMemorySpanExporter, logs: &Capture, fixtures: &Value) {
    let outside: &Value = &fixtures["timed_outside_request"];
    memory.reset();
    logs.take();
    Timed::new("repository")
        .expect("layer")
        .run("list", async {
            tracing::info!(target: "svc", "standalone");
            Ok::<i64, AppError>(0)
        })
        .await
        .expect("ok");
    let mut labels: Labels = Labels::default();
    let spans: Vec<Value> = memory
        .get_finished_spans()
        .expect("spans")
        .iter()
        .map(|span| describe(span, &mut labels))
        .collect();
    let python: Vec<Value> = outside["spans"]
        .as_array()
        .expect("spans")
        .iter()
        .map(python_span)
        .collect();
    assert_eq!(spans, python);
    let text: String = logs.take();
    assert_eq!(
        log_lines(&text, "svc", &mut labels),
        python_lines(&outside["logs"])
    );
    assert_eq!(
        log_lines(&text, "tempest.timing", &mut labels),
        python_lines(&outside["timing_logs"])
    );
}

fn check_first_resource(console: &Capture, fixtures: &Value) {
    let printed: String = console.take();
    let document: &str = printed.split("\n}\n").next().expect("one span printed");
    let first: Value = serde_json::from_str(&format!("{document}\n}}")).expect("console JSON");
    let mut resource: Map<String, Value> = first["resource"]["attributes"]
        .as_object()
        .expect("resource")
        .clone();
    resource.retain(|key, _| !key.starts_with("telemetry.sdk.") && key != "service.instance.id");
    assert_eq!(Value::Object(resource), fixtures["first_resource"]);
}

async fn check_second_call(memory: &InMemorySpanExporter, console: &Capture, fixtures: &Value) {
    memory.reset();
    let other: Router = Router::new().route("/ping", get(|| async { Json(json!({"pong": "ok"})) }));
    let mut second: TracingOptions = TracingOptions::new("other");
    second.sample_ratio = 0.0;
    let (other, _same) = setup_tracing(other, second).expect("second call");
    let response: Response = send(
        &other,
        &json!({"method": "GET", "path": "/ping", "headers": {"host": "testserver"}}),
    )
    .await;
    assert_eq!(response.status().as_u16(), 200);
    let names: Vec<String> = memory
        .get_finished_spans()
        .expect("spans")
        .iter()
        .map(|span| span.name.to_string())
        .collect();
    assert_eq!(json!(names), fixtures["second_call"]["span_names"]);
    assert_eq!(fixtures["second_call"]["same_provider"], true);
    let printed: String = console.take();
    assert!(
        printed.contains(&format!(
            "\"service.name\": {}",
            fixtures["second_call"]["service_name"]
        )),
        "the first provider (and its resource) is reused"
    );
}

#[test]
fn traceparent_extraction_matches_the_python_propagator() {
    let fixtures: Value = fixtures();
    let cases: &Vec<Value> = fixtures["traceparents"].as_array().expect("traceparents");
    let mut checked: usize = 0;
    for case in cases {
        let header: &str = case["traceparent"].as_str().expect("header");
        let Ok(value) = HeaderValue::from_str(header) else {
            assert!(
                header.contains('\n'),
                "only a newline cannot be a header value: {header:?}"
            );
            continue;
        };
        let mut headers: HeaderMap = HeaderMap::new();
        headers.insert("traceparent", value);
        let context = extract_traceparent(&headers);
        let parent: SpanContext = context.span().span_context().clone();
        let extracted: Value = if parent.is_valid() {
            json!({
                "trace_id": parent.trace_id().to_string(),
                "span_id": parent.span_id().to_string(),
                "sampled": parent.is_sampled(),
                "remote": parent.is_remote(),
            })
        } else {
            Value::Null
        };
        assert_eq!(extracted, case["context"], "{header:?}");
        checked += 1;
    }
    assert_eq!(checked, cases.len() - 1);
    let short: HashMap<String, String> = HashMap::from([(
        "traceparent".to_owned(),
        format!("00-abc-{PARENT_SPAN_ID}-01"),
    )]);
    let sdk_parent = opentelemetry::propagation::TextMapPropagator::extract(
        &opentelemetry_sdk::propagation::TraceContextPropagator::new(),
        &short,
    );
    assert!(
        sdk_parent.span().span_context().is_valid(),
        "D22: the SDK propagator takes a short trace id, the Python one does not"
    );
    assert!(
        extract_traceparent(&HeaderMap::new())
            .span()
            .span_context()
            .trace_id()
            == TraceId::INVALID
    );
}

#[test]
fn the_ratio_sampler_decides_as_python() {
    let fixtures: Value = fixtures();
    let cases: &Vec<Value> = fixtures["sampling"].as_array().expect("sampling");
    for case in cases {
        let ratio: f64 = case["ratio"].as_f64().expect("ratio");
        let trace_id: TraceId =
            TraceId::from_hex(case["trace_id"].as_str().expect("trace id")).expect("hex");
        let sampler: Sampler = Sampler::ParentBased(Box::new(Sampler::TraceIdRatioBased(ratio)));
        let decision: SamplingDecision = sampler
            .should_sample(None, trace_id, "root", &SpanKind::Internal, &[], &[])
            .decision;
        assert_eq!(
            decision == SamplingDecision::RecordAndSample,
            case["sampled"].as_bool().expect("sampled"),
            "ratio {ratio} trace {trace_id}"
        );
    }
    assert_eq!(cases.len(), 32);
}

#[test]
fn the_resource_matches_python() {
    let fixtures: Value = fixtures();
    for case in fixtures["resources"].as_array().expect("resources") {
        let mut options: TracingOptions =
            TracingOptions::new(case["service_name"].as_str().expect("service"));
        if let Some(extra) = case["resource_attributes"].as_object() {
            options.resource_attributes = extra
                .iter()
                .map(|(key, value)| (key.clone(), value.as_str().expect("text").to_owned()))
                .collect();
        }
        let resource: Resource = options.resource();
        let mut attributes: Map<String, Value> = Map::new();
        for (key, value) in &resource {
            if key.as_str().starts_with("telemetry.sdk.") {
                continue;
            }
            let text: String = value.as_str().into_owned();
            let kept: Value = if key.as_str() == "service.instance.id" && text != "pod-1" {
                assert!(uuid::Uuid::parse_str(&text).is_ok(), "{text}");
                Value::from("<uuid4>")
            } else {
                Value::from(text)
            };
            attributes.insert(key.as_str().to_owned(), kept);
        }
        let expected: &Map<String, Value> = case["attributes"].as_object().expect("attributes");
        assert_eq!(&attributes, expected, "{case}");
        assert!(
            resource
                .get(&Key::from_static_str("telemetry.sdk.language"))
                .is_some()
        );
    }
}

#[test]
fn an_invalid_sample_ratio_is_refused_with_the_python_message() {
    let fixtures: Value = fixtures();
    let cases: &Vec<Value> = fixtures["invalid_ratios"].as_array().expect("ratios");
    assert_eq!(cases.len(), 4);
    for case in cases {
        let ratio: f64 = case["ratio"]
            .as_str()
            .expect("ratio")
            .parse()
            .expect("float");
        let mut options: TracingOptions = TracingOptions::new("svc");
        options.sample_ratio = ratio;
        let error: TracingConfigError = setup_tracing(Router::<()>::new(), options)
            .map(|_| ())
            .expect_err("refused");
        assert_eq!(error.to_string(), case["error"].as_str().expect("message"));
    }
}

#[tokio::test]
async fn the_console_exporter_prints_what_python_prints() {
    let fixtures: Value = fixtures();
    let input: &Value = &fixtures["console"]["span"];
    let at = |key: &str| UNIX_EPOCH + Duration::from_nanos(input[key].as_u64().expect("ns"));
    let attributes: Vec<KeyValue> = input["attributes"]
        .as_object()
        .expect("attributes")
        .iter()
        .map(|(key, value)| match value {
            Value::Bool(flag) => KeyValue::new(key.clone(), *flag),
            Value::Number(number) if number.is_i64() => {
                KeyValue::new(key.clone(), number.as_i64().expect("int"))
            }
            Value::Number(number) => KeyValue::new(key.clone(), number.as_f64().expect("float")),
            other => KeyValue::new(key.clone(), other.as_str().expect("text").to_owned()),
        })
        .collect();
    let mut events: SpanEvents = SpanEvents::default();
    for event in input["events"].as_array().expect("events") {
        events.events.push(opentelemetry::trace::Event::new(
            event["name"].as_str().expect("name").to_owned(),
            UNIX_EPOCH + Duration::from_nanos(event["timestamp_ns"].as_u64().expect("ns")),
            event["attributes"]
                .as_object()
                .expect("attributes")
                .iter()
                .map(|(key, value)| {
                    KeyValue::new(key.clone(), value.as_str().expect("text").to_owned())
                })
                .collect(),
            0,
        ));
    }
    let span: SpanData = SpanData {
        span_context: SpanContext::new(
            TraceId::from_hex(input["trace_id"].as_str().expect("trace")).expect("hex"),
            SpanId::from_hex(input["span_id"].as_str().expect("span")).expect("hex"),
            TraceFlags::SAMPLED,
            false,
            TraceState::default(),
        ),
        parent_span_id: SpanId::from_hex(input["parent_id"].as_str().expect("parent"))
            .expect("hex"),
        parent_span_is_remote: true,
        span_kind: SpanKind::Internal,
        name: input["name"].as_str().expect("name").to_owned().into(),
        start_time: at("start_time_ns"),
        end_time: at("end_time_ns"),
        attributes,
        dropped_attributes_count: 0,
        events,
        links: SpanLinks::default(),
        status: Status::error(
            input["status_description"]
                .as_str()
                .expect("description")
                .to_owned(),
        ),
        instrumentation_scope: InstrumentationScope::builder("tempest.timing").build(),
    };
    let resource: Resource = Resource::builder_empty()
        .with_attributes(input["resource"].as_object().expect("resource").iter().map(
            |(key, value)| KeyValue::new(key.clone(), value.as_str().expect("text").to_owned()),
        ))
        .build();
    let capture: Capture = Capture::default();
    let mut exporter: ConsoleSpanExporter = ConsoleSpanExporter::with_writer(capture.clone());
    exporter.set_resource(&resource);
    exporter.export(vec![span]).await.expect("export");
    assert_eq!(
        capture.take(),
        fixtures["console"]["output"].as_str().expect("output")
    );
}

#[tokio::test]
async fn the_console_resource_is_sorted_by_key() {
    let capture: Capture = Capture::default();
    let provider = opentelemetry_sdk::trace::SdkTracerProvider::builder()
        .with_resource(
            Resource::builder_empty()
                .with_attributes([KeyValue::new("zeta", "1"), KeyValue::new("alpha", "2")])
                .build(),
        )
        .with_simple_exporter(ConsoleSpanExporter::with_writer(capture.clone()))
        .build();
    drop(opentelemetry::trace::Tracer::start(
        &opentelemetry::trace::TracerProvider::tracer(&provider, "t"),
        "s",
    ));
    let printed: String = capture.take();
    let alpha: usize = printed.find("\"alpha\"").expect("alpha");
    let zeta: usize = printed.find("\"zeta\"").expect("zeta");
    assert!(alpha < zeta, "D11: resource attributes in key order");
}

#[tokio::test]
async fn a_panic_that_reaches_the_layer_is_an_exception_event() {
    use tempest_rust_sdk::api::OpenTelemetryMiddleware;

    let memory: InMemorySpanExporter = InMemorySpanExporter::default();
    let provider = opentelemetry_sdk::trace::SdkTracerProvider::builder()
        .with_simple_exporter(memory.clone())
        .build();
    let app: Router = Router::new()
        .route("/boom", get(boom))
        .layer(OpenTelemetryMiddleware::new(&provider));
    let outcome = tokio::spawn(async move {
        app.oneshot(
            Request::builder()
                .uri("/boom")
                .body(Body::empty())
                .expect("request"),
        )
        .await
    })
    .await;
    assert!(outcome.is_err(), "the panic unwinds on");
    let spans: Vec<SpanData> = memory.get_finished_spans().expect("spans");
    assert_eq!(spans.len(), 1);
    assert_eq!(spans[0].name, "GET /boom");
    assert_eq!(spans[0].instrumentation_scope.name(), REQUEST_TRACER);
    assert!(matches!(spans[0].status, Status::Error { .. }));
    assert_eq!(
        key_values(&spans[0].events[0].attributes),
        vec![
            ("exception.type".to_owned(), json!("panic")),
            ("exception.message".to_owned(), json!("kaboom")),
            ("exception.escaped".to_owned(), json!("False")),
        ]
    );
    assert!(
        spans[0]
            .attributes
            .iter()
            .any(|pair| pair.key.as_str() == "http.host" && pair.value.as_str() == "0.0.0.0"),
        "without ServerAddress the host is Python's fallback"
    );
}
