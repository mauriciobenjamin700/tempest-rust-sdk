//! Contract tests: `IntrospectionAuth` answers as the Python SDK's.
//!
//! `tests/fixtures/auth_introspection.json` is recorded by
//! `scripts/python_auth_introspection_fixtures.py`: one app mounts three
//! authenticators under `/<name>/claims` and `/<name>/user`, over a fake
//! upstream that answers each bearer from the fixture's `upstream` table.
//! Here the upstream is an axum server on a local port, and "down" points
//! the userinfo URL resolver at a port nobody listens on. The cache clock
//! is a counter moved by each step's `advance`. Each step compares the
//! status, the raw body and the upstream calls it made.
#![cfg(all(feature = "auth", feature = "api", feature = "http"))]

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use axum::body::{Body, to_bytes};
use axum::extract::{Request, State};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Extension, Json, Router};
use serde_json::{Map, Value, json};
use tempest_rust_sdk::api::{ExceptionHandlerOptions, register_exception_handlers};
use tempest_rust_sdk::auth::introspection::{
    IntrospectionAuth, IntrospectionClaims, IntrospectionOptions, IntrospectionUser, UserinfoUrl,
};
use tower::ServiceExt;

const FIXTURE: &str = include_str!("fixtures/auth_introspection.json");

type Calls = Arc<Mutex<Vec<Value>>>;

#[derive(Clone)]
struct Upstream {
    table: Map<String, Value>,
    calls: Calls,
}

async fn userinfo(State(upstream): State<Upstream>, request: Request) -> Response {
    let authorization: String = request
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .to_owned();
    upstream
        .calls
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .push(json!({"path": request.uri().path(), "authorization": authorization}));
    let token: &str = authorization
        .strip_prefix("Bearer ")
        .unwrap_or(&authorization);
    let answer: Value = upstream
        .table
        .get(token)
        .cloned()
        .unwrap_or_else(|| json!({"status": 401, "json": {}}));
    let status: StatusCode =
        StatusCode::from_u16(u16::try_from(answer["status"].as_u64().unwrap()).unwrap()).unwrap();
    match answer.get("text") {
        Some(text) => (status, text.as_str().unwrap().to_owned()).into_response(),
        None => (status, Json(answer["json"].clone())).into_response(),
    }
}

async fn serve(router: Router) -> u16 {
    let listener: tokio::net::TcpListener =
        tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port: u16 = listener.local_addr().unwrap().port();
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    port
}

fn closed_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

fn options(instance: &Value, clock: &Arc<AtomicU64>) -> IntrospectionOptions {
    let defaults: IntrospectionOptions = IntrospectionOptions::default();
    let text = |key: &str, default: String| -> String {
        instance
            .get(key)
            .and_then(Value::as_str)
            .map_or(default, str::to_owned)
    };
    let clock: Arc<AtomicU64> = Arc::clone(clock);
    IntrospectionOptions {
        cache_ttl_seconds: instance["cache_ttl_seconds"].as_i64().unwrap(),
        required_app: instance
            .get("required_app")
            .and_then(Value::as_str)
            .map(str::to_owned),
        app_claim: text("app_claim", defaults.app_claim.clone()),
        subject_claim: text("subject_claim", defaults.subject_claim.clone()),
        audiences: instance
            .get("audiences")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .map(|item| item.as_str().unwrap().to_owned())
                    .collect()
            })
            .unwrap_or_default(),
        clock: Arc::new(move || f64::from_bits(clock.load(Ordering::SeqCst))),
        ..defaults
    }
}

async fn claims(IntrospectionClaims(claims): IntrospectionClaims) -> Json<Map<String, Value>> {
    Json(claims)
}

async fn user(IntrospectionUser(user_id): IntrospectionUser) -> Json<Value> {
    Json(json!({"user_id": user_id.to_string()}))
}

#[tokio::test(flavor = "multi_thread")]
async fn introspection_answers_as_python() {
    let fixture: Value = serde_json::from_str(FIXTURE).unwrap();
    let calls: Calls = Arc::default();
    let upstream_path: String = fixture["upstream_path"].as_str().unwrap().to_owned();
    let port: u16 = serve(
        Router::new()
            .route(&upstream_path, get(userinfo))
            .with_state(Upstream {
                table: fixture["upstream"].as_object().unwrap().clone(),
                calls: Arc::clone(&calls),
            }),
    )
    .await;
    let down_port: u16 = closed_port();
    let down: Arc<AtomicBool> = Arc::new(AtomicBool::new(false));
    let clock: Arc<AtomicU64> = Arc::new(AtomicU64::new(1000.0_f64.to_bits()));
    let resolver_down: Arc<AtomicBool> = Arc::clone(&down);
    let path: String = upstream_path.clone();
    let url: UserinfoUrl = UserinfoUrl::Resolver(Arc::new(move || {
        let port: u16 = if resolver_down.load(Ordering::SeqCst) {
            down_port
        } else {
            port
        };
        format!("http://127.0.0.1:{port}{path}")
    }));
    let mut app: Router = Router::new();
    for instance in fixture["instances"].as_array().unwrap() {
        let name: &str = instance["name"].as_str().unwrap();
        let auth: IntrospectionAuth =
            IntrospectionAuth::new(url.clone(), options(instance, &clock)).unwrap();
        app = app.merge(
            Router::new()
                .route(&format!("/{name}/claims"), get(claims))
                .route(&format!("/{name}/user"), get(user))
                .layer(Extension(auth)),
        );
    }
    let app: Router = register_exception_handlers(app, ExceptionHandlerOptions::default());
    for (index, step) in fixture["steps"].as_array().unwrap().iter().enumerate() {
        let advance: f64 = step.get("advance").and_then(Value::as_f64).unwrap_or(0.0);
        let now: f64 = f64::from_bits(clock.load(Ordering::SeqCst)) + advance;
        clock.store(now.to_bits(), Ordering::SeqCst);
        down.store(
            step.get("upstream").and_then(Value::as_str) == Some("down"),
            Ordering::SeqCst,
        );
        calls.lock().unwrap_or_else(PoisonError::into_inner).clear();
        let mut request = Request::get(step["path"].as_str().unwrap());
        if let Some(authorization) = step.get("authorization").and_then(Value::as_str) {
            request = request.header(header::AUTHORIZATION, authorization);
        }
        let response: Response = app
            .clone()
            .oneshot(request.body(Body::empty()).unwrap())
            .await
            .unwrap();
        let status: u16 = response.status().as_u16();
        let body: String = String::from_utf8(
            to_bytes(response.into_body(), usize::MAX)
                .await
                .unwrap()
                .to_vec(),
        )
        .unwrap();
        let context: String = format!("step {index}: {step}");
        assert_eq!(
            u64::from(status),
            step["status"].as_u64().unwrap(),
            "{context}"
        );
        assert_eq!(body, step["body"].as_str().unwrap(), "{context}");
        let made: Vec<Value> = calls.lock().unwrap_or_else(PoisonError::into_inner).clone();
        assert_eq!(Value::Array(made), step["upstream_calls"], "{context}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn deviations_from_python_are_pinned() {
    let calls: Calls = Arc::default();
    let mut table: Map<String, Value> = Map::new();
    table.insert(
        "super".to_owned(),
        json!({"status": 200, "json": {"sub": "12345678-1234-5678-1234-567812345678", "roles": "superadmin"}}),
    );
    table.insert("list".to_owned(), json!({"status": 200, "json": ["sub"]}));
    table.insert(
        "exact".to_owned(),
        json!({"status": 200, "json": {"sub": "12345678-1234-5678-1234-567812345678", "roles": "admin"}}),
    );
    let port: u16 = serve(
        Router::new()
            .route("/userinfo", get(userinfo))
            .with_state(Upstream { table, calls }),
    )
    .await;
    let url: String = format!("http://127.0.0.1:{port}/userinfo");
    let auth: IntrospectionAuth = IntrospectionAuth::new(
        url.clone(),
        IntrospectionOptions {
            required_app: Some("admin".to_owned()),
            app_claim: "roles".to_owned(),
            ..IntrospectionOptions::default()
        },
    )
    .unwrap();
    let plain: IntrospectionAuth =
        IntrospectionAuth::new(url, IntrospectionOptions::default()).unwrap();
    let app: Router = register_exception_handlers(
        Router::new()
            .route("/claims", get(claims))
            .layer(Extension(auth))
            .merge(
                Router::new()
                    .route("/plain", get(claims))
                    .layer(Extension(plain)),
            ),
        ExceptionHandlerOptions::default(),
    );
    for (path, token, expected) in [
        ("/claims", "super", 403),
        ("/claims", "exact", 200),
        ("/plain", "list", 500),
    ] {
        let response: Response = app
            .clone()
            .oneshot(
                Request::get(path)
                    .header(header::AUTHORIZATION, format!("Bearer {token}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status().as_u16(), expected, "{path} {token}");
    }
}

#[tokio::test]
async fn a_route_without_the_extension_answers_500() {
    let response: Response = register_exception_handlers(
        Router::new().route("/claims", get(claims)),
        ExceptionHandlerOptions::default(),
    )
    .oneshot(
        Request::get("/claims")
            .header(header::AUTHORIZATION, "Bearer good")
            .body(Body::empty())
            .unwrap(),
    )
    .await
    .unwrap();
    assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
}
