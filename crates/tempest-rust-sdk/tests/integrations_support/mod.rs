//! A local server that answers scripted replies in order, for the contracts
//! whose Python side ran on `httpx.MockTransport`.
#![allow(dead_code)]

use std::sync::{Arc, Mutex, PoisonError};

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::extract::Request;
use axum::http::Response;
use serde_json::{Value, json};
use tempest_rust_sdk::AppError;

/// The string in `value`.
pub fn text(value: &Value) -> &str {
    value.as_str().expect("string")
}

/// The list in `value`, empty when it is absent.
pub fn list(value: &Value) -> &[Value] {
    value.as_array().map_or(&[], Vec::as_slice)
}

/// An exception as the recorders write it.
pub fn envelope(error: &AppError) -> Value {
    json!({
        "status": error.status_code,
        "code": error.code,
        "detail": error.message,
        "details": error.details,
    })
}

/// The running server and what it received.
pub struct ScriptedServer {
    /// `http://127.0.0.1:<port>`.
    pub url: String,
    sent: Arc<Mutex<Vec<Value>>>,
}

impl ScriptedServer {
    /// Answer `replies` in order, keeping of each request the method, the
    /// target, the headers named in `headers` and the body.
    pub async fn start(replies: &[Value], headers: &'static [&'static str]) -> Self {
        let sent: Arc<Mutex<Vec<Value>>> = Arc::default();
        let kept: Arc<Mutex<Vec<Value>>> = Arc::clone(&sent);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let url: String = format!("http://{}", listener.local_addr().expect("address"));
        let base: String = url.clone();
        let replies: Arc<Vec<Value>> = Arc::new(replies.to_vec());
        let app: Router = Router::new().fallback(move |request: Request| {
            let (kept, replies, base) = (Arc::clone(&kept), Arc::clone(&replies), base.clone());
            async move {
                let (parts, body) = request.into_parts();
                let body = to_bytes(body, usize::MAX).await.expect("body");
                let values: Vec<Option<&str>> = headers
                    .iter()
                    .map(|name| parts.headers.get(*name)?.to_str().ok())
                    .collect();
                let mut kept = kept.lock().unwrap_or_else(PoisonError::into_inner);
                let reply: Value = replies.get(kept.len()).cloned().unwrap_or_default();
                kept.push(json!([
                    parts.method.as_str(),
                    parts.uri.to_string(),
                    values,
                    String::from_utf8_lossy(&body),
                ]));
                let status: u64 = reply["status"].as_u64().unwrap_or(599);
                let mut response =
                    Response::builder().status(u16::try_from(status).expect("status"));
                for pair in list(&reply["headers"]) {
                    response = response.header(text(&pair[0]), text(&pair[1]));
                }
                let body: String = reply["body"]
                    .as_str()
                    .unwrap_or_default()
                    .replace("{server}", &base);
                response.body(Body::from(body)).expect("response")
            }
        });
        tokio::spawn(async move { axum::serve(listener, app).await });
        Self { url, sent }
    }

    /// The requests received so far.
    pub fn sent(&self) -> Value {
        Value::Array(
            self.sent
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone(),
        )
    }
}
