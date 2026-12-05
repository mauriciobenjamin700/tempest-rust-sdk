//! Contract tests: signed URLs are the Python ones, byte for byte.
//!
//! `tests/fixtures/signed_url.json` is recorded by
//! `scripts/python_idempotency_fixtures.py`: `sign_path` and `verify_path` at
//! fixed instants, and the answers of FastAPI routes gated by
//! `make_signed_path_dependency` behind the SDK exception handlers.

#![cfg(feature = "api")]

use axum::body::{Body, to_bytes};
use axum::extract::{Path, Request};
use axum::response::Response;
use axum::routing::get;
use axum::{Extension, Json, Router};
use chrono::{DateTime, TimeDelta, Utc};
use serde_json::{Value, json};
use tempest_rust_sdk::api::{
    ExceptionHandlerOptions, SignedPath, SignedPathAuth, SignedUrlError, VerifyPathError,
    register_exception_handlers, sign_path_at, verify_path_at,
};
use tower::ServiceExt;

const FIXTURES: &str = include_str!("fixtures/signed_url.json");

fn instant(text: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(text)
        .expect("ISO instant")
        .with_timezone(&Utc)
}

fn fixtures() -> Value {
    serde_json::from_str(FIXTURES).expect("valid JSON")
}

#[test]
fn signing_matches_python() {
    let mut failures: Vec<String> = Vec::new();
    for case in fixtures()["sign"].as_array().expect("sign") {
        let parts: &Vec<Value> = case["expires_in"].as_array().expect("expires_in");
        let expires_in: TimeDelta = TimeDelta::seconds(parts[0].as_i64().expect("seconds"))
            + TimeDelta::microseconds(parts[1].as_i64().expect("micros"));
        let result: Result<String, SignedUrlError> = sign_path_at(
            case["path"].as_str().expect("path"),
            case["secret"].as_str().expect("secret"),
            expires_in,
            case["purpose"].as_str().expect("purpose"),
            instant(case["now"].as_str().expect("now")),
        );
        let actual: Value = match result {
            Ok(url) => json!({"url": url}),
            Err(error @ SignedUrlError::OutOfRange) => {
                json!({"error": "OverflowError", "message": error.to_string()})
            }
            Err(error) => json!({"error": "ValueError", "message": error.to_string()}),
        };
        let wanted: Value = case.get("url").map_or_else(
            || json!({"error": case["error"], "message": case["message"]}),
            |url| json!({"url": url}),
        );
        if actual != wanted {
            failures.push(format!("{case}\n  rust: {actual}"));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn verification_matches_python() {
    let mut failures: Vec<String> = Vec::new();
    for case in fixtures()["verify"].as_array().expect("verify") {
        let result: Result<(), VerifyPathError> = verify_path_at(
            case["path"].as_str().expect("path"),
            case["expires"].as_i64().expect("expires"),
            case["signature"].as_str().expect("signature"),
            case["secret"].as_str().expect("secret"),
            case["purpose"].as_str().expect("purpose"),
            instant(case["now"].as_str().expect("now")),
        );
        let actual: Value = match result {
            Ok(()) => json!({"result": "ok"}),
            Err(VerifyPathError::Invalid) => json!({"result": "SIGNED_URL_INVALID"}),
            Err(VerifyPathError::Expired) => json!({"result": "SIGNED_URL_EXPIRED"}),
            Err(VerifyPathError::Material(error)) => {
                json!({"result": "ValueError", "message": error.to_string()})
            }
        };
        let mut wanted: Value = json!({"result": case["result"]});
        if let Some(message) = case.get("message") {
            wanted["message"] = message.clone();
        }
        if actual != wanted {
            failures.push(format!("{case}\n  rust: {actual}"));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

async fn read(Path(key): Path<String>, _: SignedPath) -> Json<Value> {
    Json(json!({"key": key}))
}

fn app() -> Router {
    let files: SignedPathAuth = SignedPathAuth::new("s3cret", "files").expect("material");
    let email: SignedPathAuth = SignedPathAuth::new("s3cret", "email-link").expect("material");
    let routes: Router = Router::new()
        .route("/files/{*key}", get(read))
        .route("/links/{*key}", get(read).route_layer(Extension(email)))
        .nest("/api", Router::new().route("/docs/{*key}", get(read)))
        .layer(Extension(files));
    register_exception_handlers(routes, ExceptionHandlerOptions::default())
}

#[tokio::test]
async fn every_request_matches_fastapi() {
    let router: Router = app();
    let mut failures: Vec<String> = Vec::new();
    for case in fixtures()["http"].as_array().expect("http") {
        let mut builder = Request::builder().uri(case["url"].as_str().expect("url"));
        for (name, value) in case["headers"].as_object().expect("headers") {
            builder = builder.header(name, value.as_str().expect("value"));
        }
        let response: Response = router
            .clone()
            .oneshot(builder.body(Body::empty()).expect("request"))
            .await
            .expect("infallible");
        let status: u16 = response.status().as_u16();
        let content_type: Option<String> = response
            .headers()
            .get("content-type")
            .map(|value| value.to_str().expect("ascii").to_owned());
        let body: String = String::from_utf8(
            to_bytes(response.into_body(), usize::MAX)
                .await
                .expect("body")
                .to_vec(),
        )
        .expect("utf-8");
        let actual: Value = json!({"status": status, "content_type": content_type, "body": body});
        let wanted: Value = json!({
            "status": case["status"],
            "content_type": case["content_type"],
            "body": case["body"],
        });
        if actual != wanted {
            let url: &str = case["url"].as_str().unwrap_or_default();
            failures.push(format!(
                "{}\n  rust:   {actual}\n  python: {wanted}",
                &url[..url.len().min(120)]
            ));
        }
    }
    assert!(
        failures.is_empty(),
        "{} mismatches:\n{}",
        failures.len(),
        failures.join("\n")
    );
}

#[tokio::test]
async fn a_route_without_the_extension_fails_with_500() {
    let router: Router = register_exception_handlers(
        Router::new().route("/files/{*key}", get(read)),
        ExceptionHandlerOptions::default(),
    );
    let response: Response = router
        .oneshot(
            Request::builder()
                .uri("/files/a?expires=1&signature=x")
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("infallible");
    assert_eq!(response.status().as_u16(), 500);
}

#[test]
fn empty_material_fails_at_build_time() {
    assert_eq!(
        SignedPathAuth::new("", "files")
            .expect_err("empty secret")
            .to_string(),
        "secret must be a non-empty string"
    );
    assert_eq!(
        SignedPathAuth::new("s3cret", "")
            .expect_err("empty purpose")
            .to_string(),
        "purpose must be a non-empty string"
    );
}
