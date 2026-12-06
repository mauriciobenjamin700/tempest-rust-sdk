//! Contract tests: `FirebaseAuth` and `FirebaseUserResolver` answer as the
//! Python SDK's.
//!
//! `tests/fixtures/auth_firebase.json` is recorded by
//! `scripts/python_auth_firebase_fixtures.py` with the real
//! `firebase_admin` verifying tokens signed by two seeded RSA keys, whose
//! X.509 certificates its fake endpoint served. The fixture carries the
//! tokens and the JWKS of the same keys; here an axum server on a local
//! port serves that JWKS (with no `Cache-Control`, so every verification
//! fetches it, as the Python recorder's), or `503` while a step says
//! `"certs": "down"`. No request leaves the machine. The clock is the
//! fixture's `now` moved by each step's `advance`; each step compares the
//! status and the raw body.
#![cfg(feature = "firebase")]

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

use axum::body::{Body, to_bytes};
use axum::extract::{Request, State};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Extension, Json, Router};
use serde_json::{Value, json};
use tempest_rust_sdk::api::{ExceptionHandlerOptions, register_exception_handlers};
use tempest_rust_sdk::auth::firebase::{
    FirebaseAuth, FirebaseIdentity, FirebaseOptions, FirebaseUid, FirebaseUser,
    FirebaseUserResolver,
};
use tempest_rust_sdk::exceptions::AppError;
use tower::ServiceExt;

const FIXTURE: &str = include_str!("fixtures/auth_firebase.json");

#[derive(Clone)]
struct Certs {
    jwks: Value,
    down: Arc<AtomicBool>,
    max_age: Option<u64>,
    fetches: Arc<AtomicUsize>,
}

async fn certs(State(certs): State<Certs>) -> Response {
    certs.fetches.fetch_add(1, Ordering::SeqCst);
    if certs.down.load(Ordering::SeqCst) {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    }
    let mut response: Response = Json(certs.jwks.clone()).into_response();
    if let Some(max_age) = certs.max_age {
        response.headers_mut().insert(
            header::CACHE_CONTROL,
            format!("public, max-age={max_age}").parse().unwrap(),
        );
    }
    response
}

async fn serve(certs_state: Certs) -> String {
    let listener: tokio::net::TcpListener =
        tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port: u16 = listener.local_addr().unwrap().port();
    let router: Router = Router::new()
        .route("/jwks", get(certs))
        .with_state(certs_state);
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    format!("http://127.0.0.1:{port}/jwks")
}

fn account(project: &str) -> String {
    json!({"type": "service_account", "project_id": project}).to_string()
}

async fn identity(identity: FirebaseIdentity) -> Json<FirebaseIdentity> {
    Json(identity)
}

async fn optional(identity: Option<FirebaseIdentity>) -> Json<Value> {
    Json(json!({"identity": identity}))
}

async fn uid(FirebaseUid(uid): FirebaseUid) -> Json<Value> {
    Json(json!({"uid": uid}))
}

async fn user(FirebaseUser(user): FirebaseUser<Value>) -> Json<Value> {
    Json(user)
}

async fn optional_user(user: Option<FirebaseUser<Value>>) -> Json<Value> {
    Json(json!({"user": user.map(|FirebaseUser(user)| user)}))
}

async fn load(identity: FirebaseIdentity) -> Result<Option<Value>, AppError> {
    Ok((identity.uid != "ghost").then(|| json!({"id": format!("local-{}", identity.uid)})))
}

fn routes(prefix: &str, auth: FirebaseAuth) -> Router {
    Router::new()
        .route(&format!("{prefix}/identity"), get(identity))
        .route(&format!("{prefix}/optional"), get(optional))
        .route(&format!("{prefix}/uid"), get(uid))
        .route(&format!("{prefix}/user"), get(user))
        .route(&format!("{prefix}/optional-user"), get(optional_user))
        .layer(Extension(FirebaseUserResolver::new(auth.clone(), load)))
        .layer(Extension(auth))
}

async fn call(app: &Router, path: &str, authorization: Option<&str>) -> (u16, String) {
    let mut request = Request::get(path);
    if let Some(authorization) = authorization {
        request = request.header(header::AUTHORIZATION, authorization);
    }
    let response: Response = app
        .clone()
        .oneshot(request.body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status: u16 = response.status().as_u16();
    let body: Vec<u8> = to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap()
        .to_vec();
    (status, String::from_utf8(body).unwrap())
}

fn clock(now: &Arc<AtomicU64>) -> tempest_rust_sdk::core::Clock {
    let now: Arc<AtomicU64> = Arc::clone(now);
    Arc::new(move || f64::from_bits(now.load(Ordering::SeqCst)))
}

#[tokio::test(flavor = "multi_thread")]
async fn firebase_answers_as_python() {
    let fixture: Value = serde_json::from_str(FIXTURE).unwrap();
    let project: &str = fixture["project_id"].as_str().unwrap();
    let down: Arc<AtomicBool> = Arc::new(AtomicBool::new(false));
    let url: String = serve(Certs {
        jwks: fixture["jwks"].clone(),
        down: Arc::clone(&down),
        max_age: None,
        fetches: Arc::default(),
    })
    .await;
    #[expect(clippy::cast_precision_loss, reason = "a Unix time fits in f64")]
    let start: f64 = fixture["now"].as_i64().unwrap() as f64;
    let now: Arc<AtomicU64> = Arc::new(AtomicU64::new(start.to_bits()));
    let options = |clock_skew_seconds: u32| FirebaseOptions {
        credentials_json: Some(account(project)),
        clock_skew_seconds,
        certs_url: url.clone(),
        clock: clock(&now),
        ..FirebaseOptions::default()
    };
    let app: Router = register_exception_handlers(
        routes("", FirebaseAuth::new(options(0)).unwrap())
            .merge(routes("/skew", FirebaseAuth::new(options(30)).unwrap()))
            .merge(routes(
                "/disabled",
                FirebaseAuth::new(FirebaseOptions {
                    enabled: false,
                    ..FirebaseOptions::default()
                })
                .unwrap(),
            )),
        ExceptionHandlerOptions::default(),
    );
    let tokens: &Value = &fixture["tokens"];
    for (index, step) in fixture["steps"].as_array().unwrap().iter().enumerate() {
        let advance: f64 = step.get("advance").and_then(Value::as_f64).unwrap_or(0.0);
        let moved: f64 = f64::from_bits(now.load(Ordering::SeqCst)) + advance;
        now.store(moved.to_bits(), Ordering::SeqCst);
        down.store(
            step.get("certs").and_then(Value::as_str) == Some("down"),
            Ordering::SeqCst,
        );
        let authorization: Option<String> = step
            .get("authorization")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .or_else(|| {
                let name: &str = step.get("token")?.as_str()?;
                Some(format!("Bearer {}", tokens[name].as_str().unwrap()))
            });
        let (status, body): (u16, String) = call(
            &app,
            step["path"].as_str().unwrap(),
            authorization.as_deref(),
        )
        .await;
        let context: String = format!("step {index}: {} {:?}", step["path"], step.get("token"));
        assert_eq!(
            u64::from(status),
            step["status"].as_u64().unwrap(),
            "{context}"
        );
        assert_eq!(body, step["body"].as_str().unwrap(), "{context}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_keys_are_cached_for_their_max_age() {
    let fixture: Value = serde_json::from_str(FIXTURE).unwrap();
    let down: Arc<AtomicBool> = Arc::new(AtomicBool::new(false));
    let fetches: Arc<AtomicUsize> = Arc::default();
    let url: String = serve(Certs {
        jwks: fixture["jwks"].clone(),
        down: Arc::clone(&down),
        max_age: Some(600),
        fetches: Arc::clone(&fetches),
    })
    .await;
    #[expect(clippy::cast_precision_loss, reason = "a Unix time fits in f64")]
    let start: f64 = fixture["now"].as_i64().unwrap() as f64;
    let now: Arc<AtomicU64> = Arc::new(AtomicU64::new(start.to_bits()));
    let auth: FirebaseAuth = FirebaseAuth::new(FirebaseOptions {
        project_id: Some(fixture["project_id"].as_str().unwrap().to_owned()),
        certs_url: url,
        clock: clock(&now),
        ..FirebaseOptions::default()
    })
    .unwrap();
    let token: &str = fixture["tokens"]["valid"].as_str().unwrap();
    assert_eq!(auth.verify(token).await.unwrap().uid, "user-1");
    down.store(true, Ordering::SeqCst);
    assert_eq!(auth.verify(token).await.unwrap().uid, "user-1");
    assert_eq!(fetches.load(Ordering::SeqCst), 1);
    now.store((start + 600.0).to_bits(), Ordering::SeqCst);
    let error: AppError = auth.verify(token).await.unwrap_err();
    assert_eq!(error.code, "FIREBASE_UNAVAILABLE");
    assert_eq!(fetches.load(Ordering::SeqCst), 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn an_unreachable_endpoint_is_unavailable() {
    let fixture: Value = serde_json::from_str(FIXTURE).unwrap();
    let port: u16 = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let auth: FirebaseAuth = FirebaseAuth::new(FirebaseOptions {
        project_id: Some(fixture["project_id"].as_str().unwrap().to_owned()),
        certs_url: format!("http://127.0.0.1:{port}/jwks"),
        ..FirebaseOptions::default()
    })
    .unwrap();
    let error: AppError = auth
        .verify(fixture["tokens"]["valid"].as_str().unwrap())
        .await
        .unwrap_err();
    assert_eq!(error.code, "FIREBASE_UNAVAILABLE");
    assert_eq!(error.status_code, 401);
}

#[tokio::test]
async fn a_route_without_the_extension_answers_500() {
    let app: Router = register_exception_handlers(
        Router::new().route("/identity", get(identity)),
        ExceptionHandlerOptions::default(),
    );
    let (status, _): (u16, String) = call(&app, "/identity", Some("Bearer x")).await;
    assert_eq!(status, 500);
}
