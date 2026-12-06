//! Contract tests: the Prometheus middleware, router and exposition answer
//! as the Python ones, byte for byte.
//!
//! `tests/fixtures/metrics.json` is recorded by
//! `scripts/python_metrics_fixtures.py` with both clocks scripted; the
//! clocks below replay them. Python's `/boom` raises before answering; the
//! Rust `/boom` never answers and the request is dropped, which is the case
//! the middleware's `Drop` guard counts as `500`, like Python's `finally`.
#![cfg(feature = "prometheus")]

use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::extract::Path;
use axum::http::{Method, Request, StatusCode};
use axum::response::Response;
use axum::routing::get;
use serde_json::{Value, json};
use tempest_rust_sdk::api::{
    BusinessMetrics, BusinessMetricsOptions, CollectorRegistry, DEFAULT_LATENCY_BUCKETS,
    ExceptionHandlerOptions, MetricError, PrometheusMiddleware, PrometheusMiddlewareOptions,
    PrometheusRouterOptions, TokenAuth, TokenOptions, make_prometheus_registry,
    make_prometheus_router, register_exception_handlers,
};
use tempest_rust_sdk::core::Clock;
use tower::ServiceExt;

const FIXTURES: &str = include_str!("fixtures/metrics.json");

fn fixtures() -> Value {
    serde_json::from_str(FIXTURES).expect("valid JSON")
}

fn scripted(start: f64, step: f64) -> Clock {
    let calls: Arc<AtomicU32> = Arc::new(AtomicU32::new(0));
    Arc::new(move || start + step * f64::from(calls.fetch_add(1, Ordering::SeqCst)))
}

fn clocks(fixtures: &Value) -> (Clock, Clock) {
    let number = |key: &str| fixtures["clocks"][key].as_f64().expect("clock");
    (
        scripted(number("created_start"), number("created_step")),
        scripted(number("perf_start"), number("perf_step")),
    )
}

async fn send(app: &Router, method: &str, path: &str, headers: &Value) -> Value {
    let mut builder = Request::builder()
        .method(Method::from_bytes(method.as_bytes()).expect("method"))
        .uri(path);
    if let Some(headers) = headers.as_object() {
        for (name, value) in headers {
            builder = builder.header(name, value.as_str().expect("header"));
        }
    }
    let response: Response = app
        .clone()
        .oneshot(builder.body(Body::empty()).expect("request"))
        .await
        .expect("infallible");
    let header = |name: &str| {
        response
            .headers()
            .get(name)
            .map(|value| value.to_str().expect("ascii").to_owned())
    };
    let (status, content_type, content_length, cache_control) = (
        response.status().as_u16(),
        header("content-type"),
        header("content-length"),
        header("cache-control"),
    );
    let body: Vec<u8> = to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("body")
        .to_vec();
    json!({
        "status": status,
        "content_type": content_type,
        "content_length": content_length,
        "cache_control": cache_control,
        "body": String::from_utf8(body).expect("utf-8"),
    })
}

fn item_routes() -> Router {
    Router::new()
        .route("/items", get(|| async { axum::Json(json!({"ok": true})) }))
        .route(
            "/items/{item_id}",
            get(|Path(item_id): Path<i64>| async move { axum::Json(json!({"id": item_id})) }),
        )
        .route("/fail", get(|| async { StatusCode::SERVICE_UNAVAILABLE }))
        .route("/boom", get(std::future::pending::<StatusCode>))
}

async fn abandon(app: &Router, path: &str) {
    let request: Request<Body> = Request::get(path).body(Body::empty()).expect("request");
    let answered =
        tokio::time::timeout(Duration::from_millis(50), app.clone().oneshot(request)).await;
    assert!(answered.is_err(), "{path} answered");
}

#[tokio::test]
async fn the_open_app_counts_and_exposes_as_python() {
    let fixtures: Value = fixtures();
    let (created, perf) = clocks(&fixtures);
    let registry: CollectorRegistry = CollectorRegistry::with_clock(created);
    let middleware: PrometheusMiddleware = PrometheusMiddleware::new(
        &registry,
        PrometheusMiddlewareOptions {
            latency_buckets: DEFAULT_LATENCY_BUCKETS.to_vec(),
            clock: perf,
        },
    )
    .expect("declares");
    let app: Router = item_routes()
        .merge(make_prometheus_router(
            registry,
            &PrometheusRouterOptions::default(),
        ))
        .layer(middleware);
    for expected in fixtures["http"]["open"].as_array().expect("open") {
        let path: &str = expected["path"].as_str().expect("path");
        if path == "/boom" {
            assert_eq!(expected["status"], 500);
            abandon(&app, path).await;
            continue;
        }
        let actual: Value = send(
            &app,
            expected["method"].as_str().expect("method"),
            path,
            &Value::Null,
        )
        .await;
        assert_eq!(actual["status"], expected["status"], "{path}");
        if path == "/metrics" {
            assert_eq!(actual["body"], expected["body"], "{path}");
            assert_eq!(actual["content_type"], expected["content_type"]);
            assert_eq!(actual["content_length"], expected["content_length"]);
        }
    }
}

#[tokio::test]
async fn the_gated_router_answers_as_python_plus_no_store() {
    let fixtures: Value = fixtures();
    let (created, perf) = clocks(&fixtures);
    let registry: CollectorRegistry = CollectorRegistry::with_clock(created);
    let middleware: PrometheusMiddleware = PrometheusMiddleware::new(
        &registry,
        PrometheusMiddlewareOptions {
            latency_buckets: vec![0.01, 0.1],
            clock: perf,
        },
    )
    .expect("declares");
    let gate: TokenAuth = TokenAuth::new("scrape", TokenOptions::default()).expect("secret");
    let routes: Router = Router::new()
        .route("/items", get(|| async { axum::Json(json!({"ok": true})) }))
        .merge(
            make_prometheus_router(
                registry,
                &PrometheusRouterOptions {
                    path: "/internal/metrics".to_owned(),
                },
            )
            .route_layer(gate),
        );
    let app: Router =
        register_exception_handlers(routes, ExceptionHandlerOptions::default()).layer(middleware);
    for expected in fixtures["http"]["gated"].as_array().expect("gated") {
        let mut actual: Value = send(
            &app,
            expected["method"].as_str().expect("method"),
            expected["path"].as_str().expect("path"),
            &expected["headers"],
        )
        .await;
        if actual["status"] == 200 && expected["path"] == "/internal/metrics" {
            assert_eq!(
                actual["cache_control"], "no-store",
                "D11: the gate's no-store survives"
            );
            assert!(expected["cache_control"].is_null());
            actual["cache_control"] = Value::Null;
        }
        let mut expected: Value = expected.clone();
        let fields = expected.as_object_mut().expect("object");
        fields.remove("method");
        fields.remove("path");
        fields.remove("headers");
        assert_eq!(actual, expected);
    }
}

#[test]
fn business_metrics_expose_as_python() {
    let fixtures: Value = fixtures();
    let (created, _) = clocks(&fixtures);
    let registry: CollectorRegistry = CollectorRegistry::with_clock(created);
    let shop: BusinessMetrics = BusinessMetrics::new(
        &registry,
        BusinessMetricsOptions {
            namespace: "shop".to_owned(),
        },
    );
    let orders = shop
        .counter("orders_total", "Orders placed", &["status"])
        .expect("counter");
    orders.labels(&["paid"]).unwrap().inc(1.0).unwrap();
    orders.labels(&["paid"]).unwrap().inc(1.0).unwrap();
    orders.labels(&["refunded"]).unwrap().inc(2.5).unwrap();
    let same = shop
        .counter("orders_total", "ignored", &[])
        .expect("cached");
    same.labels(&["paid"]).unwrap().inc(1.0).unwrap();
    let depth = shop
        .gauge("queue_depth", "Queue depth", &[])
        .expect("gauge");
    depth.set(7.0).unwrap();
    depth.inc(2.0).unwrap();
    depth.dec(0.5).unwrap();
    let jobs = shop
        .histogram(
            "job_seconds",
            "Job duration",
            &["queue"],
            Some(&[0.1, 1.0, 10.0]),
        )
        .expect("histogram");
    jobs.labels(&["default"]).unwrap().observe(0.05).unwrap();
    jobs.labels(&["default"]).unwrap().observe(0.5).unwrap();
    jobs.labels(&["bulk"]).unwrap().observe(20.0).unwrap();
    BusinessMetrics::new(&registry, BusinessMetricsOptions::default())
        .counter("plain", "Plain \\ counter\nsecond line", &[])
        .unwrap()
        .inc(1.0)
        .unwrap();
    shop.counter("empty", "Never used", &["x"]).unwrap();
    let escaped = shop.gauge("escaped", "Escaped labels", &["value"]).unwrap();
    escaped.labels(&["a\"b\\c\nd"]).unwrap().set(1e20).unwrap();
    escaped.labels(&["çã"]).unwrap().set(-2.0).unwrap();
    shop.histogram("negative", "Negative first bucket", &[], Some(&[-1.0, 1.0]))
        .unwrap()
        .observe(0.5)
        .unwrap();
    shop.histogram("defaults", "Default buckets", &[], None)
        .unwrap()
        .observe(0.3)
        .unwrap();
    shop.gauge("ünits-x", "Odd name", &[])
        .unwrap()
        .set(1.0)
        .unwrap();
    shop.gauge("labelled", "Odd label", &["my-label", "9lives"])
        .unwrap()
        .labels(&["v", "w"])
        .unwrap()
        .set(3.0)
        .unwrap();
    let values = shop.gauge("values", "Go floats", &["index"]).unwrap();
    let go_values: [f64; 10] = [
        0.1 + 0.2,
        1e-7,
        -0.0,
        123_456.0,
        1_234_567.0,
        1e16,
        f64::NAN,
        f64::NEG_INFINITY,
        1_765_065_600.123,
        1e7,
    ];
    assert_eq!(
        go_values.len(),
        fixtures["go_values"].as_array().expect("values").len()
    );
    for (index, value) in go_values.iter().enumerate() {
        values
            .labels(&[&index.to_string()])
            .unwrap()
            .set(*value)
            .unwrap();
    }
    assert_eq!(
        registry.generate_latest(),
        fixtures["business"].as_str().expect("text")
    );
}

fn labelled() -> tempest_rust_sdk::api::Counter {
    BusinessMetrics::new(
        &make_prometheus_registry(),
        BusinessMetricsOptions::default(),
    )
    .counter("orders", "o", &["status"])
    .expect("counter")
}

fn fresh() -> BusinessMetrics {
    BusinessMetrics::new(
        &make_prometheus_registry(),
        BusinessMetricsOptions::default(),
    )
}

fn error_of(case: &str) -> MetricError {
    let outcome: Result<(), MetricError> = match case {
        "negative_increment" => labelled()
            .labels(&["paid"])
            .and_then(|series| series.inc(-1.0)),
        "unsorted_buckets" => fresh()
            .histogram("h", "h", &[], Some(&[1.0, 0.5]))
            .map(drop),
        "one_bucket" => fresh()
            .histogram("h", "h", &[], Some(&[f64::INFINITY]))
            .map(drop),
        "reserved_le" => fresh().histogram("h", "h", &["le"], None).map(drop),
        "reserved_dunder" => fresh().counter("c", "c", &["__x"]).map(drop),
        "missing_label_values" => labelled().inc(1.0),
        "labels_on_unlabelled" => fresh()
            .counter("plain", "p", &[])
            .and_then(|counter| counter.labels(&["x"]))
            .map(drop),
        "label_count" => labelled().labels(&["a", "b"]).map(drop),
        "chained_labels" => labelled()
            .labels(&["paid"])
            .and_then(|series| series.labels(&["x"]))
            .map(drop),
        "duplicate" => {
            let registry: CollectorRegistry = make_prometheus_registry();
            BusinessMetrics::new(&registry, BusinessMetricsOptions::default())
                .counter("dup", "d", &[])
                .expect("first");
            BusinessMetrics::new(&registry, BusinessMetricsOptions::default())
                .gauge("dup", "d", &[])
                .map(drop)
        }
        "empty_name" => fresh().counter("", "e", &[]).map(drop),
        "total_only" => fresh().counter("_total", "e", &[]).map(drop),
        other => panic!("unknown case {other}"),
    };
    outcome.expect_err(case)
}

#[test]
fn refused_declarations_and_uses_match_python() {
    let fixtures: Value = fixtures();
    for case in fixtures["errors"].as_array().expect("errors") {
        let name: &str = case["case"].as_str().expect("case");
        assert_eq!(
            error_of(name).to_string(),
            case["error"].as_str().expect("error"),
            "{name}"
        );
    }
}

#[test]
fn a_name_of_another_kind_is_refused_where_python_hands_back_the_wrong_metric() {
    let metrics: BusinessMetrics = fresh();
    metrics.counter("jobs", "j", &[]).expect("counter");
    let refused: MetricError = metrics
        .gauge("jobs", "j", &[])
        .expect_err("D11: Python returns the counter");
    assert_eq!(
        refused.to_string(),
        "jobs is already registered as a counter, not a gauge"
    );
}

#[test]
fn a_second_middleware_on_one_registry_is_refused() {
    let registry: CollectorRegistry = make_prometheus_registry();
    PrometheusMiddleware::new(&registry, PrometheusMiddlewareOptions::default()).expect("first");
    let refused: MetricError =
        PrometheusMiddleware::new(&registry, PrometheusMiddlewareOptions::default())
            .expect_err("duplicate");
    assert!(
        refused
            .to_string()
            .starts_with("Duplicated timeseries in CollectorRegistry: {")
    );
}
