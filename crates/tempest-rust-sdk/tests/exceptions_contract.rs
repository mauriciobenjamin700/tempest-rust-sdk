//! Contract tests: the Rust exceptions answer what the Python SDK answers.
//!
//! `tests/fixtures/exceptions.json` is recorded from a real `FastAPI` app by
//! `scripts/python_fixtures.py`. Every case compares status, `Retry-After`
//! and the raw body, byte for byte.

use std::collections::BTreeMap;

use axum::response::{IntoResponse, Response};
use serde_json::Value;
use tempest_rust_sdk::{
    AppError, AppException, ConflictException, Details, ForbiddenException,
    InvalidFilterValueException, MessageParams, MfaRequiredException, NegotiateOptions,
    NotFoundException, OrderByNotAllowedException, PageSizeTooLargeException,
    TooManyRequestsException, UnauthorizedException, UnknownFilterKeyException,
    ValidationException, default_message_catalog, parse_accept_language,
};

const FIXTURES: &str = include_str!("fixtures/exceptions.json");

fn fixtures() -> Value {
    serde_json::from_str(FIXTURES).expect("fixture is valid JSON")
}

fn details(pairs: &[(&str, Value)]) -> Details {
    pairs
        .iter()
        .map(|(key, value)| ((*key).to_owned(), value.clone()))
        .collect()
}

fn rust_cases() -> BTreeMap<&'static str, AppError> {
    BTreeMap::from([
        ("app_exception_default", AppError::default()),
        (
            "app_exception_custom",
            AppError {
                status_code: 418,
                code: "CUSTOM".to_owned(),
                message: "Custom failure".to_owned(),
                details: details(&[("b", 1.into()), ("a", 2.into())]),
                field: Some("email".to_owned()),
                ..Default::default()
            },
        ),
        ("not_found", NotFoundException::default().into()),
        (
            "not_found_message",
            NotFoundException {
                message: Some("User not found".to_owned()),
                details: details(&[("user_id", "42".into())]),
                ..Default::default()
            }
            .into(),
        ),
        ("conflict", ConflictException::default().into()),
        ("forbidden", ForbiddenException::default().into()),
        ("mfa_required", MfaRequiredException::default().into()),
        ("unauthorized", UnauthorizedException::default().into()),
        ("validation", ValidationException::default().into()),
        (
            "too_many_requests",
            TooManyRequestsException::default().into(),
        ),
        (
            "too_many_requests_retry",
            TooManyRequestsException {
                retry_after_seconds: Some(30),
                ..Default::default()
            }
            .into(),
        ),
        (
            "order_by_not_allowed",
            OrderByNotAllowedException {
                order_by: "hashed_password".to_owned(),
                allowed: Some(vec!["name".to_owned(), "created_at".to_owned()]),
                reason: None,
            }
            .into(),
        ),
        (
            "order_by_not_allowed_no_allowed",
            OrderByNotAllowedException {
                order_by: "hashed_password".to_owned(),
                allowed: None,
                reason: None,
            }
            .into(),
        ),
        (
            "page_size_too_large",
            PageSizeTooLargeException {
                page_size: 500,
                max_page_size: 100,
            }
            .into(),
        ),
        (
            "unknown_filter_key",
            UnknownFilterKeyException {
                filter_key: "usr_id".to_owned(),
            }
            .into(),
        ),
        (
            "invalid_filter_value",
            InvalidFilterValueException::new("created_at__between", &serde_json::json!([1])).into(),
        ),
        (
            "invalid_filter_value_long",
            InvalidFilterValueException::new("id__between", &serde_json::json!(["x".repeat(80)]))
                .into(),
        ),
        (
            "non_ascii",
            NotFoundException {
                message: Some("Usuário não encontrado — ç".to_owned()),
                details: details(&[("nome", "João".into())]),
                ..Default::default()
            }
            .into(),
        ),
    ])
}

async fn body_of(response: Response) -> String {
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("body is readable");
    String::from_utf8(bytes.to_vec()).expect("body is UTF-8")
}

#[tokio::test]
async fn every_python_case_has_a_rust_case() {
    let fixtures: Value = fixtures();
    let recorded: Vec<&String> = fixtures["responses"]
        .as_object()
        .expect("responses")
        .keys()
        .collect();
    let ported: Vec<&str> = rust_cases().into_keys().collect();
    let mut recorded_sorted: Vec<&str> = recorded.iter().map(|key| key.as_str()).collect();
    recorded_sorted.sort_unstable();
    assert_eq!(recorded_sorted, ported);
}

#[tokio::test]
async fn responses_match_python_byte_for_byte() {
    let fixtures: Value = fixtures();
    for (name, error) in rust_cases() {
        let expected: &Value = &fixtures["responses"][name];
        let response: Response = error.into_response();
        assert_eq!(
            u64::from(response.status().as_u16()),
            expected["status"].as_u64().expect("status"),
            "status of {name}",
        );
        assert_eq!(
            response.headers()["content-type"],
            "application/json",
            "content-type of {name}",
        );
        assert_eq!(
            response
                .headers()
                .get("retry-after")
                .map(|value| value.to_str().expect("ascii").to_owned()),
            expected["retry_after"].as_str().map(str::to_owned),
            "Retry-After of {name}",
        );
        assert_eq!(
            body_of(response).await,
            expected["body"].as_str().expect("body"),
            "body of {name}",
        );
    }
}

#[test]
fn catalog_resolves_like_python() {
    let catalog = default_message_catalog();
    for case in fixtures()["resolve"].as_array().expect("resolve") {
        let params: MessageParams = case["params"]
            .as_object()
            .expect("params")
            .iter()
            .map(|(key, value)| (key.clone(), value.as_str().expect("str").to_owned()))
            .collect();
        assert_eq!(
            catalog.resolve(
                case["key"].as_str().expect("key"),
                case["locale"].as_str().expect("locale"),
                Some(&params),
            ),
            case["expected"].as_str().map(str::to_owned),
            "resolve {case}",
        );
    }
}

#[test]
fn accept_language_parses_like_python() {
    for case in fixtures()["accept_language"].as_array().expect("cases") {
        let expected: Vec<String> = case["expected"]
            .as_array()
            .expect("expected")
            .iter()
            .map(|tag| tag.as_str().expect("tag").to_owned())
            .collect();
        assert_eq!(
            parse_accept_language(case["header"].as_str()),
            expected,
            "parse {case}",
        );
    }
}

#[test]
fn negotiation_matches_python() {
    let catalog = default_message_catalog();
    for case in fixtures()["negotiate"].as_array().expect("cases") {
        assert_eq!(
            catalog.negotiate(case["header"].as_str(), &NegotiateOptions::default()),
            case["expected"].as_str().expect("expected"),
            "negotiate {case}",
        );
    }
}

#[test]
fn derive_inherits_from_parent() {
    assert_eq!(PageSizeTooLargeException::STATUS_CODE, 422);
    assert_eq!(UnknownFilterKeyException::FIELD, Some("filters"));
    assert_eq!(
        <UnknownFilterKeyException as AppException>::MESSAGE,
        "Unknown filter field"
    );
}
