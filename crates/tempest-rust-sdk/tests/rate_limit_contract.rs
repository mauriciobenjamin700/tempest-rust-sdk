//! Contract tests: the rate limit answers as the Python one.
//!
//! `tests/fixtures/rate_limit.json` is recorded by
//! `scripts/python_rate_limit_fixtures.py`: every `key_by_*` factory against
//! a set of requests, then `RateLimitMiddleware` and
//! `make_rate_limit_dependency` scenarios driven by a fake clock, with the
//! status, the body and the rate limit headers of every answer.

#![cfg(all(feature = "api", feature = "auth"))]

use std::net::SocketAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock};

use axum::Router;
use axum::body::{Body, Bytes, to_bytes};
use axum::extract::ConnectInfo;
use axum::http::Request;
use axum::http::request::Parts;
use axum::response::{IntoResponse, Json, Response};
use axum::routing::{MethodRouter, get, post};
use serde::Serialize;
use serde_json::{Value, json};
use tempest_rust_sdk::api::{
    ExceptionHandlerOptions, FailOpenRateLimitStore, JwtDecoder, KeyByBodyFieldOptions,
    KeyByHeaderOptions, KeyByJwtClaimOptions, KeyByJwtSubjectOptions, MemoryRateLimitStore,
    RateLimitDependencyOptions, RateLimitKeyFn, RateLimitKeyFunc, RateLimitMiddleware,
    RateLimitOptions, RateLimitResult, RateLimitStore, ValidJson, key_by_body_field, key_by_header,
    key_by_ip, key_by_jwt_claim, key_by_jwt_subject, make_rate_limit_dependency,
    register_exception_handlers,
};
use tempest_rust_sdk::auth::{JwtOptions, JwtUtils};
use tempest_rust_sdk::{AppError, BoxError, BoxFuture, Clock, Schema, TooManyRequestsException};
use tower::ServiceExt;

const FIXTURES: &str = include_str!("fixtures/rate_limit.json");

static FIXTURE: LazyLock<Value> =
    LazyLock::new(|| serde_json::from_str(FIXTURES).expect("valid JSON"));

const COMPARED: [&str; 5] = [
    "content-type",
    "ratelimit-limit",
    "ratelimit-remaining",
    "ratelimit-reset",
    "retry-after",
];

struct FakeClock(AtomicU64);

impl FakeClock {
    fn start() -> Arc<Self> {
        Arc::new(Self(AtomicU64::new(
            FIXTURE["start"].as_f64().expect("start").to_bits(),
        )))
    }

    fn advance(&self, seconds: f64) {
        let now: f64 = f64::from_bits(self.0.load(Ordering::SeqCst));
        self.0.store((now + seconds).to_bits(), Ordering::SeqCst);
    }

    fn clock(self: &Arc<Self>) -> Clock {
        let reading: Arc<Self> = Arc::clone(self);
        Arc::new(move || f64::from_bits(reading.0.load(Ordering::SeqCst)))
    }
}

struct FailingStore;

impl RateLimitStore for FailingStore {
    fn hit<'a>(
        &'a self,
        _key: &'a str,
        _max_requests: u64,
        _window_seconds: f64,
    ) -> BoxFuture<'a, Result<RateLimitResult, BoxError>> {
        Box::pin(async { Err::<RateLimitResult, BoxError>("store down".into()) })
    }
}

fn jwt() -> Arc<dyn JwtDecoder> {
    Arc::new(JwtUtils::new(
        FIXTURE["secret"].as_str().expect("secret"),
        JwtOptions::default(),
    ))
}

fn text(spec: &Value, name: &str) -> Option<String> {
    spec.get(name)
        .and_then(Value::as_str)
        .map(ToOwned::to_owned)
}

fn flag(spec: &Value, name: &str) -> bool {
    spec.get(name).and_then(Value::as_bool).unwrap_or(true)
}

fn head_key(spec: &Value) -> RateLimitKeyFn {
    match spec["kind"].as_str().expect("kind") {
        "ip" => key_by_ip(spec.get("trusted_header").and_then(Value::as_str)),
        "header" => {
            let known: Vec<String> = FIXTURE["known_api_keys"]
                .as_array()
                .expect("keys")
                .iter()
                .map(|key| key.as_str().expect("key").to_owned())
                .collect();
            key_by_header(
                spec["header_name"].as_str().expect("header"),
                move |value: &str| known.iter().any(|key| key == value),
                KeyByHeaderOptions {
                    scope: text(spec, "scope").unwrap_or_else(|| "key".to_owned()),
                    fallback_to_ip: flag(spec, "fallback_to_ip"),
                    trusted_ip_header: text(spec, "trusted_ip_header"),
                },
            )
        }
        "jwt_claim" => key_by_jwt_claim(
            jwt(),
            spec["claim"].as_str().expect("claim"),
            KeyByJwtClaimOptions {
                scope: text(spec, "scope"),
                fallback_to_ip: flag(spec, "fallback_to_ip"),
                trusted_ip_header: text(spec, "trusted_ip_header"),
            },
        ),
        "jwt_subject" => key_by_jwt_subject(
            jwt(),
            KeyByJwtSubjectOptions {
                fallback_to_ip: flag(spec, "fallback_to_ip"),
                trusted_ip_header: text(spec, "trusted_ip_header"),
            },
        ),
        other => panic!("unknown key kind {other}"),
    }
}

fn route_key(spec: &Value) -> RateLimitKeyFunc {
    if spec["kind"] == "body_field" {
        key_by_body_field(
            spec["field"].as_str().expect("field"),
            KeyByBodyFieldOptions {
                scope: text(spec, "scope"),
                normalize: flag(spec, "normalize"),
                hash_value: flag(spec, "hash_value"),
            },
        )
    } else {
        head_key(spec).into()
    }
}

fn request(step: &Value) -> Request<Body> {
    let mut builder = Request::builder()
        .method(step.get("method").and_then(Value::as_str).unwrap_or("GET"))
        .uri(step.get("path").and_then(Value::as_str).unwrap_or("/"));
    if let Some(headers) = step.get("headers").and_then(Value::as_object) {
        for (name, value) in headers {
            builder = builder.header(name.as_str(), value.as_str().expect("header value"));
        }
    }
    if let Some(name) = step.get("bearer").and_then(Value::as_str) {
        let token: &str = FIXTURE["tokens"][name].as_str().expect("token");
        builder = builder.header("authorization", format!("Bearer {token}"));
    }
    let body: Body = step
        .get("body")
        .and_then(Value::as_str)
        .map_or_else(Body::empty, |body| Body::from(body.to_owned()));
    let mut request: Request<Body> = builder.body(body).expect("request");
    let peer: std::net::IpAddr = step
        .get("peer")
        .and_then(Value::as_str)
        .unwrap_or("10.0.0.1")
        .parse()
        .expect("peer");
    request
        .extensions_mut()
        .insert(ConnectInfo(SocketAddr::new(peer, 5000)));
    request
}

fn parts(step: &Value) -> Parts {
    request(step).into_parts().0
}

async fn answer(response: Response) -> Value {
    let status: u16 = response.status().as_u16();
    let headers: serde_json::Map<String, Value> = COMPARED
        .iter()
        .filter_map(|name| {
            response.headers().get(*name).map(|value| {
                (
                    (*name).to_owned(),
                    Value::String(value.to_str().expect("ascii").to_owned()),
                )
            })
        })
        .collect();
    let body: Bytes = to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("body");
    json!({
        "status": status,
        "body": String::from_utf8(body.to_vec()).expect("utf-8"),
        "headers": headers,
    })
}

async fn run(app: &Router, steps: &[Value], clock: &FakeClock) -> Vec<Value> {
    let mut answers: Vec<Value> = Vec::new();
    for step in steps {
        if let Some(seconds) = step.get("advance").and_then(Value::as_f64) {
            clock.advance(seconds);
            continue;
        }
        let response: Response = app
            .clone()
            .oneshot(request(step))
            .await
            .expect("infallible");
        answers.push(answer(response).await);
    }
    answers
}

#[test]
fn every_key_function_matches_python() {
    let mut failures: Vec<String> = Vec::new();
    for case in FIXTURE["keys"].as_array().expect("keys") {
        let actual: String = head_key(&case["key"])(&parts(&case["request"]));
        if actual != case["expected"].as_str().expect("expected") {
            failures.push(format!("{case}: got {actual}"));
        }
    }
    for case in FIXTURE["body_keys"].as_array().expect("body keys") {
        let RateLimitKeyFunc::Body(read) = route_key(&case["key"]) else {
            panic!("a body key");
        };
        let body: &str = case["body"].as_str().expect("body");
        let actual: Vec<String> = read(&parts(&json!({})), body.as_bytes());
        if json!(actual) != case["expected"] {
            failures.push(format!("{case}: got {actual:?}"));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

fn middleware_app(options: &Value, clock: &Arc<FakeClock>) -> Router {
    let strings = |name: &str| -> Vec<String> {
        options.get(name).map_or_else(Vec::new, |items| {
            items
                .as_array()
                .expect("list")
                .iter()
                .map(|item| item.as_str().expect("path").to_owned())
                .collect()
        })
    };
    let store: Arc<dyn RateLimitStore> = match options.get("store").and_then(Value::as_str) {
        Some("failing") => Arc::new(FailingStore),
        Some("fail_open") => Arc::new(FailOpenRateLimitStore::new(Arc::new(FailingStore))),
        _ => Arc::new(MemoryRateLimitStore::with_clock(clock.clock())),
    };
    let defaults: RateLimitOptions = RateLimitOptions::default();
    let limiter: RateLimitMiddleware = RateLimitMiddleware::new(RateLimitOptions {
        max_requests: options
            .get("max_requests")
            .and_then(Value::as_u64)
            .unwrap_or(defaults.max_requests),
        window_seconds: options
            .get("window_seconds")
            .and_then(Value::as_f64)
            .unwrap_or(defaults.window_seconds),
        key_func: options.get("key").map(head_key),
        trusted_ip_header: text(options, "trusted_ip_header"),
        store: Some(store),
        policy: None,
        quota_store: None,
        exempt_paths: strings("exempt_paths"),
        exempt_prefixes: strings("exempt_prefixes"),
        retry_after_header: flag(options, "retry_after_header"),
        limit_headers: flag(options, "limit_headers"),
        error_message: text(options, "error_message").unwrap_or(defaults.error_message),
        error_code: text(options, "error_code").unwrap_or(defaults.error_code),
    })
    .expect("valid options");
    let anything = get(|request: Request<Body>| async move {
        if request.uri().path() == "/missing" {
            (axum::http::StatusCode::NOT_FOUND, "missing").into_response()
        } else {
            "ok".into_response()
        }
    });
    register_exception_handlers(
        Router::new().route("/{*path}", anything).layer(limiter),
        ExceptionHandlerOptions::default(),
    )
}

#[tokio::test]
async fn every_middleware_scenario_matches_python() {
    let mut failures: Vec<String> = Vec::new();
    for scenario in FIXTURE["middleware"].as_array().expect("middleware") {
        let clock: Arc<FakeClock> = FakeClock::start();
        let app: Router = middleware_app(&scenario["options"], &clock);
        let steps: &[Value] = scenario["steps"].as_array().expect("steps");
        let answers: Vec<Value> = run(&app, steps, &clock).await;
        for (index, (actual, expected)) in answers
            .iter()
            .zip(scenario["answers"].as_array().expect("answers"))
            .enumerate()
        {
            if actual != expected {
                failures.push(format!(
                    "{} #{index}: expected {expected}, got {actual}",
                    scenario["name"]
                ));
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[derive(Serialize, Schema)]
struct InviteSchema {
    email: String,
}

async fn invite(ValidJson(body): ValidJson<InviteSchema>) -> Json<InviteSchema> {
    Json(body)
}

fn dependency_app(clock: &Arc<FakeClock>) -> Router {
    let store: Arc<dyn RateLimitStore> = Arc::new(MemoryRateLimitStore::with_clock(clock.clock()));
    let dependencies = &FIXTURE["dependency"]["dependencies"];
    let mut router: Router = Router::new();
    for route in FIXTURE["dependency"]["routes"].as_array().expect("routes") {
        let spec: &Value = &dependencies[route["dependency"].as_str().expect("name")];
        let defaults: RateLimitDependencyOptions = RateLimitDependencyOptions::default();
        let key: Option<Vec<RateLimitKeyFunc>> = spec.get("key").map(|key| {
            key.as_array().map_or_else(
                || vec![route_key(key)],
                |keys| keys.iter().map(route_key).collect(),
            )
        });
        let limit = make_rate_limit_dependency(
            Arc::clone(&store),
            spec["max_requests"].as_u64().expect("max"),
            spec["window_seconds"].as_f64().expect("window"),
            RateLimitDependencyOptions {
                key,
                trusted_ip_header: text(spec, "trusted_ip_header"),
                scope: text(spec, "scope"),
                limit_headers: flag(spec, "limit_headers"),
                retry_after_header: flag(spec, "retry_after_header"),
                error_message: text(spec, "error_message").unwrap_or(defaults.error_message),
                error_code: text(spec, "error_code").unwrap_or(defaults.error_code),
            },
        )
        .expect("valid options");
        let handler: MethodRouter = match route["handler"].as_str().expect("handler") {
            "invite" => post(invite),
            "plain" => get(|| async { Json(json!({"ok": true})) }),
            "raw" => post(|body: Bytes| async move { Json(json!({"length": body.len()})) }),
            "own" => get(|| async { Json(json!({"own": true})) }),
            "fails" => get(|| async {
                Err::<(), AppError>(
                    TooManyRequestsException {
                        message: Some("handler refused".to_owned()),
                        retry_after_seconds: Some(9),
                        ..TooManyRequestsException::default()
                    }
                    .into(),
                )
            }),
            other => panic!("unknown handler {other}"),
        };
        router = router.route(
            route["path"].as_str().expect("path"),
            handler.route_layer(limit),
        );
    }
    register_exception_handlers(router, ExceptionHandlerOptions::default())
}

/// Python's answer for the steps where Rust deviates on purpose (D11),
/// rewritten to the Rust answer.
fn rust_answer(step: &Value, expected: &Value) -> Value {
    let mut expected: Value = expected.clone();
    let path: &str = step["path"].as_str().unwrap_or_default();
    let body: &str = step.get("body").and_then(Value::as_str).unwrap_or_default();
    if path == "/own-response" {
        expected["headers"]["ratelimit-limit"] = json!("1");
        expected["headers"]["ratelimit-remaining"] = json!("0");
    }
    if body == "{not json" {
        expected["body"] = Value::Null;
    }
    if body.contains("zed@x.com") {
        expected["headers"]["ratelimit-remaining"] = json!("0");
    }
    expected
}

#[tokio::test]
async fn every_dependency_step_matches_python() {
    let clock: Arc<FakeClock> = FakeClock::start();
    let app: Router = dependency_app(&clock);
    let steps: &[Value] = FIXTURE["dependency"]["steps"].as_array().expect("steps");
    let answers: Vec<Value> = run(&app, steps, &clock).await;
    let requests: Vec<&Value> = steps
        .iter()
        .filter(|step| step.get("advance").is_none())
        .collect();
    let mut failures: Vec<String> = Vec::new();
    for ((step, actual), expected) in requests.iter().zip(&answers).zip(
        FIXTURE["dependency"]["answers"]
            .as_array()
            .expect("answers"),
    ) {
        let expected: Value = rust_answer(step, expected);
        let mut actual: Value = actual.clone();
        if expected["body"].is_null() {
            actual["body"] = Value::Null;
        }
        if actual != expected {
            failures.push(format!("{step}: expected {expected}, got {actual}"));
        }
    }
    assert_eq!(answers.len(), requests.len());
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn every_config_error_matches_python() {
    let store = || -> Arc<dyn RateLimitStore> { Arc::new(MemoryRateLimitStore::new()) };
    for case in FIXTURE["config_errors"].as_array().expect("errors") {
        let arguments: &Value = &case["arguments"];
        let max: u64 = arguments
            .get("max_requests")
            .and_then(Value::as_u64)
            .unwrap_or(60);
        let window: f64 = arguments
            .get("window_seconds")
            .and_then(Value::as_f64)
            .unwrap_or(60.0);
        let message: Option<String> = match case["target"].as_str().expect("target") {
            "middleware" => RateLimitMiddleware::new(RateLimitOptions {
                max_requests: max,
                window_seconds: window,
                ..RateLimitOptions::default()
            })
            .err()
            .map(|error| error.to_string()),
            "dependency" => make_rate_limit_dependency(
                store(),
                max,
                window,
                RateLimitDependencyOptions {
                    key: arguments.get("key").map(|_| vec![key_by_ip(None).into()]),
                    trusted_ip_header: text(arguments, "trusted_ip_header"),
                    ..RateLimitDependencyOptions::default()
                },
            )
            .err()
            .map(|error| error.to_string()),
            _ => continue,
        };
        assert_eq!(message.as_deref(), case["message"].as_str(), "{case}");
    }
}

#[tokio::test]
async fn a_route_without_any_key_is_not_limited() {
    let limit = make_rate_limit_dependency(
        Arc::new(MemoryRateLimitStore::new()),
        1,
        60.0,
        RateLimitDependencyOptions {
            key: Some(Vec::new()),
            ..RateLimitDependencyOptions::default()
        },
    )
    .expect("valid");
    let app: Router = Router::new().route("/", get(|| async { "ok" }).route_layer(limit));
    for _ in 0..3 {
        let response: Response = app
            .clone()
            .oneshot(request(&json!({"path": "/"})))
            .await
            .expect("infallible");
        assert_eq!(response.status(), 200);
        assert!(response.headers().get("ratelimit-limit").is_none());
    }
}

#[test]
fn a_nan_window_is_refused_where_python_accepts_it() {
    assert_eq!(
        RateLimitMiddleware::new(RateLimitOptions {
            window_seconds: f64::NAN,
            ..RateLimitOptions::default()
        })
        .err()
        .map(|error| error.to_string())
        .as_deref(),
        Some("window_seconds must be > 0")
    );
}

#[test]
fn a_body_with_nan_yields_no_key_where_python_hashes_nan() {
    let RateLimitKeyFunc::Body(read) = key_by_body_field("email", KeyByBodyFieldOptions::default())
    else {
        panic!("a body key");
    };
    assert!(read(&parts(&json!({})), br#"{"email": NaN}"#).is_empty());
}
