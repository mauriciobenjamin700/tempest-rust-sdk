//! Contract tests: the token-type helpers and the bearer/MFA extractors
//! answer as Python's `token_types` and `make_bearer_token_dependency` /
//! `make_mfa_required_dependency`.
//!
//! `tests/fixtures/bearer.json` is recorded by
//! `scripts/python_bearer_fixtures.py` from a FastAPI app built with the
//! Python SDK. The router below has the same routes; every request case
//! compares status, `content-type`, `www-authenticate` and the raw body.
#![cfg(all(feature = "api", feature = "auth"))]

use std::sync::Arc;

use axum::body::{Body, to_bytes};
use axum::extract::Request;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Json, Response};
use axum::routing::get;
use axum::{Extension, Router};
use serde_json::{Map, Value, json};
use tempest_rust_sdk::api::{ExceptionHandlerOptions, register_exception_handlers};
use tempest_rust_sdk::auth::{
    ACCESS_TOKEN_TYPE, ACT_CLAIM, AMR_CLAIM, AMR_EMAIL_LINK, AMR_EXTERNAL, AMR_HARDWARE_KEY,
    AMR_OTP, AMR_PASSWORD, BearerToken, BearerTokenAuth, BearerTokenOptions,
    DEFAULT_LEGACY_TYPE_CLAIMS, JwtOptions, JwtUtils, MFA_AMR, MFA_AMR_METHODS, MFA_TOKEN_TYPE,
    MfaRequiredAuth, MfaRequiredOptions, MfaToken, PASSWORD_AMR, REFRESH_TOKEN_TYPE,
    STREAM_TOKEN_TYPE, TokenTypeOptions, token_actor, token_amr, token_type_allowed,
};
use tempest_rust_sdk::{AppError, MISSING_TOKEN_MESSAGE};
use tower::ServiceExt;

const FIXTURES: &str = include_str!("fixtures/bearer.json");

fn fixtures() -> Value {
    serde_json::from_str(FIXTURES).expect("fixture is valid JSON")
}

fn strings(value: &Value) -> Vec<String> {
    value
        .as_array()
        .expect("array")
        .iter()
        .map(|item| item.as_str().expect("string").to_owned())
        .collect()
}

#[test]
fn constants_match_python() {
    let fixtures: Value = fixtures();
    let rust: Value = json!({
        "ACCESS_TOKEN_TYPE": ACCESS_TOKEN_TYPE,
        "ACT_CLAIM": ACT_CLAIM,
        "AMR_CLAIM": AMR_CLAIM,
        "AMR_EMAIL_LINK": AMR_EMAIL_LINK,
        "AMR_EXTERNAL": AMR_EXTERNAL,
        "AMR_HARDWARE_KEY": AMR_HARDWARE_KEY,
        "AMR_OTP": AMR_OTP,
        "AMR_PASSWORD": AMR_PASSWORD,
        "DEFAULT_LEGACY_TYPE_CLAIMS": DEFAULT_LEGACY_TYPE_CLAIMS,
        "MFA_AMR": MFA_AMR,
        "MFA_AMR_METHODS": MFA_AMR_METHODS,
        "MFA_TOKEN_TYPE": MFA_TOKEN_TYPE,
        "PASSWORD_AMR": PASSWORD_AMR,
        "REFRESH_TOKEN_TYPE": REFRESH_TOKEN_TYPE,
        "STREAM_TOKEN_TYPE": STREAM_TOKEN_TYPE,
    });
    assert_eq!(rust, fixtures["constants"]);
    assert_eq!(
        MISSING_TOKEN_MESSAGE,
        fixtures["missing_token_message"].as_str().expect("message")
    );
}

#[test]
fn token_type_allowed_matches_python() {
    let fixtures: Value = fixtures();
    let cases: &Vec<Value> = fixtures["token_type_allowed"].as_array().expect("cases");
    assert!(!cases.is_empty());
    for case in cases {
        let accepted: Vec<String> = strings(&case["accepted"]);
        let legacy_claims: Vec<String> = strings(&case["legacy_claims"]);
        let options: TokenTypeOptions<'_> = TokenTypeOptions {
            strict: case["strict"].as_bool().expect("strict"),
            legacy_claims: &legacy_claims,
        };
        assert_eq!(
            token_type_allowed(
                case["payload"].as_object().expect("payload"),
                &accepted,
                options
            ),
            case["expected"].as_bool().expect("expected"),
            "{case}"
        );
    }
}

#[test]
fn token_actor_and_amr_match_python() {
    let fixtures: Value = fixtures();
    for case in fixtures["token_actor"].as_array().expect("cases") {
        let actual: Value = token_actor(case["payload"].as_object().expect("payload"))
            .map_or(Value::Null, Value::from);
        assert_eq!(actual, case["expected"], "{case}");
    }
    for case in fixtures["token_amr"].as_array().expect("cases") {
        let actual: Value = token_amr(case["payload"].as_object().expect("payload"))
            .map_or(Value::Null, Value::from);
        assert_eq!(actual, case["expected"], "{case}");
    }
}

async fn claims(BearerToken(claims): BearerToken) -> Json<Value> {
    Json(json!({"claims": claims}))
}

async fn soft_claims(token: Option<BearerToken>) -> Json<Value> {
    Json(json!({"claims": token.map(|BearerToken(claims)| claims)}))
}

async fn mfa_claims(MfaToken(claims): MfaToken) -> Json<Value> {
    Json(json!({"claims": claims}))
}

fn bearer(tokens: &Arc<JwtUtils>, options: BearerTokenOptions) -> Extension<BearerTokenAuth> {
    Extension(BearerTokenAuth::new(Arc::clone(tokens), options))
}

fn build_app(secret: &str) -> Router {
    let tokens: Arc<JwtUtils> = Arc::new(JwtUtils::new(secret, JwtOptions::default()));
    let cookie: Option<String> = Some("access_token".to_owned());
    let routes: Router = Router::new()
        .route("/me", get(claims))
        .route("/factory", get(claims))
        .route("/soft", get(soft_claims))
        .route(
            "/refresh",
            get(claims).route_layer(bearer(
                &tokens,
                BearerTokenOptions {
                    accepted_typ: vec![REFRESH_TOKEN_TYPE.to_owned()],
                    ..BearerTokenOptions::default()
                },
            )),
        )
        .route(
            "/strict",
            get(claims).route_layer(bearer(
                &tokens,
                BearerTokenOptions {
                    strict: true,
                    legacy_claims: vec!["type".to_owned()],
                    ..BearerTokenOptions::default()
                },
            )),
        )
        .route(
            "/custom",
            get(claims).route_layer(bearer(
                &tokens,
                BearerTokenOptions {
                    error_message: "Faça login".to_owned(),
                    ..BearerTokenOptions::default()
                },
            )),
        )
        .route(
            "/cookie",
            get(claims).route_layer(bearer(
                &tokens,
                BearerTokenOptions {
                    cookie_name: cookie.clone(),
                    query_param: Some("access_token".to_owned()),
                    ..BearerTokenOptions::default()
                },
            )),
        )
        .route("/mfa", get(mfa_claims))
        .route(
            "/mfa-custom",
            get(mfa_claims).route_layer(Extension(MfaRequiredAuth::new(
                Arc::clone(&tokens),
                MfaRequiredOptions {
                    methods: vec![AMR_OTP.to_owned(), AMR_HARDWARE_KEY.to_owned()],
                    cookie_name: cookie,
                    unauthorized_message: "Sem token".to_owned(),
                    forbidden_message: "Precisa de MFA".to_owned(),
                    ..MfaRequiredOptions::default()
                },
            ))),
        )
        .layer(bearer(&tokens, BearerTokenOptions::default()))
        .layer(Extension(MfaRequiredAuth::new(
            Arc::clone(&tokens),
            MfaRequiredOptions::default(),
        )));
    register_exception_handlers(routes, ExceptionHandlerOptions::default())
}

async fn send(app: Router, case: &Value) -> (StatusCode, HeaderMap, String) {
    let mut request = Request::builder().uri(case["path"].as_str().expect("path"));
    if let Some(authorization) = case.get("authorization").and_then(Value::as_str) {
        request = request.header("authorization", authorization);
    }
    if let Some(cookie) = case.get("cookie").and_then(Value::as_str) {
        request = request.header("cookie", cookie);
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

#[tokio::test]
async fn responses_match_python() {
    let fixtures: Value = fixtures();
    let app: Router = build_app(fixtures["secret"].as_str().expect("secret"));
    let cases: &Vec<Value> = fixtures["cases"].as_array().expect("cases");
    assert!(cases.len() > 60);
    let mut failures: Vec<String> = Vec::new();
    for case in cases {
        let name: &str = case["name"].as_str().expect("name");
        let (status, headers, body) = send(app.clone(), case).await;
        let expected_status: u64 = case["status"].as_u64().expect("status");
        if u64::from(status.as_u16()) != expected_status {
            failures.push(format!("{name}: status {status} != {expected_status}"));
        }
        for (key, expected) in case["headers"].as_object().expect("headers") {
            let actual: Value = headers.get(key).map_or(Value::Null, |value| {
                Value::from(value.to_str().expect("ascii header"))
            });
            if &actual != expected {
                failures.push(format!("{name}: header {key} {actual} != {expected}"));
            }
        }
        let expected_body: &str = case["body"].as_str().expect("body");
        if body != expected_body {
            failures.push(format!("{name}: body {body} != {expected_body}"));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[tokio::test]
async fn several_cookie_headers_are_merged_as_starlette() {
    let fixtures: Value = fixtures();
    let app: Router = build_app(fixtures["secret"].as_str().expect("secret"));
    let access: &str = fixtures["cases"]
        .as_array()
        .expect("cases")
        .iter()
        .find(|case| case["name"] == "access")
        .and_then(|case| case["authorization"].as_str())
        .and_then(|header| header.strip_prefix("Bearer "))
        .expect("access token");
    let request: Request = Request::builder()
        .uri("/cookie")
        .header("cookie", format!("access_token={access}"))
        .header("cookie", "theme=dark")
        .body(Body::empty())
        .expect("request");
    let response: Response = app.oneshot(request).await.expect("infallible");
    assert_eq!(response.status(), StatusCode::OK);
}

#[tokio::test]
async fn without_the_extension_the_extractor_answers_500() {
    let app: Router = register_exception_handlers(
        Router::new()
            .route("/me", get(claims))
            .route("/mfa", get(mfa_claims)),
        ExceptionHandlerOptions::default(),
    );
    for path in ["/me", "/mfa"] {
        let request: Request = Request::builder()
            .uri(path)
            .body(Body::empty())
            .expect("request");
        let response: Response = app.clone().oneshot(request).await.expect("infallible");
        assert_eq!(
            response.status(),
            StatusCode::INTERNAL_SERVER_ERROR,
            "{path}"
        );
    }
}

#[test]
fn verify_is_usable_outside_an_extractor() {
    let tokens: Arc<JwtUtils> = Arc::new(JwtUtils::new(
        "s3cret-key-with-at-least-32-bytes!!",
        JwtOptions::default(),
    ));
    let mut payload: Map<String, Value> = Map::new();
    payload.insert("typ".to_owned(), Value::from(ACCESS_TOKEN_TYPE));
    let token: String = tokens.encode(&payload, None);
    let auth: BearerTokenAuth = BearerTokenAuth::new(tokens, BearerTokenOptions::default());
    let (parts, ()) = Request::builder()
        .header("authorization", format!("Bearer {token}"))
        .body(())
        .expect("request")
        .into_parts();
    assert_eq!(
        auth.verify(&parts).expect("valid")["typ"],
        ACCESS_TOKEN_TYPE
    );
    let error: AppError = auth
        .verify(&Request::new(()).into_parts().0)
        .expect_err("no token");
    assert_eq!(error.code, "UNAUTHORIZED");
    assert_eq!(auth.options().accepted_typ, vec![ACCESS_TOKEN_TYPE]);
}
