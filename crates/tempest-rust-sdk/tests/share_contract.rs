//! Contract tests: the share page, its schemas and `make_share_router`
//! answer as the Python ones.
//!
//! `tests/fixtures/share.json` is recorded by
//! `scripts/python_share_fixtures.py`. The renderer is the same stub on
//! both sides: a fixed fingerprint and `PNG:<title>`, because the router
//! reads only those two and the Pillow drawing is not ported (D50).
#![cfg(feature = "share")]

use std::fmt::Write;
use std::sync::Arc;

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{Method, Request, StatusCode};
use axum::response::Response;
use serde::Serialize;
use serde_json::{Map, Value, json};
use tempest_rust_sdk::share::{
    RenderSharePageOptions, ShareCardRenderer, ShareCardSchema, ShareFrameSchema,
    SharePreviewSchema, ShareRouterError, ShareRouterOptions, card_etag, collapse_whitespace,
    make_share_router, render_share_page, require_absolute_http_url,
};
use tempest_rust_sdk::{AppError, Schema, ValidateError};
use tower::ServiceExt;

const FIXTURES: &str = include_str!("fixtures/share.json");

fn fixtures() -> Value {
    serde_json::from_str(FIXTURES).expect("valid JSON")
}

struct StubRenderer(String);

impl ShareCardRenderer for StubRenderer {
    fn fingerprint(&self) -> &str {
        &self.0
    }

    fn render(&self, card: &ShareCardSchema) -> Result<Vec<u8>, AppError> {
        Ok([b"PNG:".as_slice(), card.title.as_bytes()].concat())
    }
}

fn stub() -> Arc<dyn ShareCardRenderer> {
    Arc::new(StubRenderer(
        fixtures()["fingerprint"]
            .as_str()
            .expect("fingerprint")
            .to_owned(),
    ))
}

fn preview(value: &Value) -> SharePreviewSchema {
    SharePreviewSchema::model_validate(value).expect("a valid preview")
}

fn outcome<T: Schema + Serialize>(input: &Value) -> Value {
    match T::model_validate(input) {
        Ok(value) => json!({"ok": serde_json::to_value(&value).expect("serializes")}),
        Err(ValidateError::Fields(items)) => json!({"errors": items}),
        Err(ValidateError::App(error)) => panic!("unexpected app error {error:?}"),
    }
}

#[test]
fn urls_are_checked_as_python_urlsplit_reads_them() {
    for case in fixtures()["urls"].as_array().expect("urls") {
        let input: &str = case["input"].as_str().expect("input");
        let actual: Value = match require_absolute_http_url(input) {
            Ok(value) => json!({"input": input, "ok": value}),
            Err(message) => json!({"input": input, "error": message}),
        };
        assert_eq!(&actual, case, "{input:?}");
    }
}

#[test]
fn whitespace_collapses_as_python_split_and_join() {
    for case in fixtures()["collapse"].as_array().expect("collapse") {
        let input: &str = case["input"].as_str().expect("input");
        assert_eq!(collapse_whitespace(input), case["output"], "{input:?}");
    }
}

#[test]
fn schemas_validate_as_pydantic() {
    for case in fixtures()["validate"].as_array().expect("validate") {
        let input: &Value = &case["input"];
        let actual: Value = match case["schema"].as_str().expect("schema") {
            "preview" => outcome::<SharePreviewSchema>(input),
            "card" => outcome::<ShareCardSchema>(input),
            "frame" => outcome::<ShareFrameSchema>(input),
            other => panic!("no schema {other}"),
        };
        assert_eq!(actual, case["result"], "{input}");
    }
}

#[test]
fn pages_are_written_byte_for_byte() {
    for case in fixtures()["pages"].as_array().expect("pages") {
        let options: RenderSharePageOptions = RenderSharePageOptions {
            image_width: case["image_width"]
                .as_u64()
                .map(|width| u32::try_from(width).expect("u32")),
            image_height: case["image_height"]
                .as_u64()
                .map(|height| u32::try_from(height).expect("u32")),
            site_name: case["site_name"].as_str().map(str::to_owned),
            locale: case["locale"].as_str().map(str::to_owned),
            link_text: case["link_text"].as_str().unwrap_or("Open").to_owned(),
        };
        let html: String = render_share_page(
            &preview(&case["preview"]),
            case["url"].as_str().expect("url"),
            case["image_url"].as_str(),
            &options,
        );
        assert_eq!(
            html,
            case["html"].as_str().expect("html"),
            "{}",
            case["url"]
        );
    }
}

#[test]
fn card_etags_match_python() {
    let renderer: Arc<dyn ShareCardRenderer> = stub();
    for case in fixtures()["etags"].as_array().expect("etags") {
        let etag: String = card_etag(
            renderer.as_ref(),
            case["version"].as_str().expect("version"),
            case["item_id"].as_str().expect("item_id"),
        );
        assert_eq!(etag, case["etag"].as_str().expect("etag"));
    }
}

#[test]
fn bad_router_arguments_are_refused_with_python_messages() {
    let fallback: SharePreviewSchema = preview(&fixtures()["fallback_no_image"]);
    for case in fixtures()["router_errors"]
        .as_array()
        .expect("router_errors")
    {
        let result: Result<Router, ShareRouterError> = make_share_router(
            |_item_id: String| async move { Ok(None) },
            case["public_url"].as_str().expect("public_url"),
            fallback.clone(),
            ShareRouterOptions {
                prefix: case["prefix"].as_str().expect("prefix").to_owned(),
                ..ShareRouterOptions::default()
            },
        );
        let error: Option<String> = result.err().map(|error| error.to_string());
        assert_eq!(error.as_deref(), case["error"].as_str(), "{case}");
    }
}

#[test]
fn a_fallback_built_as_a_literal_with_a_bad_url_is_refused() {
    let mut fallback: SharePreviewSchema =
        SharePreviewSchema::new("T", "D", "https://app.example.com");
    fallback.image_url = Some("javascript:alert(1)".to_owned());
    let error: ShareRouterError = match make_share_router(
        |_item_id: String| async move { Ok(None) },
        "https://api.example.com",
        fallback,
        ShareRouterOptions::default(),
    ) {
        Ok(_) => panic!("refused"),
        Err(error) => error,
    };
    assert_eq!(
        error,
        ShareRouterError::Fallback(
            "must be an absolute http(s) URL with a host, got 'javascript:alert(1)'".to_owned()
        )
    );
}

fn router(spec: &Value) -> Router {
    let previews: Map<String, Value> = fixtures()["previews"]
        .as_object()
        .expect("previews")
        .clone();
    let options: &Value = &spec["options"];
    let fallback: SharePreviewSchema = if options["fallback"] == "FALLBACK" {
        preview(&fixtures()["fallback"])
    } else {
        preview(&fixtures()["fallback_no_image"])
    };
    let defaults: ShareRouterOptions = ShareRouterOptions::default();
    make_share_router(
        move |item_id: String| {
            let found: Option<SharePreviewSchema> = previews.get(&item_id).map(preview);
            async move { Ok(found) }
        },
        options["public_url"].as_str().expect("public_url"),
        fallback,
        ShareRouterOptions {
            prefix: options["prefix"]
                .as_str()
                .map_or(defaults.prefix, str::to_owned),
            renderer: options["renderer"].as_bool().unwrap_or(false).then(stub),
            site_name: options["site_name"].as_str().map(str::to_owned),
            locale: options["locale"].as_str().map(str::to_owned),
            link_text: options["link_text"]
                .as_str()
                .map_or(defaults.link_text, str::to_owned),
            cache_control: options["cache_control"]
                .as_str()
                .map_or(defaults.cache_control, str::to_owned),
        },
    )
    .expect("router builds")
}

async fn send(app: &Router, request: &Value, etag_one: &str) -> Response {
    let mut builder = Request::builder()
        .method(
            Method::from_bytes(request["method"].as_str().expect("method").as_bytes())
                .expect("method"),
        )
        .uri(request["url"].as_str().expect("url"));
    if let Some(headers) = request["headers"].as_object() {
        for (name, value) in headers {
            builder = builder.header(
                name,
                value.as_str().expect("header").replace("ETAG:1", etag_one),
            );
        }
    }
    app.clone()
        .oneshot(builder.body(Body::empty()).expect("request"))
        .await
        .expect("infallible")
}

#[tokio::test]
async fn routers_answer_as_python() {
    let fixtures: Value = fixtures();
    let etag_one: String = fixtures["routers"][0]["requests"]
        .as_array()
        .expect("requests")
        .iter()
        .find(|request| request["url"] == "/s/1/og.png" && request["status"] == 200)
        .and_then(|request| request["response_headers"]["etag"].as_str())
        .expect("the etag of item 1")
        .to_owned();
    for spec in fixtures["routers"].as_array().expect("routers") {
        let app: Router = router(spec);
        for request in spec["requests"].as_array().expect("requests") {
            let label: String =
                format!("{} {} {}", spec["name"], request["method"], request["url"]);
            let response: Response = send(&app, request, &etag_one).await;
            let status: StatusCode = response.status();
            assert_eq!(u64::from(status.as_u16()), request["status"], "{label}");
            let expected: &Map<String, Value> = request["response_headers"]
                .as_object()
                .expect("response_headers");
            if expected.get("content-type").and_then(Value::as_str) == Some("application/json") {
                continue;
            }
            let headers = response.headers().clone();
            for name in ["content-type", "cache-control", "etag"] {
                assert_eq!(
                    headers
                        .get(name)
                        .map(|value| value.to_str().expect("ascii")),
                    expected.get(name).and_then(Value::as_str),
                    "{label}: {name}"
                );
            }
            let body: Vec<u8> = to_bytes(response.into_body(), usize::MAX)
                .await
                .expect("body")
                .to_vec();
            if let Some(text) = request["body"].as_str() {
                assert_eq!(
                    String::from_utf8(body.clone()).expect("utf-8"),
                    text,
                    "{label}"
                );
            } else {
                let hex: String = body.iter().fold(String::new(), |mut hex, byte| {
                    write!(hex, "{byte:02x}").expect("writes to a String");
                    hex
                });
                assert_eq!(
                    hex,
                    request["body_hex"].as_str().expect("body_hex"),
                    "{label}"
                );
            }
            if request["method"] == "GET" {
                let length: Option<usize> = expected
                    .get("content-length")
                    .and_then(Value::as_str)
                    .map(|length| length.parse().expect("number"));
                assert_eq!(length.unwrap_or(0), body.len(), "{label}: content-length");
            }
        }
    }
}

#[tokio::test]
async fn a_resolver_preview_with_a_bad_url_is_a_server_error() {
    let app: Router = make_share_router(
        |_item_id: String| async move {
            let mut preview: SharePreviewSchema =
                SharePreviewSchema::new("T", "D", "https://app.example.com");
            preview.redirect_url = "javascript:alert(1)".to_owned();
            Ok(Some(preview))
        },
        "https://api.example.com",
        SharePreviewSchema::new("T", "D", "https://app.example.com"),
        ShareRouterOptions::default(),
    )
    .expect("router builds");
    let response: Response = send(&app, &json!({"method": "GET", "url": "/s/1"}), "").await;
    assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
}

#[tokio::test]
async fn an_id_with_an_encoded_slash_is_served_where_python_answers_404() {
    let app: Router = make_share_router(
        |item_id: String| async move {
            Ok(Some(SharePreviewSchema::new(
                item_id,
                "D",
                "https://app.example.com",
            )))
        },
        "https://api.example.com",
        SharePreviewSchema::new("T", "D", "https://app.example.com"),
        ShareRouterOptions::default(),
    )
    .expect("router builds");
    let response: Response = send(&app, &json!({"method": "GET", "url": "/s/a%2Fb"}), "").await;
    assert_eq!(response.status(), StatusCode::OK);
    let body: String = String::from_utf8(
        to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("body")
            .to_vec(),
    )
    .expect("utf-8");
    assert!(body.contains("<title>a/b</title>"));
    assert!(body.contains(r#"<link rel="canonical" href="https://api.example.com/s/a%2Fb">"#));
    let invalid: Response = send(&app, &json!({"method": "GET", "url": "/s/%FF"}), "").await;
    assert_eq!(invalid.status(), StatusCode::BAD_REQUEST);
}
