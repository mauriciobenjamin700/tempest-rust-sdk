//! Contract tests: the Rust HTTP layer answers as the Python one.
//!
//! `tests/fixtures/api.json` is recorded from a FastAPI app built with the
//! Python SDK by `scripts/python_api_fixtures.py`. The app below has the
//! same routes; every case compares status, the SDK's headers and the raw
//! body.
#![cfg(feature = "api")]

use std::sync::Arc;

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::extract::{Path, Request};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Json, Response};
use axum::routing::get;
use serde_json::{Value, json};
use tempest_rust_sdk::api::{
    ExceptionHandlerOptions, HealthRouterOptions, LocaleResolverOptions, RequestIdMiddleware,
    health_check, make_health_router, make_locale_resolver, register_exception_handlers,
};
use tempest_rust_sdk::{
    AppError, ConflictException, Details, MessageCatalog, NotFoundException,
    default_message_catalog,
};
use tower::ServiceExt;

const FIXTURES: &str = include_str!("fixtures/api.json");

async fn get_item(Path(item_id): Path<String>) -> Result<Json<Value>, AppError> {
    if item_id != "1" {
        let mut details: Details = Details::new();
        details.insert("item_id".to_owned(), Value::from(item_id));
        return Err(NotFoundException {
            message: Some("Item not found".to_owned()),
            details,
            ..Default::default()
        }
        .into());
    }
    Ok(Json(json!({"id": item_id})))
}

async fn conflict() -> Result<(), AppError> {
    let mut details: Details = Details::new();
    details.insert("sku".to_owned(), Value::from("A-1"));
    Err(ConflictException {
        details,
        field: Some("sku".to_owned()),
        ..Default::default()
    }
    .into())
}

#[allow(clippy::unused_async)]
async fn boom() -> Response {
    panic!("secret detail")
}

async fn bad_request() -> StatusCode {
    StatusCode::BAD_REQUEST
}

async fn down() -> StatusCode {
    StatusCode::SERVICE_UNAVAILABLE
}

fn build_app(localized: bool, failing: bool) -> Router {
    let health: Router = make_health_router(HealthRouterOptions {
        checks: [(
            "cache".to_owned(),
            health_check(move || async move {
                assert!(!failing, "cache down");
                true
            }),
        )]
        .into_iter()
        .collect(),
        version: Some("1.2.3".to_owned()),
        ..HealthRouterOptions::default()
    })
    .expect("valid options");
    let routes: Router = Router::new()
        .route("/items/{item_id}", get(get_item))
        .route("/conflict", get(conflict))
        .route("/boom", get(boom))
        .route("/bad-request", get(bad_request))
        .route("/down", get(down))
        .merge(health);
    let options: ExceptionHandlerOptions = if localized {
        let catalog: Arc<MessageCatalog> = Arc::new(default_message_catalog());
        ExceptionHandlerOptions {
            locale_resolver: Some(make_locale_resolver(
                &LocaleResolverOptions::default(),
                Some(Arc::clone(&catalog)),
            )),
            catalog: Some(catalog),
            envelope_client_errors: true,
            ..ExceptionHandlerOptions::default()
        }
    } else {
        ExceptionHandlerOptions::default()
    };
    register_exception_handlers(routes, options).layer(RequestIdMiddleware::default())
}

async fn send(app: Router, case: &Value) -> (StatusCode, HeaderMap, String) {
    let mut request = Request::builder()
        .method(case["method"].as_str().expect("method"))
        .uri(case["path"].as_str().expect("path"));
    for (name, value) in case["request_headers"].as_object().expect("headers") {
        request = request.header(name, value.as_str().expect("header value"));
    }
    let response: Response = app
        .oneshot(request.body(Body::empty()).expect("request"))
        .await
        .expect("infallible")
        .into_response();
    let status: StatusCode = response.status();
    let headers: HeaderMap = response.headers().clone();
    let bytes = to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("body");
    (
        status,
        headers,
        String::from_utf8(bytes.to_vec()).expect("utf-8"),
    )
}

fn header(headers: &HeaderMap, name: &str) -> Value {
    headers.get(name).map_or(Value::Null, |value| {
        Value::from(value.to_str().expect("ascii header"))
    })
}

#[tokio::test]
async fn responses_match_python() {
    let fixtures: Value = serde_json::from_str(FIXTURES).expect("fixture is valid JSON");
    for case in fixtures["cases"].as_array().expect("cases") {
        let name: &str = case["name"].as_str().expect("name");
        let app: Router = build_app(
            case.get("localized").is_some_and(|flag| flag == true),
            case.get("failing").is_some_and(|flag| flag == true),
        );
        let (status, headers, mut body) = send(app, case).await;
        assert_eq!(
            u64::from(status.as_u16()),
            case["status"].as_u64().expect("status"),
            "status of {name}"
        );
        for (key, expected) in case["headers"].as_object().expect("headers") {
            let mut actual: Value = header(&headers, key);
            if expected == "<uuid4>" {
                let id: &str = actual.as_str().expect("generated id");
                let parsed: uuid::Uuid = id.parse().expect("generated id is a UUID");
                assert_eq!(parsed.get_version_num(), 4, "{name}");
                body = body.replace(id, "<uuid4>");
                actual = Value::from("<uuid4>");
            }
            if key == "allow" && expected == "GET" {
                assert_eq!(actual, "GET,HEAD", "D11: axum answers HEAD on a GET route");
                continue;
            }
            assert_eq!(&actual, expected, "header {key} of {name}");
        }
        assert_eq!(body, case["body"].as_str().expect("body"), "body of {name}");
    }
}

#[tokio::test]
async fn without_request_id_middleware_the_header_is_the_fallback() {
    let app: Router = register_exception_handlers(
        Router::new().route("/boom", get(boom)),
        ExceptionHandlerOptions::default(),
    );
    let case: Value = json!({
        "method": "GET",
        "path": "/boom",
        "request_headers": {"X-Request-ID": "not validated"},
    });
    let (status, headers, body) = send(app, &case).await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
    assert!(headers.get("x-request-id").is_none());
    assert_eq!(
        body,
        r#"{"detail":"Internal server error","code":"INTERNAL_SERVER_ERROR","details":{"request_id":"not validated"}}"#
    );
}

#[tokio::test]
async fn a_body_the_handler_wrote_is_left_alone() {
    let app: Router = register_exception_handlers(
        Router::new().route(
            "/teapot",
            get(|| async { (StatusCode::IM_A_TEAPOT, "short and stout") }),
        ),
        ExceptionHandlerOptions::default(),
    );
    let case: Value = json!({"method": "GET", "path": "/teapot", "request_headers": {}});
    let (status, _, body) = send(app, &case).await;
    assert_eq!(status, StatusCode::IM_A_TEAPOT);
    assert_eq!(body, "short and stout");
}
