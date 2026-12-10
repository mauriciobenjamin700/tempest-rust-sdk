//! Contract tests: `FirebaseAuth` with `check_revoked` answers as Python's
//! `FirebaseAuth(check_revoked=True)` and asks the backend what
//! `firebase_admin` asks.
//!
//! `tests/fixtures/firebase_revoked.json` is recorded by
//! `scripts/python_firebase_revoked_fixtures.py`: the real `firebase_admin`
//! verifies the ID token, then signs in with the service account and
//! calls `accounts:lookup`, both against `FakePushServer`. Here the same
//! server takes the token and lookup requests, an axum route serves the
//! signing keys, and every step compares the status, the body and the
//! requests the server got (the runtime-naming headers as `METRICS`).
#![cfg(feature = "firebase")]

#[path = "push_support/mod.rs"]
mod push_support;

use std::sync::Arc;

use axum::body::{Body, to_bytes};
use axum::extract::Request;
use axum::http::header;
use axum::response::Response;
use axum::routing::get;
use axum::{Extension, Json, Router};
use serde_json::{Value, json};
use tempest_rust_sdk::api::{ExceptionHandlerOptions, register_exception_handlers};
use tempest_rust_sdk::auth::firebase::{FirebaseAuth, FirebaseIdentity, FirebaseOptions};
use tempest_rust_sdk::retry::Sleep;
use tower::ServiceExt;

use push_support::FakePushServer;

const FIXTURE: &str = include_str!("fixtures/firebase_revoked.json");

const REDACTED: [&str; 2] = ["x-goog-api-client", "x-client-version"];

async fn identity(identity: FirebaseIdentity) -> Json<FirebaseIdentity> {
    Json(identity)
}

async fn optional(identity: Option<FirebaseIdentity>) -> Json<Value> {
    Json(json!({"identity": identity}))
}

fn routes(prefix: &str, auth: FirebaseAuth) -> Router {
    Router::new()
        .route(&format!("{prefix}/identity"), get(identity))
        .route(&format!("{prefix}/optional"), get(optional))
        .layer(Extension(auth))
}

async fn serve_keys(jwks: Value) -> String {
    let listener: tokio::net::TcpListener =
        tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port: u16 = listener.local_addr().unwrap().port();
    let router: Router = Router::new().route("/jwks", get(move || async move { Json(jwks) }));
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    format!("http://127.0.0.1:{port}/jwks")
}

fn redacted(received: &Value) -> Value {
    let mut received: Value = received.clone();
    for requests in received.as_object_mut().expect("paths").values_mut() {
        for request in requests.as_array_mut().expect("requests") {
            for pair in request["headers"].as_array_mut().expect("headers") {
                if REDACTED.iter().any(|name| pair[0] == *name) {
                    pair[1] = Value::from("METRICS");
                }
            }
        }
    }
    received
}

fn body_json(body: &str) -> Value {
    serde_json::from_str(body).unwrap_or_else(|_| Value::from(body))
}

#[tokio::test(flavor = "multi_thread")]
async fn check_revoked_answers_as_python() {
    let fixture: Value = serde_json::from_str(FIXTURE).unwrap();
    let server: FakePushServer = FakePushServer::start().await;
    let certs_url: String = serve_keys(fixture["jwks"].clone()).await;
    let mut account: Value = fixture["service_account"].clone();
    account["token_uri"] = Value::from(format!("http://127.0.0.1:{}/token", server.port));
    #[expect(clippy::cast_precision_loss, reason = "a Unix time fits in f64")]
    let now: f64 = fixture["now"].as_i64().unwrap() as f64;
    let sleep: Sleep = Arc::new(|_| Box::pin(async {}));
    let auth = || {
        FirebaseAuth::new(FirebaseOptions {
            credentials_json: Some(account.to_string()),
            certs_url: certs_url.clone(),
            clock: Arc::new(move || now),
            check_revoked: true,
            identity_toolkit_url: format!("http://127.0.0.1:{}/v1", server.port),
            sleep: Arc::clone(&sleep),
            ..FirebaseOptions::default()
        })
        .unwrap()
    };
    let app: Router = register_exception_handlers(
        routes("", auth()).merge(routes("/cold", auth())),
        ExceptionHandlerOptions::default(),
    );
    let steps: &Vec<Value> = fixture["steps"].as_array().unwrap();
    assert_eq!(steps.len(), 23);
    for (index, step) in steps.iter().enumerate() {
        for (path, replies) in step["replies"].as_object().unwrap() {
            server.set(path, replies.as_array().unwrap());
        }
        let token: &str = fixture["tokens"][step["token"].as_str().unwrap()]
            .as_str()
            .unwrap();
        let request = Request::get(step["path"].as_str().unwrap())
            .header(header::AUTHORIZATION, format!("Bearer {token}"))
            .body(Body::empty())
            .unwrap();
        let response: Response = app.clone().oneshot(request).await.unwrap();
        let status: u16 = response.status().as_u16();
        let body: Vec<u8> = to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap()
            .to_vec();
        let body: String = String::from_utf8(body).unwrap();
        let received: Value = redacted(&server.take());
        for path in step["replies"].as_object().unwrap().keys() {
            server.set(path, &[]);
        }
        assert_eq!(
            json!({"status": status, "body": body_json(&body), "received": received}),
            json!({
                "status": step["status"],
                "body": body_json(step["body"].as_str().unwrap()),
                "received": step["received"],
            }),
            "step {index}: {} {}",
            step["path"],
            step["token"]
        );
    }
}

#[test]
fn check_revoked_needs_a_service_account() {
    let error = FirebaseAuth::new(FirebaseOptions {
        project_id: Some("demo-project".to_owned()),
        check_revoked: true,
        ..FirebaseOptions::default()
    })
    .unwrap_err();
    assert!(
        error.0.starts_with("check_revoked needs a service account"),
        "{}",
        error.0
    );
}
