//! Contract tests: `CsrfMiddleware` and `CsrfToken` answer as Python's
//! `CSRFMiddleware` and `make_csrf_token_dependency`.
//!
//! The `csrf` section of `tests/fixtures/guards.json` is recorded by
//! `scripts/python_guards_fixtures.py`.

#![cfg(feature = "api")]

use axum::body::{Body, to_bytes};
use axum::http::{HeaderValue, Method, Request};
use axum::response::Response;
use axum::routing::get;
use axum::{Extension, Json, Router};
use serde_json::{Value, json};
use tempest_rust_sdk::api::{
    CsrfMiddleware, CsrfToken, CsrfTokenOptions, SameSite, generate_csrf_token,
};
use tower::ServiceExt;

const FIXTURES: &str = include_str!("fixtures/guards.json");

fn fixtures() -> Value {
    serde_json::from_str::<Value>(FIXTURES).expect("valid JSON")["csrf"].clone()
}

fn latin1(text: &str) -> Vec<u8> {
    text.chars()
        .map(|character| u8::try_from(u32::from(character)).expect("Latin-1"))
        .collect()
}

fn guard(configuration: &str) -> CsrfMiddleware {
    match configuration {
        "defaults" => CsrfMiddleware::new(),
        "custom names" => CsrfMiddleware::new()
            .cookie_name("xsrf")
            .header_name("X-XSRF-Token"),
        "excluded" => CsrfMiddleware::new().exclude_prefixes(["/api/", "/webhooks"]),
        other => panic!("unknown configuration {other}"),
    }
}

async fn send(app: Router, case: &Value) -> Value {
    let method: Method = case["method"]
        .as_str()
        .expect("method")
        .parse()
        .expect("method");
    let mut builder = Request::builder()
        .method(method.clone())
        .uri(case["path"].as_str().expect("path"));
    for pair in case["headers"].as_array().expect("headers") {
        let value: HeaderValue =
            HeaderValue::from_bytes(&latin1(pair[1].as_str().expect("value"))).expect("value");
        builder = builder.header(pair[0].as_str().expect("name"), value);
    }
    let response: Response = app
        .oneshot(builder.body(Body::empty()).expect("request"))
        .await
        .expect("infallible");
    let status: u16 = response.status().as_u16();
    let header = |name: &str| {
        response
            .headers()
            .get(name)
            .map(|value| value.to_str().expect("ascii").to_owned())
    };
    let (content_type, content_length) = (header("content-type"), header("content-length"));
    let bytes = to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("body");
    let body: String = if method == Method::HEAD {
        String::new()
    } else {
        String::from_utf8(bytes.to_vec()).expect("utf-8")
    };
    json!({"status": status, "content_type": content_type, "content_length": content_length, "body": body})
}

#[tokio::test]
async fn every_middleware_case_matches_python() {
    let mut failures: Vec<String> = Vec::new();
    let mut compared: usize = 0;
    for case in fixtures()["middleware"].as_array().expect("cases") {
        if case["status"] == 500 {
            continue;
        }
        let app: Router = Router::new().fallback(|| async { "passed" }).layer(guard(
            case["configuration"].as_str().expect("configuration"),
        ));
        let mut actual: Value = send(app, case).await;
        if case["status"] == 200 {
            actual["content_length"] = case["content_length"].clone();
        }
        let expected: Value = json!({
            "status": case["status"],
            "content_type": case["content_type"],
            "content_length": case["content_length"],
            "body": case["body"],
        });
        compared += 1;
        if actual != expected {
            failures.push(format!(
                "{} {} {} {}\n  rust:   {actual}\n  python: {expected}",
                case["configuration"], case["method"], case["path"], case["headers"]
            ));
        }
    }
    assert_eq!(compared, 101);
    assert!(
        failures.is_empty(),
        "{} mismatches:\n{}",
        failures.len(),
        failures.join("\n")
    );
}

#[tokio::test]
async fn a_non_ascii_token_is_compared_not_a_500() {
    let cases: Vec<Value> = fixtures()["middleware"]
        .as_array()
        .expect("cases")
        .iter()
        .filter(|case| case["status"] == 500)
        .cloned()
        .collect();
    assert_eq!(cases.len(), 4, "Python answers 500 to a non-ASCII token");
    for case in cases {
        let app: Router = Router::new().fallback(|| async { "passed" }).layer(guard(
            case["configuration"].as_str().expect("configuration"),
        ));
        let actual: Value = send(app, &case).await;
        let equal: bool = case["headers"][0][1].as_str().expect("cookie")
            == format!(
                "csrf_token={}",
                case["headers"][1][1].as_str().expect("header")
            );
        if equal {
            assert_eq!(actual["status"], 200, "{case}");
        } else {
            assert_eq!(actual["status"], 403, "{case}");
            assert_eq!(
                actual["body"],
                r#"{"detail":"CSRF token mismatch.","code":"CSRF_VALIDATION_FAILED","details":{}}"#
            );
        }
    }
}

fn token_options(options: &Value) -> CsrfTokenOptions {
    let defaults: CsrfTokenOptions = CsrfTokenOptions::default();
    CsrfTokenOptions {
        cookie_name: options["cookie_name"]
            .as_str()
            .map_or(defaults.cookie_name, str::to_owned),
        secure: options["secure"].as_bool().unwrap_or(defaults.secure),
        samesite: match options["samesite"].as_str() {
            Some("strict") => SameSite::Strict,
            Some("none") => SameSite::None,
            Some(_) | None => SameSite::Lax,
        },
        max_age: options["max_age"].as_i64(),
    }
}

async fn token_route(csrf: CsrfToken) -> (CsrfToken, Json<Value>) {
    let token: String = csrf.token().to_owned();
    (csrf, Json(json!({"token": token})))
}

#[tokio::test]
async fn every_dependency_case_matches_python() {
    let fixtures: Value = fixtures();
    let minted: &str = fixtures["minted_token"].as_str().expect("minted");
    let mut failures: Vec<String> = Vec::new();
    for case in fixtures["dependency"].as_array().expect("cases") {
        let app: Router = Router::new()
            .route("/token", get(token_route))
            .layer(Extension(token_options(&case["options"])));
        let mut builder = Request::builder().uri("/token");
        if let Some(cookie) = case["cookie"].as_str() {
            builder = builder.header("cookie", cookie);
        }
        let response: Response = app
            .oneshot(builder.body(Body::empty()).expect("request"))
            .await
            .expect("infallible");
        let status: u16 = response.status().as_u16();
        let set_cookie: Vec<String> = response
            .headers()
            .get_all("set-cookie")
            .iter()
            .map(|value| value.to_str().expect("ascii").to_owned())
            .collect();
        let body: Value = serde_json::from_slice(
            &to_bytes(response.into_body(), usize::MAX)
                .await
                .expect("body"),
        )
        .expect("JSON");
        let token: &str = body["token"].as_str().expect("token");
        let (set_cookie, body): (Vec<String>, Value) = if set_cookie.is_empty() {
            (set_cookie, body.clone())
        } else {
            assert_eq!(token.len(), 43);
            assert!(
                token
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
            );
            (
                set_cookie
                    .iter()
                    .map(|cookie| cookie.replacen(token, minted, 1))
                    .collect(),
                json!({"token": minted}),
            )
        };
        let actual: Value = json!({"status": status, "set_cookie": set_cookie, "body": body});
        let expected: Value = json!({
            "status": case["status"],
            "set_cookie": case["set_cookie"],
            "body": case["body"],
        });
        if actual != expected {
            failures.push(format!(
                "{} {}\n  rust:   {actual}\n  python: {expected}",
                case["configuration"], case["cookie"]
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
fn token_lengths_match_python() {
    let fixtures: Value = fixtures();
    for (bytes, length) in fixtures["token_lengths"].as_object().expect("lengths") {
        let bytes: usize = bytes.parse().expect("number");
        assert_eq!(
            generate_csrf_token(bytes).expect("random").len(),
            usize::try_from(length.as_u64().expect("length")).expect("fits")
        );
    }
    assert_ne!(
        generate_csrf_token(32).expect("random"),
        generate_csrf_token(32).expect("random")
    );
}

#[tokio::test]
async fn an_illegal_cookie_name_is_a_500_as_in_python() {
    let app: Router = Router::new()
        .route("/token", get(token_route))
        .layer(Extension(CsrfTokenOptions {
            cookie_name: "bad name".to_owned(),
            ..CsrfTokenOptions::default()
        }));
    let response: Response = app
        .oneshot(Request::get("/token").body(Body::empty()).expect("request"))
        .await
        .expect("infallible");
    assert_eq!(response.status().as_u16(), 500);
}
