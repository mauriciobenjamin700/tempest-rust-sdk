//! Runs the `client` scenarios of `fixtures/http.json`: the same calls, the
//! same fake server, the outcomes reduced as `_call` reduces them.
#![allow(dead_code)]

use std::collections::BTreeMap;
use std::num::NonZeroU32;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use serde_json::{Map, Value, json};
use tempest_rust_sdk::core::{Clock, with_request_id};
use tempest_rust_sdk::http_client::reqwest::{Body, Method};
use tempest_rust_sdk::http_client::{
    FilePart, HttpClient, HttpClientError, HttpClientOptions, RequestBody, RequestContent,
    RequestOptions,
};
use tempest_rust_sdk::retry::{RetryPolicy, Sleep};

use crate::fake_http::FakeHttp;
use crate::ports::closed_port;

/// A clock that only moves when a recorded sleep says so: Python's
/// `FakeTime`, starting at 1000 s.
#[derive(Clone)]
pub struct FakeTime {
    state: Arc<Mutex<(f64, Vec<f64>)>>,
}

impl Default for FakeTime {
    fn default() -> Self {
        Self {
            state: Arc::new(Mutex::new((1000.0, Vec::new()))),
        }
    }
}

impl FakeTime {
    /// The clock to inject.
    pub fn clock(&self) -> Clock {
        let state: Arc<Mutex<(f64, Vec<f64>)>> = Arc::clone(&self.state);
        Arc::new(move || state.lock().unwrap_or_else(PoisonError::into_inner).0)
    }

    /// The sleep to inject: records the delay, advances the clock, yields.
    pub fn sleep(&self) -> Sleep {
        let state: Arc<Mutex<(f64, Vec<f64>)>> = Arc::clone(&self.state);
        Arc::new(move |delay: Duration| {
            let mut guard = state.lock().unwrap_or_else(PoisonError::into_inner);
            guard.0 += delay.as_secs_f64();
            guard.1.push(delay.as_secs_f64());
            Box::pin(tokio::task::yield_now())
        })
    }

    /// Move the clock forward.
    pub fn advance(&self, seconds: f64) {
        self.state.lock().unwrap_or_else(PoisonError::into_inner).0 += seconds;
    }

    /// The sleeps recorded since the last call, cleared.
    pub fn take_sleeps(&self) -> Vec<f64> {
        std::mem::take(&mut self.state.lock().unwrap_or_else(PoisonError::into_inner).1)
    }
}

/// A `RetryPolicy` from its fixture spec.
pub fn policy(spec: &Value) -> RetryPolicy {
    let mut policy: RetryPolicy = RetryPolicy::default();
    if let Some(attempts) = spec["max_attempts"].as_u64() {
        policy.max_attempts =
            NonZeroU32::new(u32::try_from(attempts).expect("u32")).expect("non zero");
    }
    if let Some(initial) = spec["backoff_initial_seconds"].as_f64() {
        policy.backoff_initial_seconds = initial;
    }
    if let Some(cap) = spec["backoff_max_seconds"].as_f64() {
        policy.backoff_max_seconds = cap;
    }
    if let Some(statuses) = spec["retry_statuses"].as_array() {
        policy.retry_statuses = statuses
            .iter()
            .map(|status| u16::try_from(status.as_u64().expect("status")).expect("u16"))
            .collect();
    }
    if let Some(retry) = spec["retry_on_read_timeout"].as_bool() {
        policy.retry_on_read_timeout = retry;
    }
    policy
}

fn pairs(value: &Value) -> Vec<(String, String)> {
    value
        .as_array()
        .into_iter()
        .flatten()
        .map(|pair| {
            (
                pair[0].as_str().expect("name").to_owned(),
                pair[1].as_str().expect("value").to_owned(),
            )
        })
        .collect()
}

/// Python's `data=` is a dict of lists: a repeated name goes next to its
/// first occurrence.
fn grouped(value: &Value) -> Vec<(String, String)> {
    let mut groups: Vec<(String, Vec<String>)> = Vec::new();
    for (name, value) in pairs(value) {
        match groups.iter_mut().find(|(group, _)| *group == name) {
            Some((_, values)) => values.push(value),
            None => groups.push((name, vec![value])),
        }
    }
    groups
        .into_iter()
        .flat_map(|(name, values)| values.into_iter().map(move |value| (name.clone(), value)))
        .collect()
}

/// A body that can be read once: a file, which `reqwest` streams chunked.
fn one_shot(pieces: &Value) -> Body {
    let text: String = pieces
        .as_array()
        .expect("pieces")
        .iter()
        .map(|piece| piece.as_str().expect("piece"))
        .collect();
    let path: std::path::PathBuf = std::env::temp_dir().join(format!(
        "tempest-http-contract-{}-{}",
        std::process::id(),
        uuid_like()
    ));
    std::fs::write(&path, text).expect("writes");
    let file: std::fs::File = std::fs::File::open(&path).expect("opens");
    std::fs::remove_file(&path).expect("removes");
    Body::from(tokio::fs::File::from_std(file))
}

fn uuid_like() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("after the epoch")
        .as_nanos()
}

fn body(spec: &Value) -> Option<RequestBody> {
    if spec.is_null() {
        return None;
    }
    if let Some(json) = spec.get("json") {
        return Some(RequestBody::Json(json.clone()));
    }
    if let Some(form) = spec.get("form") {
        return Some(RequestBody::Form(grouped(form)));
    }
    if let Some(content) = spec["content"].as_str() {
        return Some(RequestBody::Content(RequestContent::Bytes(
            content.as_bytes().to_vec().into(),
        )));
    }
    if let Some(pieces) = spec.get("stream") {
        return Some(RequestBody::Content(RequestContent::Stream(one_shot(
            pieces,
        ))));
    }
    let multipart: &Value = &spec["multipart"];
    let files: Vec<(String, FilePart)> = multipart["files"]
        .as_array()
        .expect("files")
        .iter()
        .map(|file| {
            let mut part: FilePart = FilePart::new(
                file[1].as_str().expect("filename"),
                file[2].as_str().expect("text").as_bytes().to_vec(),
            );
            part.content_type = file[3].as_str().map(str::to_owned);
            (file[0].as_str().expect("name").to_owned(), part)
        })
        .collect();
    Some(RequestBody::Multipart {
        data: grouped(&multipart["data"]),
        files,
    })
}

/// Fill `{base}`, `{localhost}` and `{closed}`.
pub fn fill(text: &str, urls: &BTreeMap<&str, String>) -> String {
    let mut filled: String = text.to_owned();
    for (name, url) in urls {
        filled = filled.replace(&format!("{{{name}}}"), url);
    }
    filled
}

/// `_error`: the Python class name, plus the message of a circuit error
/// and the status and body of a status error.
pub fn error(error: &HttpClientError) -> Map<String, Value> {
    let mut outcome: Map<String, Value> = Map::new();
    let class: &str = match error {
        HttpClientError::CircuitOpen(open) => {
            outcome.insert("message".to_owned(), json!(open.to_string()));
            "CircuitOpenError"
        }
        HttpClientError::Connect(_) => "ConnectError",
        HttpClientError::ReadTimeout => "ReadTimeout",
        HttpClientError::Transport(_) => "RemoteProtocolError",
        HttpClientError::Status(response) => {
            outcome.insert("status".to_owned(), json!(response.status));
            outcome.insert("body".to_owned(), json!(response.text()));
            "HTTPStatusError"
        }
        HttpClientError::InvalidUrl(_) => "InvalidURL",
        other => panic!("unexpected error {other:?}"),
    };
    outcome.insert("error".to_owned(), json!(class));
    outcome
}

fn request_options(call: &Value) -> RequestOptions {
    RequestOptions {
        params: call
            .get("params")
            .filter(|params| !params.is_null())
            .map(pairs),
        body: body(&call["body"]),
        headers: pairs(&call["headers"]),
        timeout: call["timeout"].as_f64(),
    }
}

async fn call(client: &HttpClient, call: &Value, urls: &BTreeMap<&str, String>) -> Value {
    let url: String = fill(call["url"].as_str().expect("url"), urls);
    let method: Method =
        Method::from_bytes(call["method"].as_str().expect("method").as_bytes()).expect("method");
    let options: RequestOptions = request_options(call);
    let op: &str = call["op"].as_str().expect("op");
    if op == "request" {
        return match client.request(method, &url, options).await {
            Ok(response) => json!({"status": response.status, "body": response.text()}),
            Err(failure) => Value::Object(error(&failure)),
        };
    }
    let mut pieces: Vec<String> = Vec::new();
    let failure: Option<HttpClientError> = if op == "stream" {
        match client.stream(method, &url, options).await {
            Err(failure) => Some(failure),
            Ok(mut lines) => loop {
                match lines.next_line().await {
                    None => break None,
                    Some(Ok(line)) => pieces.push(line),
                    Some(Err(failure)) => break Some(failure),
                }
            },
        }
    } else {
        match client.stream_bytes(method, &url, options).await {
            Err(failure) => Some(failure),
            Ok(mut chunks) => loop {
                match chunks.next_chunk().await {
                    None => break None,
                    Some(Ok(chunk)) => {
                        pieces.push(String::from_utf8(chunk.to_vec()).expect("utf-8"));
                    }
                    Some(Err(failure)) => break Some(failure),
                }
            },
        }
    };
    if let Some(failure) = failure {
        let mut outcome: Map<String, Value> = error(&failure);
        outcome.insert("read".to_owned(), json!(pieces));
        return Value::Object(outcome);
    }
    if op == "stream" {
        json!({"lines": pieces})
    } else {
        json!({"bytes": pieces.concat()})
    }
}

fn client_options(
    spec: &Value,
    urls: &BTreeMap<&str, String>,
    time: &FakeTime,
) -> HttpClientOptions {
    let mut options: HttpClientOptions = HttpClientOptions {
        clock: time.clock(),
        sleep: time.sleep(),
        ..HttpClientOptions::default()
    };
    if let Some(base_url) = spec["base_url"].as_str() {
        options.base_url = fill(base_url, urls);
    }
    if let Some(timeout) = spec["timeout"].as_f64() {
        options.timeout = timeout;
    }
    if spec.get("retry_policy").is_some() {
        options.retry_policy = policy(&spec["retry_policy"]);
    }
    if let Some(threshold) = spec["failure_threshold"].as_u64() {
        options.failure_threshold = u32::try_from(threshold).expect("u32");
    }
    if let Some(recovery) = spec["recovery_seconds"].as_f64() {
        options.recovery_seconds = recovery;
    }
    if spec.get("default_headers").is_some() {
        options.default_headers = pairs(&spec["default_headers"]);
    }
    if let Some(propagate) = spec["propagate_request_id"].as_bool() {
        options.propagate_request_id = propagate;
    }
    if let Some(header) = spec["request_id_header"].as_str() {
        header.clone_into(&mut options.request_id_header);
    }
    options
}

/// Run one scenario: each call's `{outcome, sleeps}` and the requests the
/// server received.
pub async fn run(scenario: &Value) -> (Vec<Value>, Value) {
    let server: FakeHttp = FakeHttp::start(&scenario["script"]).await;
    for path in scenario["requests"].as_object().expect("requests").keys() {
        server.push(path, &[]);
    }
    let urls: BTreeMap<&str, String> = BTreeMap::from([
        ("base", format!("http://127.0.0.1:{}", server.port)),
        ("localhost", format!("http://localhost:{}", server.port)),
        ("closed", format!("http://127.0.0.1:{}", closed_port())),
    ]);
    let time: FakeTime = FakeTime::default();
    let client: HttpClient =
        HttpClient::new(client_options(&scenario["client"], &urls, &time)).expect("client");
    let mut results: Vec<Value> = Vec::new();
    for spec in scenario["calls"].as_array().expect("calls") {
        time.advance(spec["advance"].as_f64().unwrap_or(0.0));
        time.take_sleeps();
        let outcome: Value = match spec["request_id"].as_str() {
            Some(request_id) => {
                with_request_id(request_id.to_owned(), call(&client, spec, &urls)).await
            }
            None => call(&client, spec, &urls).await,
        };
        results.push(json!({"outcome": outcome, "sleeps": time.take_sleeps()}));
    }
    (results, server.requests())
}
