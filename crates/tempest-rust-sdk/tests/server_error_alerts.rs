//! `on_server_error` end to end: what `register_exception_handlers` reports
//! on each `5xx` path, and the alert it turns into.
//!
//! The Rust-only facts of the report are fixed here (D11): `kind` is
//! `"panic"`, the error `code` or `"HTTPException"`, since Rust has no
//! exception class to name; the message is Python's `str(exc)` shape.
#![cfg(feature = "api")]

use std::sync::{Arc, Mutex};

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use axum::routing::get;
use serde_json::{Value, json};
use tempest_rust_sdk::alerts::{
    AlertChannel, AlertNotifier, AlertNotifierOptions, AlertSchema, AlertSourceEnum,
    MakeServerErrorAlertOptions, make_server_error_alert, static_recipients,
};
use tempest_rust_sdk::api::{
    ExceptionHandlerOptions, RequestIdMiddleware, ServerError, ServerErrorCallback,
    register_exception_handlers,
};
use tempest_rust_sdk::core::{BoxError, BoxFuture};
use tempest_rust_sdk::{AppError, NotFoundException};
use tower::ServiceExt;

type Reports = Arc<Mutex<Vec<ServerError>>>;

async fn boom() -> &'static str {
    panic!("token=abc exploded")
}

async fn gateway() -> Result<String, AppError> {
    Err(AppError {
        status_code: 502,
        code: "PAYMENT_GATEWAY_DOWN".to_owned(),
        message: "Gateway down".to_owned(),
        ..AppError::default()
    })
}

async fn unavailable() -> StatusCode {
    StatusCode::SERVICE_UNAVAILABLE
}

async fn missing() -> Result<String, AppError> {
    Err(NotFoundException::default().into())
}

fn app(callback: ServerErrorCallback) -> Router {
    let routes: Router = Router::new()
        .route("/users/{user_id}", get(boom))
        .route("/pay", get(gateway))
        .route("/down", get(unavailable))
        .route("/missing", get(missing));
    register_exception_handlers(
        routes,
        ExceptionHandlerOptions {
            on_server_error: Some(callback),
            ..ExceptionHandlerOptions::default()
        },
    )
    .layer(RequestIdMiddleware::default())
}

fn recording(reports: &Reports) -> ServerErrorCallback {
    let reports: Reports = Arc::clone(reports);
    Arc::new(move |error: ServerError| {
        reports.lock().expect("lock").push(error);
        Box::pin(async { Ok::<(), BoxError>(()) })
    })
}

async fn call(app: &Router, uri: &str) -> StatusCode {
    let request: Request<Body> = Request::builder()
        .uri(uri)
        .header("x-request-id", "req-7")
        .body(Body::empty())
        .expect("request");
    app.clone()
        .oneshot(request)
        .await
        .expect("answers")
        .status()
}

async fn settle() {
    for _ in 0..10 {
        tokio::task::yield_now().await;
    }
}

#[tokio::test]
async fn every_5xx_path_is_reported_once_and_a_4xx_never() {
    let reports: Reports = Arc::new(Mutex::new(Vec::new()));
    let app: Router = app(recording(&reports));
    assert_eq!(
        call(&app, "/users/42").await,
        StatusCode::INTERNAL_SERVER_ERROR
    );
    assert_eq!(call(&app, "/pay").await, StatusCode::BAD_GATEWAY);
    assert_eq!(call(&app, "/down").await, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(call(&app, "/missing").await, StatusCode::NOT_FOUND);
    assert_eq!(call(&app, "/nowhere").await, StatusCode::NOT_FOUND);
    settle().await;
    let seen: Vec<Value> = reports
        .lock()
        .expect("lock")
        .iter()
        .map(|error| {
            json!([
                error.method,
                error.path,
                error.route,
                error.status,
                error.kind,
                error.message,
                error.request_id
            ])
        })
        .collect();
    assert_eq!(
        seen,
        vec![
            json!([
                "GET",
                "/users/42",
                "/users/{user_id}",
                500,
                "panic",
                "token=abc exploded",
                "req-7"
            ]),
            json!([
                "GET",
                "/pay",
                "/pay",
                502,
                "PAYMENT_GATEWAY_DOWN",
                "502: Gateway down",
                "req-7"
            ]),
            json!([
                "GET",
                "/down",
                "/down",
                503,
                "HTTPException",
                "503: Service Unavailable",
                "req-7"
            ]),
        ]
    );
}

#[tokio::test]
async fn a_failing_callback_does_not_touch_the_response() {
    let failing: ServerErrorCallback =
        Arc::new(|_| Box::pin(async { Err::<(), BoxError>("notifier down".into()) }));
    let app: Router = app(failing);
    assert_eq!(
        call(&app, "/users/1").await,
        StatusCode::INTERNAL_SERVER_ERROR
    );
    settle().await;
}

struct Keep(Arc<Mutex<Vec<AlertSchema>>>);

impl AlertChannel for Keep {
    fn send<'a>(
        &'a self,
        alert: &'a AlertSchema,
        _recipients: &'a [String],
    ) -> BoxFuture<'a, Result<(), BoxError>> {
        self.0.lock().expect("lock").push(alert.clone());
        Box::pin(async { Ok(()) })
    }
}

#[tokio::test]
async fn a_panic_becomes_one_redacted_alert_per_window() {
    let delivered: Arc<Mutex<Vec<AlertSchema>>> = Arc::new(Mutex::new(Vec::new()));
    let notifier: AlertNotifier = AlertNotifier::new(
        Arc::new(Keep(Arc::clone(&delivered))),
        static_recipients(&["ops@example.com"]),
        AlertNotifierOptions {
            environment: Some("production".to_owned()),
            ..AlertNotifierOptions::default()
        },
    )
    .expect("valid");
    let app: Router = app(make_server_error_alert(
        notifier,
        MakeServerErrorAlertOptions::default(),
    ));
    call(&app, "/users/1").await;
    call(&app, "/users/2").await;
    settle().await;
    let delivered = delivered.lock().expect("lock");
    assert_eq!(delivered.len(), 1);
    let alert: &AlertSchema = &delivered[0];
    assert_eq!(alert.source, AlertSourceEnum::ApiServerError);
    assert_eq!(alert.title, "500 GET /users/{user_id}: panic");
    assert_eq!(alert.summary, "token=[REDACTED] exploded");
    assert_eq!(alert.environment.as_deref(), Some("production"));
    assert_eq!(
        alert.details.get("request_id").map(String::as_str),
        Some("req-7")
    );
}

#[tokio::test]
async fn dispatch_runs_in_the_background_and_drain_waits() {
    let delivered: Arc<Mutex<Vec<AlertSchema>>> = Arc::new(Mutex::new(Vec::new()));
    let notifier: AlertNotifier = AlertNotifier::new(
        Arc::new(Keep(Arc::clone(&delivered))),
        static_recipients(&["ops@example.com"]),
        AlertNotifierOptions::default(),
    )
    .expect("valid");
    for fingerprint in ["a", "b", "a"] {
        let alert: AlertSchema =
            AlertSchema::new(AlertSourceEnum::AppError, fingerprint, "t", "s").expect("valid");
        notifier.dispatch(alert).expect("inside a runtime");
    }
    notifier.drain().await;
    assert_eq!(delivered.lock().expect("lock").len(), 2);
    notifier.drain().await;
}

#[test]
fn dispatch_outside_a_runtime_is_an_error() {
    let notifier: AlertNotifier = AlertNotifier::new(
        Arc::new(Keep(Arc::new(Mutex::new(Vec::new())))),
        static_recipients(&["ops@example.com"]),
        AlertNotifierOptions::default(),
    )
    .expect("valid");
    let alert: AlertSchema =
        AlertSchema::new(AlertSourceEnum::AppError, "a", "t", "s").expect("valid");
    assert!(notifier.dispatch(alert).is_err());
}

#[test]
fn an_empty_fingerprint_is_refused_as_pydantic_does() {
    let error = AlertSchema::new(AlertSourceEnum::AppError, "", "t", "s").expect_err("refused");
    let tempest_rust_sdk::schemas::ValidateError::Fields(items) = error else {
        panic!("field errors");
    };
    assert_eq!(
        serde_json::to_value(&items).expect("serializes"),
        json!([{
            "type": "string_too_short",
            "loc": ["fingerprint"],
            "msg": "String should have at least 1 character",
            "input": "",
            "ctx": {"min_length": 1},
        }])
    );
}
