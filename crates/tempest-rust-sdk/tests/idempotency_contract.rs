//! Contract tests: `IdempotencyMiddleware` answers as the Python one.
//!
//! `tests/fixtures/idempotency.json` is recorded by
//! `scripts/python_idempotency_fixtures.py`: scenarios of requests against a
//! FastAPI app with a frozen monotonic clock, with status, headers, body and
//! the handler call count after every request.

#![cfg(feature = "api")]

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use axum::Router;
use axum::body::{Body, Bytes, to_bytes};
use axum::extract::{Request, State};
use axum::http::header::{CONTENT_TYPE, LINK};
use axum::http::request::Parts;
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use serde_json::{Map, Value, json};
use tempest_rust_sdk::api::{
    IdempotencyConfigError, IdempotencyMiddleware, IdempotencyOptions, MemoryIdempotencyStore,
    PrincipalResolver, SameSite, SetCookieOptions, set_cookie,
};
use tower::ServiceExt;

const FIXTURES: &str = include_str!("fixtures/idempotency.json");

const RECORDED: [&str; 4] = ["content-type", "set-cookie", "link", "x-call"];

type Calls = Arc<AtomicUsize>;

fn bump(calls: &Calls) -> usize {
    calls.fetch_add(1, Ordering::SeqCst) + 1
}

async fn items(State(calls): State<Calls>, request: Request) -> Response {
    let query: String = request.uri().query().unwrap_or("").to_owned();
    let body: Bytes = to_bytes(request.into_body(), usize::MAX)
        .await
        .expect("body");
    let call: usize = bump(&calls);
    (
        StatusCode::CREATED,
        [("x-call", call.to_string())],
        axum::Json(json!({"call": call, "body": String::from_utf8_lossy(&body), "query": query})),
    )
        .into_response()
}

fn status_json(calls: &Calls, status: StatusCode) -> Response {
    (status, axum::Json(json!({"call": bump(calls)}))).into_response()
}

fn plain_cookie() -> SetCookieOptions {
    SetCookieOptions {
        http_only: false,
        secure: false,
        samesite: SameSite::Lax,
        ..SetCookieOptions::default()
    }
}

fn app(options: IdempotencyOptions, calls: Calls) -> Router {
    Router::new()
        .route(
            "/items",
            post(items).get(items).put(items).patch(items).delete(items),
        )
        .route("/items/other", post(items))
        .route(
            "/error",
            post(|State(calls): State<Calls>| async move {
                status_json(&calls, StatusCode::INTERNAL_SERVER_ERROR)
            }),
        )
        .route(
            "/bad",
            post(|State(calls): State<Calls>| async move {
                status_json(&calls, StatusCode::BAD_REQUEST)
            }),
        )
        .route(
            "/cookie",
            post(|State(calls): State<Calls>| async move {
                let mut response: Response = status_json(&calls, StatusCode::OK);
                set_cookie(response.headers_mut(), "session", "abc", &plain_cookie())
                    .expect("cookie");
                response
            }),
        )
        .route(
            "/dup",
            post(|State(calls): State<Calls>| async move {
                let mut response: Response = status_json(&calls, StatusCode::OK);
                let headers: &mut HeaderMap = response.headers_mut();
                set_cookie(headers, "access", "a", &plain_cookie()).expect("cookie");
                set_cookie(headers, "refresh", "r", &plain_cookie()).expect("cookie");
                headers.append(LINK, HeaderValue::from_static("</a>; rel=a"));
                headers.append(LINK, HeaderValue::from_static("</b>; rel=b"));
                response
            }),
        )
        .route(
            "/stream",
            post(|State(calls): State<Calls>| async move {
                let chunk: String = format!("call {}", bump(&calls));
                (
                    [(CONTENT_TYPE, "text/plain; charset=utf-8")],
                    Body::new(Chunked(Some(Bytes::from(chunk)))),
                )
                    .into_response()
            }),
        )
        .route(
            "/sse",
            post(|State(calls): State<Calls>| async move {
                (
                    [(CONTENT_TYPE, "text/event-stream; charset=utf-8")],
                    format!("data: {}\n\n", bump(&calls)),
                )
                    .into_response()
            }),
        )
        .with_state(calls)
        .layer(
            IdempotencyMiddleware::new(Arc::new(MemoryIdempotencyStore::new()), options)
                .expect("valid options"),
        )
}

/// A one-chunk body whose size is unknown, as a streamed response.
struct Chunked(Option<Bytes>);

impl http_body::Body for Chunked {
    type Data = Bytes;
    type Error = std::convert::Infallible;

    fn poll_frame(
        mut self: std::pin::Pin<&mut Self>,
        _context: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Result<http_body::Frame<Bytes>, Self::Error>>> {
        std::task::Poll::Ready(self.0.take().map(|chunk| Ok(http_body::Frame::data(chunk))))
    }
}

fn options(values: &Map<String, Value>) -> IdempotencyOptions {
    let mut options: IdempotencyOptions = IdempotencyOptions::default();
    if let Some(ttl) = values.get("ttl_seconds").and_then(Value::as_u64) {
        options.ttl_seconds = ttl;
    }
    if let Some(name) = values.get("header_name").and_then(Value::as_str) {
        name.clone_into(&mut options.header_name);
    }
    if let Some(flag) = values.get("cache_server_errors").and_then(Value::as_bool) {
        options.cache_server_errors = flag;
    }
    if let Some(flag) = values.get("allow_anonymous").and_then(Value::as_bool) {
        options.allow_anonymous = flag;
    }
    if let Some(names) = values.get("credential_headers").and_then(Value::as_array) {
        options.credential_headers = names
            .iter()
            .map(|name| name.as_str().expect("name").to_owned())
            .collect();
    }
    if let Some(header) = values.get("principal_resolver").and_then(Value::as_str) {
        let header: String = header.to_owned();
        let resolver: PrincipalResolver = Arc::new(move |parts: &Parts| {
            parts
                .headers
                .get(header.as_str())
                .map(|value| value.as_bytes().iter().copied().map(char::from).collect())
                .unwrap_or_default()
        });
        options.principal_resolver = Some(resolver);
    }
    options
}

fn build_request(step: &Value) -> Request {
    let mut builder = Request::builder()
        .method(step["method"].as_str().expect("method"))
        .uri(step["path"].as_str().expect("path"));
    for (name, value) in step["headers"].as_object().expect("headers") {
        builder = builder.header(name, value.as_str().expect("value"));
    }
    builder
        .body(Body::from(step["body"].as_str().expect("body").to_owned()))
        .expect("request")
}

async fn outcome(response: Response, calls: &Calls) -> Value {
    let status: u16 = response.status().as_u16();
    let mut headers: Vec<Value> = response
        .headers()
        .iter()
        .filter(|(name, _)| RECORDED.contains(&name.as_str()))
        .map(|(name, value)| json!([name.as_str(), value.to_str().expect("ascii")]))
        .collect();
    headers.sort_by_key(|pair| pair[0].as_str().unwrap_or_default().to_owned());
    let body: Bytes = to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("body");
    json!({
        "status": status,
        "headers": headers,
        "body": String::from_utf8(body.to_vec()).expect("utf-8"),
        "calls": calls.load(Ordering::SeqCst),
    })
}

fn sorted_headers(mut expected: Value) -> Value {
    let headers: &mut Vec<Value> = expected["headers"].as_array_mut().expect("headers");
    headers.sort_by_key(|pair| pair[0].as_str().unwrap_or_default().to_owned());
    expected
}

/// Python's `IdempotencyMiddleware` rebuilds every response from a `dict`
/// of its headers, so a repeated header keeps only its last value: the
/// first answer of `/dup` loses `access=a` and `</a>`. Rust keeps them
/// (D11); the replay drops `Set-Cookie` in both.
fn rust_side(name: &str, index: usize, expected: Value) -> Value {
    if name != "duplicate headers" {
        return expected;
    }
    let mut headers: Vec<Value> = vec![json!(["content-type", "application/json"])];
    if index == 0 {
        headers.push(json!(["set-cookie", "access=a; Path=/; SameSite=lax"]));
        headers.push(json!(["set-cookie", "refresh=r; Path=/; SameSite=lax"]));
    }
    headers.push(json!(["link", "</a>; rel=a"]));
    headers.push(json!(["link", "</b>; rel=b"]));
    let mut adjusted: Value = expected;
    adjusted["headers"] = Value::Array(headers);
    adjusted
}

#[tokio::test(start_paused = true)]
async fn every_scenario_matches_starlette() {
    let fixtures: Value = serde_json::from_str(FIXTURES).expect("valid JSON");
    let mut failures: Vec<String> = Vec::new();
    for scenario in fixtures["scenarios"].as_array().expect("scenarios") {
        let name: &str = scenario["name"].as_str().expect("name");
        let calls: Calls = Arc::new(AtomicUsize::new(0));
        let router: Router = app(
            options(scenario["options"].as_object().expect("options")),
            Arc::clone(&calls),
        );
        let steps = scenario["steps"].as_array().expect("steps");
        let outcomes = scenario["outcomes"].as_array().expect("outcomes");
        for (index, (step, expected)) in steps.iter().zip(outcomes).enumerate() {
            let advance: u64 = step.get("advance").and_then(Value::as_u64).unwrap_or(0);
            tokio::time::advance(Duration::from_secs(advance)).await;
            let response: Response = router
                .clone()
                .oneshot(build_request(step))
                .await
                .expect("infallible");
            let actual: Value = sorted_headers(outcome(response, &calls).await);
            let wanted: Value = sorted_headers(rust_side(name, index, expected.clone()));
            if actual != wanted {
                failures.push(format!(
                    "{name} #{index}\n  rust:   {actual}\n  python: {wanted}"
                ));
            }
        }
    }
    assert!(
        failures.is_empty(),
        "{} mismatches:\n{}",
        failures.len(),
        failures.join("\n")
    );
}

#[test]
fn python_collapses_repeated_headers_and_rust_does_not() {
    let fixtures: Value = serde_json::from_str(FIXTURES).expect("valid JSON");
    let scenario: &Value = fixtures["scenarios"]
        .as_array()
        .expect("scenarios")
        .iter()
        .find(|scenario| scenario["name"] == "duplicate headers")
        .expect("scenario");
    assert_eq!(
        scenario["outcomes"][0]["headers"],
        json!([
            ["content-type", "application/json"],
            ["set-cookie", "refresh=r; Path=/; SameSite=lax"],
            ["link", "</b>; rel=b"]
        ])
    );
}

#[tokio::test]
async fn concurrent_requests_with_one_key_run_the_handler_once() {
    let fixtures: Value = serde_json::from_str(FIXTURES).expect("valid JSON");
    for case in fixtures["concurrent"].as_array().expect("concurrent") {
        let same_key: bool = case["same_key"].as_bool().expect("flag");
        let calls: Calls = Arc::new(AtomicUsize::new(0));
        let router: Router = Router::new()
            .route(
                "/slow",
                post(|State(calls): State<Calls>| async move {
                    let call: usize = bump(&calls);
                    tokio::time::sleep(Duration::from_millis(50)).await;
                    (StatusCode::CREATED, axum::Json(json!({"call": call})))
                }),
            )
            .with_state(Arc::clone(&calls))
            .layer(
                IdempotencyMiddleware::new(
                    Arc::new(MemoryIdempotencyStore::new()),
                    IdempotencyOptions::default(),
                )
                .expect("valid options"),
            );
        let send = |key: &str| {
            let request: Request = Request::builder()
                .method("POST")
                .uri("/slow")
                .header("Authorization", "Bearer token-a")
                .header("Idempotency-Key", key)
                .body(Body::empty())
                .expect("request");
            router.clone().oneshot(request)
        };
        let (first, second) = tokio::join!(send("k1"), send(if same_key { "k1" } else { "k2" }));
        let mut statuses: Vec<u16> = Vec::new();
        let mut bodies: Vec<String> = Vec::new();
        for response in [first.expect("infallible"), second.expect("infallible")] {
            statuses.push(response.status().as_u16());
            let body: Bytes = to_bytes(response.into_body(), usize::MAX)
                .await
                .expect("body");
            bodies.push(String::from_utf8(body.to_vec()).expect("utf-8"));
        }
        statuses.sort_unstable();
        bodies.sort();
        assert_eq!(
            json!({"same_key": same_key, "statuses": statuses, "bodies": bodies, "calls": calls.load(Ordering::SeqCst)}),
            *case
        );
    }
}

#[test]
fn an_empty_credential_list_is_refused() {
    let fixtures: Value = serde_json::from_str(FIXTURES).expect("valid JSON");
    for case in fixtures["config_errors"].as_array().expect("config errors") {
        let headers: Vec<String> = case["credential_headers"]
            .as_array()
            .expect("list")
            .iter()
            .map(|name| name.as_str().expect("name").to_owned())
            .collect();
        let error: IdempotencyConfigError = IdempotencyMiddleware::new(
            Arc::new(MemoryIdempotencyStore::new()),
            IdempotencyOptions {
                credential_headers: headers,
                ..IdempotencyOptions::default()
            },
        )
        .expect_err("refused");
        assert_eq!(Value::String(error.to_string()), case["error"]);
    }
}
