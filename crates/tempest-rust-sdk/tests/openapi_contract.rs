//! Contract tests: the error responses and docs pages match the Python SDK.
//!
//! `tests/fixtures/openapi.json` is recorded by
//! `scripts/python_openapi_fixtures.py`: the error responses
//! `app.openapi()` produced for routes declared with `@raises` and
//! `error_responses(...)`, and the HTML FastAPI serves at `/docs`,
//! `/docs/oauth2-redirect` and `/redoc`. The exceptions below mirror the
//! Python ones of that script.
#![cfg(feature = "openapi")]

use std::collections::BTreeMap;

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::extract::Request;
use axum::http::StatusCode;
use serde_json::Value;
use tempest_rust_sdk::openapi::{
    DocsOptions, ErrorDoc, ErrorResponsesOptions, ErrorSet, Raises, docs_router, error_responses,
};
use tempest_rust_sdk::{
    AppException, ConflictException, ErrorResponseSchema, ForbiddenException,
    InvalidFilterValueException, MfaRequiredException, NotFoundException,
    OrderByNotAllowedException, PageSizeTooLargeException, TooManyRequestsException,
    UnauthorizedException, UnknownFilterKeyException, ValidationException, default_message_catalog,
};
use tower::ServiceExt;
use utoipa::openapi::RefOr;
use utoipa::openapi::response::Response;
use utoipa::{IntoResponses, OpenApi, PartialSchema};

const FIXTURES: &str = include_str!("fixtures/openapi.json");

/// Raised when the service does not exist.
///
/// The second line never reaches the summary.
#[derive(Debug, AppException)]
#[app_exception(
    parent = NotFoundException,
    code = "SERVICE_NOT_FOUND",
    message = "Service not found",
    field = "service_id",
    details_example = r#"{"service_id": "42"}"#
)]
struct ServiceNotFoundException;

/// Raised by the legacy lookup, which reuses the generic code.
#[derive(Debug, AppException)]
#[app_exception(parent = NotFoundException, code = "NOT_FOUND")]
struct LegacyNotFoundException;

#[derive(Debug, AppException)]
#[app_exception(parent = ConflictException, code = "NO_DOC", message = "No docstring here")]
struct NoDocException;

type Generic = (
    NotFoundException,
    ServiceNotFoundException,
    LegacyNotFoundException,
    ConflictException,
    NoDocException,
    UnauthorizedException,
    ForbiddenException,
    MfaRequiredException,
    ValidationException,
    TooManyRequestsException,
);

type Listing = (
    OrderByNotAllowedException,
    PageSizeTooLargeException,
    UnknownFilterKeyException,
    InvalidFilterValueException,
    NotFoundException,
    NotFoundException,
);

fn fixtures() -> Value {
    serde_json::from_str(FIXTURES).expect("valid JSON")
}

fn as_json(responses: &BTreeMap<String, RefOr<Response>>) -> Value {
    serde_json::to_value(responses).expect("serializes")
}

fn assert_route(route: &str, actual: &Value) {
    let fixtures: Value = fixtures();
    let expected: &Value = &fixtures["routes"][route];
    assert_eq!(actual, expected, "route {route}");
}

#[test]
fn raises_documents_every_generic_exception_as_python() {
    assert_route("/generic", &as_json(&Raises::<Generic>::responses()));
}

#[test]
fn a_catalog_localizes_the_examples_as_python() {
    let catalog = default_message_catalog();
    let listing: BTreeMap<String, RefOr<Response>> = error_responses(
        &Listing::error_docs(),
        &ErrorResponsesOptions {
            catalog: Some(&catalog),
            locale: Some("pt-BR"),
            ..Default::default()
        },
    );
    assert_route("/listing", &as_json(&listing));
    let english: BTreeMap<String, RefOr<Response>> = error_responses(
        &Generic::error_docs(),
        &ErrorResponsesOptions {
            catalog: Some(&catalog),
            locale: Some("en"),
            ..Default::default()
        },
    );
    assert_route("/english", &as_json(&english));
}

#[test]
fn a_description_overrides_the_generated_one() {
    let described: BTreeMap<String, RefOr<Response>> = error_responses(
        &[
            ErrorDoc::of::<NotFoundException>(),
            ErrorDoc::of::<ServiceNotFoundException>(),
            ErrorDoc::of::<ConflictException>(),
        ],
        &ErrorResponsesOptions {
            descriptions: BTreeMap::from([(404, "Lookups that miss".to_owned())]),
            ..Default::default()
        },
    );
    assert_route("/described", &as_json(&described));
}

#[test]
fn the_examples_are_sorted_by_key() {
    let responses: Value = as_json(&Raises::<Generic>::responses());
    let keys: Vec<&String> = responses["404"]["content"]["application/json"]["examples"]
        .as_object()
        .expect("examples")
        .keys()
        .collect();
    assert_eq!(
        keys,
        [
            "NOT_FOUND",
            "NOT_FOUND (LegacyNotFoundException)",
            "SERVICE_NOT_FOUND"
        ],
        "D11: utoipa keeps `examples` in a BTreeMap; Python keeps the declaration order"
    );
}

#[test]
fn the_component_is_the_python_one_but_the_any_of_title() {
    let mut expected: Value =
        serde_json::from_str(include_str!("../src/openapi/error_response_schema.json"))
            .expect("valid JSON");
    let actual: Value = serde_json::to_value(ErrorResponseSchema::schema()).expect("serializes");
    assert_ne!(actual, expected);
    let field: &mut serde_json::Map<String, Value> = expected["properties"]["field"]
        .as_object_mut()
        .expect("field");
    assert_eq!(
        field.remove("title"),
        Some(Value::from("Field")),
        "D11: utoipa's AnyOf has no title"
    );
    assert_eq!(actual, expected);
}

#[derive(OpenApi)]
#[openapi(
    info(title = "Tempest API"),
    paths(create_product),
    components(schemas(ErrorResponseSchema))
)]
struct ApiDoc;

#[utoipa::path(
    post,
    path = "/api/products",
    responses((status = 201, description = "Created"), Raises<(NotFoundException, ConflictException)>),
)]
#[allow(dead_code)]
fn create_product() {}

async fn fetch(app: Router, path: &str) -> (StatusCode, String, String) {
    let response = app
        .oneshot(Request::get(path).body(Body::empty()).expect("request"))
        .await
        .expect("infallible");
    let status: StatusCode = response.status();
    let content_type: String = response
        .headers()
        .get("content-type")
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .to_owned();
    let bytes = to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("body");
    (
        status,
        content_type,
        String::from_utf8(bytes.to_vec()).expect("utf-8"),
    )
}

#[tokio::test]
async fn the_docs_pages_are_the_fastapi_ones() {
    let fixtures: Value = fixtures();
    let app: Router = docs_router(&ApiDoc::openapi(), &DocsOptions::default());
    for path in ["/docs", "/docs/oauth2-redirect", "/redoc"] {
        let (status, content_type, body) = fetch(app.clone(), path).await;
        assert_eq!(status, StatusCode::OK, "{path}");
        assert_eq!(content_type, "text/html; charset=utf-8", "{path}");
        assert_eq!(
            body,
            fixtures["pages"][path].as_str().expect("page"),
            "{path}"
        );
    }
}

#[tokio::test]
async fn the_document_is_served_with_the_error_component() {
    let app: Router = docs_router(&ApiDoc::openapi(), &DocsOptions::default());
    let (status, content_type, body) = fetch(app, "/openapi.json").await;
    assert_eq!(
        (status, content_type.as_str()),
        (StatusCode::OK, "application/json")
    );
    let document: Value = serde_json::from_str(&body).expect("JSON");
    assert!(document["components"]["schemas"]["ErrorResponseSchema"].is_object());
    assert_eq!(
        document["paths"]["/api/products"]["post"]["responses"]["409"]["description"],
        "CONFLICT"
    );
}

#[tokio::test]
async fn a_page_left_out_is_not_served() {
    let app: Router = docs_router(
        &ApiDoc::openapi(),
        &DocsOptions {
            docs_url: None,
            redoc_url: None,
            ..Default::default()
        },
    );
    for path in ["/docs", "/docs/oauth2-redirect", "/redoc"] {
        assert_eq!(
            fetch(app.clone(), path).await.0,
            StatusCode::NOT_FOUND,
            "{path}"
        );
    }
}
