//! Contract tests: `CorsLayer` answers as the Python `apply_cors`.
//!
//! `tests/fixtures/cors.json` is recorded by `scripts/python_cors_fixtures.py`:
//! the same requests against a FastAPI app per `CORSSettings`
//! configuration, with the status, the body and the CORS headers.

#![cfg(feature = "api")]

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{HeaderValue, Request, header::VARY};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use serde_json::{Map, Value};
use tempest_rust_sdk::api::{CorsLayer, CorsOptions};
use tower::ServiceExt;

const FIXTURES: &str = include_str!("fixtures/cors.json");

const COMPARED: [&str; 8] = [
    "access-control-allow-origin",
    "access-control-allow-credentials",
    "access-control-allow-methods",
    "access-control-allow-headers",
    "access-control-allow-private-network",
    "access-control-expose-headers",
    "access-control-max-age",
    "vary",
];

fn strings(value: Option<&Value>, default: &[&str]) -> Vec<String> {
    value.map_or_else(
        || default.iter().map(|item| (*item).to_owned()).collect(),
        |items| {
            items
                .as_array()
                .expect("list")
                .iter()
                .map(|item| item.as_str().expect("string").to_owned())
                .collect()
        },
    )
}

fn options(values: &Map<String, Value>) -> CorsOptions {
    let defaults: CorsOptions = CorsOptions::default();
    CorsOptions {
        origins: strings(values.get("CORS_ORIGINS"), &["*"]),
        origin_regex: values
            .get("CORS_ORIGIN_REGEX")
            .and_then(Value::as_str)
            .filter(|regex| !regex.is_empty())
            .map(ToOwned::to_owned),
        allow_credentials: values
            .get("CORS_ALLOW_CREDENTIALS")
            .and_then(Value::as_bool)
            .unwrap_or(defaults.allow_credentials),
        allow_methods: strings(values.get("CORS_ALLOW_METHODS"), &["*"]),
        allow_headers: strings(values.get("CORS_ALLOW_HEADERS"), &["*"]),
        expose_headers: strings(values.get("CORS_EXPOSE_HEADERS"), &["X-Request-ID"]),
        max_age: values
            .get("CORS_MAX_AGE")
            .and_then(Value::as_i64)
            .unwrap_or(defaults.max_age),
    }
}

fn app(options: CorsOptions) -> Router {
    Router::new()
        .route("/items", get(|| async { "ok" }))
        .route(
            "/vary",
            get(|| async {
                let mut response: Response = "ok".into_response();
                response
                    .headers_mut()
                    .insert(VARY, HeaderValue::from_static("Accept-Encoding"));
                response
            }),
        )
        .layer(CorsLayer::new(options).expect("valid options"))
}

#[tokio::test]
async fn every_case_matches_starlette() {
    let fixtures: Value = serde_json::from_str(FIXTURES).expect("valid JSON");
    let configurations: &Map<String, Value> = fixtures["configurations"]
        .as_object()
        .expect("configurations");
    let mut failures: Vec<String> = Vec::new();
    for case in fixtures["cases"].as_array().expect("cases") {
        let name: &str = case["configuration"].as_str().expect("name");
        let request: &Value = &case["request"];
        let mut builder = Request::builder()
            .method(request["method"].as_str().expect("method"))
            .uri(request["path"].as_str().expect("path"));
        for (key, value) in request["headers"].as_object().expect("headers") {
            builder = builder.header(key, value.as_str().expect("value"));
        }
        let response: Response = app(options(
            configurations[name].as_object().expect("configuration"),
        ))
        .oneshot(builder.body(Body::empty()).expect("request"))
        .await
        .expect("infallible");
        let status: u16 = response.status().as_u16();
        let mut headers: Map<String, Value> = Map::new();
        for key in COMPARED {
            if let Some(value) = response.headers().get(key) {
                headers.insert(
                    key.to_owned(),
                    Value::String(value.to_str().expect("ascii").to_owned()),
                );
            }
        }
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
        let mut expected: Map<String, Value> =
            case["headers"].as_object().expect("headers").clone();
        let expected_content_type: Option<Value> = expected.remove("content-type");
        let mut actual: Value = serde_json::json!({"status": status, "headers": headers});
        let mut wanted: Value = serde_json::json!({"status": case["status"], "headers": expected});
        if status != 405 {
            actual["body"] = Value::String(body);
            actual["content-type"] = content_type.map_or(Value::Null, Value::String);
            wanted["body"] = case["body"].clone();
            wanted["content-type"] = expected_content_type.unwrap_or(Value::Null);
        }
        if actual != wanted {
            failures.push(format!(
                "{name} {request}\n  rust:   {actual}\n  python: {wanted}"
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

#[test]
fn the_pattern_must_match_the_whole_origin() {
    let fixtures: Value = serde_json::from_str(FIXTURES).expect("valid JSON");
    let suffixed: bool = fixtures["cases"]
        .as_array()
        .expect("cases")
        .iter()
        .any(|case| {
            case["configuration"] == "regex"
                && case["request"]["headers"]["Origin"]
                    == "https://pr1.preview.example.com.evil.net"
                && case["headers"].get("access-control-allow-origin").is_none()
        });
    assert!(suffixed, "the fixture pins the fullmatch case");
}

#[tokio::test]
async fn a_websocket_handshake_is_left_alone() {
    let response: Response = app(CorsOptions::default())
        .oneshot(
            Request::builder()
                .uri("/items")
                .header("Origin", "https://app.example.com")
                .header("Upgrade", "websocket")
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("infallible");
    assert!(
        response
            .headers()
            .get("access-control-allow-origin")
            .is_none()
    );
    assert!(response.headers().get(VARY).is_none());
}

#[cfg(feature = "settings")]
#[test]
fn the_settings_become_the_options_apply_cors_builds() {
    use tempest_rust_sdk::settings::{BaseAppSettings, CorsSettings, SettingsSources};

    let defaults: CorsSettings = CorsSettings::load_from(SettingsSources::new()).expect("defaults");
    assert_eq!(CorsOptions::from(&defaults), CorsOptions::default());
    let custom: CorsSettings = CorsSettings::load_from(SettingsSources::new().with_envs([
        ("CORS_ORIGINS", "[\"https://a.com\"]"),
        ("CORS_ORIGIN_REGEX", "https://.*\\.a\\.com"),
        ("CORS_MAX_AGE", "60"),
    ]))
    .expect("custom");
    let options: CorsOptions = CorsOptions::from(&custom);
    assert_eq!(options.origins, ["https://a.com"]);
    assert_eq!(
        options.origin_regex.as_deref(),
        Some("https://.*\\.a\\.com")
    );
    assert_eq!(options.max_age, 60);
}
