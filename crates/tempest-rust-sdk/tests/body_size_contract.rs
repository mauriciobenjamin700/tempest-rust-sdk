//! Contract tests: `BodySizeLimitMiddleware` answers as the Python one.
//!
//! `tests/fixtures/body_size.json` is recorded by
//! `scripts/python_body_size_fixtures.py`: declared and streamed bodies
//! against routes that read, and that ignore, the body.

#![cfg(feature = "api")]

use std::pin::Pin;
use std::task::{Context, Poll};

use axum::Router;
use axum::body::{Body, Bytes, to_bytes};
use axum::http::Request;
use axum::response::Response;
use axum::routing::post;
use http_body::Frame;
use serde_json::Value;
use tempest_rust_sdk::api::BodySizeLimitMiddleware;
use tower::ServiceExt;

const FIXTURES: &str = include_str!("fixtures/body_size.json");

struct Chunked {
    remaining: usize,
}

impl http_body::Body for Chunked {
    type Data = Bytes;
    type Error = std::convert::Infallible;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        _context: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, Self::Error>>> {
        if self.remaining == 0 {
            return Poll::Ready(None);
        }
        let size: usize = self.remaining.min(5);
        self.remaining -= size;
        Poll::Ready(Some(Ok(Frame::data(Bytes::from(vec![b'x'; size])))))
    }
}

fn app(max_bytes: u64) -> Router {
    let echo = post(|body: Bytes| async move { body.len().to_string() });
    Router::new()
        .route("/echo", echo.clone())
        .route("/uploads/big", echo.clone())
        .route("/uploads-legacy", echo)
        .route("/ignore", post(|| async { "ignored" }))
        .layer(BodySizeLimitMiddleware::new(max_bytes).exclude_prefixes(["/uploads"]))
}

#[tokio::test]
async fn every_case_matches_python() {
    let fixtures: Value = serde_json::from_str(FIXTURES).expect("valid JSON");
    let mut failures: Vec<String> = Vec::new();
    for case in fixtures["cases"].as_array().expect("cases") {
        let size: usize = usize::try_from(case["size"].as_u64().expect("size")).expect("fits");
        let mut builder = Request::builder()
            .method("POST")
            .uri(case["path"].as_str().expect("path"));
        let body: Body = if case["chunked"].as_bool().expect("chunked") {
            Body::new(Chunked { remaining: size })
        } else {
            builder = builder.header("content-length", size);
            Body::from(vec![b'x'; size])
        };
        let response: Response = app(case["max_bytes"].as_u64().expect("max"))
            .oneshot(builder.body(body).expect("request"))
            .await
            .expect("infallible");
        let status: u16 = response.status().as_u16();
        let content_type: Option<String> = response
            .headers()
            .get("content-type")
            .map(|value| value.to_str().expect("ascii").to_owned());
        let text: String = String::from_utf8(
            to_bytes(response.into_body(), usize::MAX)
                .await
                .expect("body")
                .to_vec(),
        )
        .expect("utf-8");
        let actual: Value =
            serde_json::json!({"status": status, "content_type": content_type, "body": text});
        let expected: Value = serde_json::json!({
            "status": case["status"],
            "content_type": case["content_type"],
            "body": case["body"],
        });
        if actual != expected {
            failures.push(format!(
                "{}\n  rust:   {actual}\n  python: {expected}",
                case["name"]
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
async fn an_unreadable_content_length_falls_back_to_counting() {
    let response: Response = app(10)
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/echo")
                .header("content-length", "lots")
                .body(Body::new(Chunked { remaining: 25 }))
                .expect("request"),
        )
        .await
        .expect("infallible");
    assert_eq!(response.status().as_u16(), 413);
}
