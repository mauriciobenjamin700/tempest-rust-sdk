//! Shared helpers of the tus contract tests: the recorded fixture, the
//! scripted clock, the recorder's `on_complete` and `current_user_id`, and
//! the replay of a recorded script.
//!
//! Python numbers its upload ids (`tusupload<counter>`); the router under
//! test draws random ones. The replay maps each Rust id to the Python id
//! the same creation recorded, rewrites the request URLs with the Rust id
//! and every answer and stored state back with the Python one.

#![allow(dead_code)]

use std::collections::{BTreeMap, VecDeque};
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};

use axum::Router;
use axum::body::{Body, Bytes, to_bytes};
use axum::http::Request;
use axum::http::request::Parts;
use axum::response::Response;
use chrono::{DateTime, TimeDelta, Utc};
use http_body::Frame;
use serde_json::{Map, Value, json};
use tempest_rust_sdk::core::{BoxError, BoxFuture};
use tempest_rust_sdk::storage::{
    TusCompleteCallback, TusCurrentUserId, TusStore, TusUpload, WallClock,
};
use tempest_rust_sdk::{AppError, ConflictException, UnauthorizedException};
use tower::ServiceExt;

const FIXTURES: &str = include_str!("../fixtures/storage_tus.json");

/// The recorded fixture document.
pub fn fixtures() -> Value {
    serde_json::from_str(FIXTURES).expect("valid JSON")
}

/// The instant the script starts at: 2026-01-02T03:04:05.678901Z.
pub fn start() -> DateTime<Utc> {
    DateTime::from_timestamp(1_767_323_045, 678_901_000).expect("instant")
}

/// Latin-1 text of `data`, as the recorder writes bytes.
pub fn latin1_text(data: &[u8]) -> String {
    data.iter().map(|byte| char::from(*byte)).collect()
}

/// The scripted clock: [`start`], moved by `advance` steps.
#[derive(Clone)]
pub struct ScriptClock(Arc<Mutex<DateTime<Utc>>>);

impl ScriptClock {
    pub fn new() -> Self {
        Self(Arc::new(Mutex::new(start())))
    }

    pub fn now(&self) -> DateTime<Utc> {
        *self.0.lock().expect("clock")
    }

    pub fn advance(&self, seconds: i64) {
        let mut now = self.0.lock().expect("clock");
        *now += TimeDelta::seconds(seconds);
    }

    pub fn wall(&self) -> WallClock {
        let clock: Self = self.clone();
        Arc::new(move || clock.now())
    }
}

/// The recorder's `current_user_id`: `X-User`, or `401`.
pub fn current_user_id() -> TusCurrentUserId {
    Arc::new(|parts: &Parts| {
        let user: Option<String> = parts
            .headers
            .get("x-user")
            .map(|value| latin1_text(value.as_bytes()));
        Box::pin(async move {
            user.map(Some)
                .ok_or_else(|| UnauthorizedException::default().into())
        }) as BoxFuture<'static, Result<Option<String>, AppError>>
    })
}

/// The `on_complete` calls of the current step.
pub type Calls = Arc<Mutex<Vec<Value>>>;

/// The recorder's `on_complete`: read the file 7 bytes at a time, record
/// the call, then act on the `mode` metadata.
pub fn on_complete(calls: Calls) -> TusCompleteCallback {
    Arc::new(move |upload: TusUpload, store: Arc<dyn TusStore>| {
        let calls: Calls = Arc::clone(&calls);
        Box::pin(async move {
            let data: Vec<u8> = store.stream(&upload.id, 7).await?.read_all().await?;
            calls.lock().expect("calls").push(json!({
                "id": upload.id,
                "offset": upload.offset,
                "notified": upload.notified,
                "filename": upload.filename(),
                "data": latin1_text(&data),
            }));
            match upload.metadata.get("mode").map(String::as_str) {
                Some("fail") => Err(Box::new(std::io::Error::other("boom")) as BoxError),
                Some("refuse") => Err(Box::new(AppError::from(ConflictException {
                    message: Some("Refused by the service".to_owned()),
                    ..ConflictException::default()
                })) as BoxError),
                Some("delete") => Ok(store.delete(&upload.id).await?),
                _ => Ok(()),
            }
        }) as BoxFuture<'static, Result<(), BoxError>>
    })
}

/// A request body sent in separate frames, without a declared length.
struct Chunked {
    frames: VecDeque<Bytes>,
}

impl http_body::Body for Chunked {
    type Data = Bytes;
    type Error = std::convert::Infallible;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        _context: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Self::Data>, Self::Error>>> {
        Poll::Ready(self.frames.pop_front().map(|chunk| Ok(Frame::data(chunk))))
    }
}

/// Python id to Rust id, learned from each creation.
#[derive(Default)]
pub struct IdMap {
    python_to_rust: BTreeMap<String, String>,
}

impl IdMap {
    fn learn(&mut self, python_location: &str, rust_location: &str) {
        let python: &str = python_location.rsplit('/').next().expect("id");
        let rust: &str = rust_location.rsplit('/').next().expect("id");
        self.python_to_rust
            .entry(python.to_owned())
            .or_insert_with(|| rust.to_owned());
    }

    /// `text` with every Python id replaced by its Rust id.
    pub fn to_rust(&self, text: &str) -> String {
        self.python_to_rust
            .iter()
            .fold(text.to_owned(), |text, (python, rust)| {
                text.replace(python, rust)
            })
    }

    /// `text` with every Rust id replaced by its Python id.
    pub fn to_python(&self, text: &str) -> String {
        self.python_to_rust
            .iter()
            .fold(text.to_owned(), |text, (python, rust)| {
                text.replace(rust, python)
            })
    }

    /// `value` with every Rust id replaced, in keys and strings.
    pub fn value_to_python(&self, value: &Value) -> Value {
        match value {
            Value::String(text) => Value::String(self.to_python(text)),
            Value::Array(items) => Value::Array(
                items
                    .iter()
                    .map(|item| self.value_to_python(item))
                    .collect(),
            ),
            Value::Object(entries) => Value::Object(
                entries
                    .iter()
                    .map(|(key, item)| (self.to_python(key), self.value_to_python(item)))
                    .collect(),
            ),
            other => other.clone(),
        }
    }
}

fn request_of(step: &Value, ids: &IdMap) -> Request<Body> {
    let mut builder = Request::builder()
        .method(step["method"].as_str().expect("method"))
        .uri(ids.to_rust(step["url"].as_str().expect("url")));
    let headers: Map<String, Value> = step["headers"].as_object().cloned().unwrap_or_default();
    for (name, value) in &headers {
        builder = builder.header(name, value.as_str().expect("header"));
    }
    if let Some(chunks) = step["chunks"].as_array() {
        let frames: VecDeque<Bytes> = chunks
            .iter()
            .map(|chunk| Bytes::from(chunk.as_str().expect("chunk").as_bytes().to_vec()))
            .collect();
        return builder
            .body(Body::new(Chunked { frames }))
            .expect("request");
    }
    let Some(text) = step["body"].as_str() else {
        return builder.body(Body::empty()).expect("request");
    };
    if !headers
        .keys()
        .any(|name| name.eq_ignore_ascii_case("content-length"))
    {
        builder = builder.header("content-length", text.len());
    }
    builder
        .body(Body::from(text.as_bytes().to_vec()))
        .expect("request")
}

/// Send one recorded request and describe the answer as the recorder
/// does. An empty `204` drops the `content-length: 0` axum's router adds
/// (D11, the line of the storage `204`s).
async fn answer(app: &Router, step: &Value, ids: &mut IdMap) -> Value {
    let response: Response = app
        .clone()
        .oneshot(request_of(step, ids))
        .await
        .expect("infallible");
    let status: u16 = response.status().as_u16();
    let mut headers: Map<String, Value> = Map::new();
    for (name, value) in response.headers() {
        headers.insert(
            name.as_str().to_owned(),
            json!(value.to_str().expect("ASCII header")),
        );
    }
    if status == 204
        && headers.get("content-length") == Some(&json!("0"))
        && step["response_headers"].get("content-length").is_none()
    {
        headers.remove("content-length");
    }
    if status == 201
        && let (Some(python), Some(rust)) = (
            step["response_headers"]["location"].as_str(),
            headers.get("location").and_then(Value::as_str),
        )
    {
        ids.learn(python, rust);
    }
    let body: Bytes = to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("body");
    json!({
        "status": status,
        "response_headers": headers,
        "response_body": latin1_text(&body),
    })
}

/// What the replay needs besides the app.
pub struct Script<'a> {
    pub app: Router,
    pub clock: ScriptClock,
    pub calls: Calls,
    pub stores: BTreeMap<&'a str, Arc<dyn TusStore>>,
}

/// Play every recorded step and return the differences, one line each.
pub async fn replay<F, Fut>(script: &Script<'_>, steps: &[Value], snapshot: F) -> Vec<String>
where
    F: Fn() -> Fut,
    Fut: std::future::Future<Output = Value>,
{
    let mut ids: IdMap = IdMap::default();
    let mut failures: Vec<String> = Vec::new();
    for step in steps {
        script.calls.lock().expect("calls").clear();
        if let Some(seconds) = step["advance"].as_i64() {
            script.clock.advance(seconds);
            continue;
        }
        if let Some(name) = step["purge"].as_str() {
            let mut purged: Vec<String> = script.stores[name]
                .purge_expired(Some(script.clock.now()))
                .await
                .expect("purge")
                .iter()
                .map(|id| ids.to_python(id))
                .collect();
            purged.sort();
            let actual: Value = json!({
                "purged": purged,
                "state": ids.value_to_python(&snapshot().await),
            });
            let wanted: Value = json!({"purged": step["purged"], "state": step["state"]});
            if actual != wanted {
                failures.push(format!(
                    "purge {name}:\n  rust   {actual}\n  python {wanted}"
                ));
            }
            continue;
        }
        let response: Value = answer(&script.app, step, &mut ids).await;
        let calls: Vec<Value> = script.calls.lock().expect("calls").clone();
        let actual: Value = ids.value_to_python(&json!({
            "status": response["status"],
            "response_headers": response["response_headers"],
            "response_body": response["response_body"],
            "calls": calls,
            "state": snapshot().await,
        }));
        let wanted: Value = json!({
            "status": step["status"],
            "response_headers": step["response_headers"],
            "response_body": step["response_body"],
            "calls": step["calls"],
            "state": step["state"],
        });
        if actual != wanted {
            failures.push(format!(
                "{}:\n  rust   {actual}\n  python {wanted}",
                step["name"]
            ));
        }
    }
    failures
}
