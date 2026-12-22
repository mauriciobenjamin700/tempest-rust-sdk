//! A scripted Ollama daemon and the warnings the backend logs.

#![allow(dead_code)]

use std::convert::Infallible;
use std::fmt;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use axum::Router;
use axum::body::{Body, Bytes, to_bytes};
use axum::extract::Request;
use axum::http::Response;
use serde_json::{Map, Value, json};
use tempest_rust_sdk::http_client::{HttpClient, HttpClientOptions};
use tempest_rust_sdk::retry::RetryPolicy;
use tracing::field::{Field, Visit};
use tracing::subscriber::DefaultGuard;
use tracing_subscriber::layer::{Context, Layer, SubscriberExt};

/// The generator's retries, without the waits.
pub fn policy() -> RetryPolicy {
    RetryPolicy {
        backoff_initial_seconds: 0.0,
        retry_on_read_timeout: false,
        ..RetryPolicy::default()
    }
}

/// What the server answers, and what it was asked.
#[derive(Default)]
struct Script {
    replies: Option<Vec<Value>>,
    chunk: usize,
    sent: Vec<Value>,
}

/// A local server that answers its replies in order and keeps what it got.
///
/// One server serves many scripts ([`Daemon::expect`]) and one
/// [`client`](Daemon::client) keeps its connections, so a long test does
/// not use up the ports of the machine.
pub struct Daemon {
    pub url: String,
    pub client: HttpClient,
    script: Arc<Mutex<Script>>,
}

/// `body` in pieces of `chunk` bytes.
fn pieces(body: &str, chunk: usize) -> Body {
    let pieces: Vec<Result<Bytes, Infallible>> = body
        .as_bytes()
        .chunks(chunk)
        .map(|piece| Ok(Bytes::copy_from_slice(piece)))
        .collect();
    Body::from_stream(futures_util::stream::iter(pieces))
}

impl Daemon {
    async fn serve(script: Script) -> Self {
        let script: Arc<Mutex<Script>> = Arc::new(Mutex::new(script));
        let shared: Arc<Mutex<Script>> = Arc::clone(&script);
        let app: Router = Router::new().fallback(move |request: Request| {
            let shared: Arc<Mutex<Script>> = Arc::clone(&shared);
            async move {
                let (parts, body) = request.into_parts();
                let body: Bytes = to_bytes(body, usize::MAX).await.expect("body");
                let (reply, chunk): (Option<Value>, usize) = {
                    let mut script = shared.lock().unwrap_or_else(PoisonError::into_inner);
                    script.sent.push(json!([
                        parts.method.as_str(),
                        parts.uri.path(),
                        parts
                            .headers
                            .get("content-type")
                            .map(|kind| kind.to_str().expect("ASCII")),
                        String::from_utf8_lossy(&body),
                    ]));
                    let index: usize = script.sent.len() - 1;
                    let replies: Option<&Vec<Value>> = script.replies.as_ref();
                    (replies.map(|replies| replies[index].clone()), script.chunk)
                };
                let Some(reply) = reply else {
                    return std::future::pending().await;
                };
                let status: u64 = reply["status"].as_u64().expect("status");
                Response::builder()
                    .status(u16::try_from(status).expect("status"))
                    .body(pieces(reply["body"].as_str().unwrap_or_default(), chunk))
                    .expect("response")
            }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let address = listener.local_addr().expect("address");
        tokio::spawn(async move { axum::serve(listener, app).await });
        let client: HttpClient = HttpClient::new(HttpClientOptions {
            retry_policy: policy(),
            failure_threshold: 0,
            ..HttpClientOptions::default()
        })
        .expect("client");
        Self {
            url: format!("http://{address}"),
            client,
            script,
        }
    }

    fn script(&self) -> MutexGuard<'_, Script> {
        self.script.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Forget the requests and answer the `{status, body}` of `replies`,
    /// `chunk` bytes at a time.
    pub fn expect(&self, replies: &Value, chunk: usize) {
        *self.script() = Script {
            replies: Some(replies.as_array().cloned().unwrap_or_default()),
            chunk,
            sent: Vec::new(),
        };
    }

    /// Answer `replies`, each in one piece.
    pub async fn start(replies: &Value) -> Self {
        let daemon: Self = Self::serve(Script::default()).await;
        daemon.expect(replies, usize::MAX);
        daemon
    }

    /// Answer one JSON document.
    pub async fn answering(reply: &Value) -> Self {
        Self::start(&json!([{"status": 200, "body": reply.to_string()}])).await
    }

    /// Read the requests and never answer.
    pub async fn silent() -> Self {
        Self::serve(Script::default()).await
    }

    /// `[method, path, content type, body]` of every request.
    pub fn sent(&self) -> Vec<Value> {
        self.script().sent.clone()
    }
}

/// The events of one level this thread logged, with their fields.
#[derive(Clone, Default)]
pub struct Warnings(Arc<Mutex<Vec<Map<String, Value>>>>);

struct Fields<'a>(&'a mut Map<String, Value>);

impl Visit for Fields<'_> {
    fn record_u64(&mut self, field: &Field, value: u64) {
        self.0.insert(field.name().to_owned(), Value::from(value));
    }

    fn record_str(&mut self, field: &Field, value: &str) {
        self.0.insert(field.name().to_owned(), Value::from(value));
    }

    fn record_debug(&mut self, field: &Field, value: &dyn fmt::Debug) {
        self.0
            .insert(field.name().to_owned(), Value::from(format!("{value:?}")));
    }
}

impl<S: tracing::Subscriber> Layer<S> for Warnings {
    fn on_event(&self, event: &tracing::Event<'_>, _context: Context<'_, S>) {
        if *event.metadata().level() > tracing::Level::WARN
            || !event.metadata().target().starts_with("tempest_rust_sdk")
        {
            return;
        }
        let mut fields: Map<String, Value> = Map::new();
        event.record(&mut Fields(&mut fields));
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(fields);
    }
}

impl Warnings {
    /// Keep what this thread logs until the guard is dropped.
    pub fn capture(&self) -> DefaultGuard {
        tracing::subscriber::set_default(tracing_subscriber::registry().with(self.clone()))
    }

    /// The events so far.
    pub fn kept(&self) -> Vec<Value> {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .cloned()
            .map(Value::Object)
            .collect()
    }
}
