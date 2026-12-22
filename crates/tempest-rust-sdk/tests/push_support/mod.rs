//! The push service of `scripts/python_push_support.py`
//! (`FakePushServer`), reply for reply, and the session that sends every
//! Web Push request to it instead of to the address the egress check
//! accepted (Python's `fake_session`).
#![allow(dead_code)]

use std::collections::BTreeMap;
use std::net::IpAddr;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use serde_json::{Value, json};
use tempest_rust_sdk::core::BoxFuture;
use tempest_rust_sdk::http_client::Resolver;
use tempest_rust_sdk::webpush::{
    ReqwestWebPushSession, WebPushRequest, WebPushSession, WebPushSessionError,
};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};

/// Request headers the HTTP stack sets on its own; the rest is the SDK's.
const IGNORED_HEADERS: [&str; 5] = [
    "host",
    "user-agent",
    "accept",
    "accept-encoding",
    "connection",
];

const STANDARD: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// Base64 with the standard alphabet and padding.
pub fn b64(bytes: &[u8]) -> String {
    let mut out: String = String::new();
    for chunk in bytes.chunks(3) {
        let mut group: [u8; 3] = [0; 3];
        group[..chunk.len()].copy_from_slice(chunk);
        let bits: u32 = u32::from_be_bytes([0, group[0], group[1], group[2]]);
        for index in 0..4 {
            if index <= chunk.len() {
                let sextet: usize =
                    usize::try_from((bits >> (18 - 6 * index)) & 0x3f).expect("six bits");
                out.push(char::from(STANDARD[sextet]));
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// Decode base64 in either alphabet, padded or not.
pub fn unb64(text: &str) -> Vec<u8> {
    let mut bits: u32 = 0;
    let mut count: u32 = 0;
    let mut out: Vec<u8> = Vec::new();
    for byte in text.bytes() {
        let value: u8 = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            _ => continue,
        };
        bits = (bits << 6) | u32::from(value);
        count += 6;
        if count >= 8 {
            count -= 8;
            out.push(u8::try_from((bits >> count) & 0xff).expect("a byte"));
        }
    }
    out
}

/// Decode hex.
pub fn unhex(text: &str) -> Vec<u8> {
    (0..text.len())
        .step_by(2)
        .map(|index| u8::from_str_radix(&text[index..index + 2], 16).expect("hex"))
        .collect()
}

/// The scripted resolver of the fixture: every name of `resolved` answers
/// its addresses, any other name fails as an `OSError`.
pub fn resolver(resolved: &Value) -> Resolver {
    let table: BTreeMap<String, Vec<IpAddr>> = resolved
        .as_object()
        .expect("resolved")
        .iter()
        .map(|(name, addresses)| {
            let parsed: Vec<IpAddr> = addresses
                .as_array()
                .expect("addresses")
                .iter()
                .map(|address| address.as_str().expect("address").parse().expect("an IP"))
                .collect();
            (name.clone(), parsed)
        })
        .collect();
    let table: Arc<BTreeMap<String, Vec<IpAddr>>> = Arc::new(table);
    Arc::new(move |host: String| {
        let answer: Option<Vec<IpAddr>> = table.get(&host).cloned();
        Box::pin(async move {
            answer.ok_or_else(|| -> tempest_rust_sdk::core::BoxError {
                format!("unknown host {host}").into()
            })
        })
    })
}

#[derive(Debug, Default)]
struct State {
    script: BTreeMap<String, Vec<Value>>,
    requests: BTreeMap<String, Vec<Value>>,
    unexpected: Vec<String>,
}

/// A running fake push service: one request per connection, then close.
#[derive(Clone)]
pub struct FakePushServer {
    /// The port it listens on.
    pub port: u16,
    state: Arc<Mutex<State>>,
}

impl FakePushServer {
    /// Listen on a free loopback port with an empty script.
    pub async fn start() -> Self {
        let state: Arc<Mutex<State>> = Arc::new(Mutex::new(State::default()));
        let listener: TcpListener = TcpListener::bind("127.0.0.1:0").await.expect("binds");
        let port: u16 = listener.local_addr().expect("address").port();
        let shared: Arc<Mutex<State>> = Arc::clone(&state);
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                tokio::spawn(serve(stream, Arc::clone(&shared)));
            }
        });
        Self { port, state }
    }

    /// Queue `replies` for `path`, after the ones it still has. A path with
    /// no reply left gets an empty `201`; one never named is refused.
    pub fn push(&self, path: &str, replies: &[Value]) {
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .script
            .entry(path.to_owned())
            .or_default()
            .extend_from_slice(replies);
    }

    /// Replace the replies of `path`.
    pub fn set(&self, path: &str, replies: &[Value]) {
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .script
            .insert(path.to_owned(), replies.to_vec());
    }

    /// The requests received since the last call, per path; then forget
    /// them.
    pub fn take(&self) -> Value {
        let taken: BTreeMap<String, Vec<Value>> = std::mem::take(
            &mut self
                .state
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .requests,
        );
        Value::Object(
            taken
                .into_iter()
                .map(|(path, list)| (path, Value::Array(list)))
                .collect(),
        )
    }
}

/// A request nobody scripted fails the test that owns the server: it came
/// from somewhere else, or the test forgot to say it expects it.
impl Drop for FakePushServer {
    fn drop(&mut self) {
        let state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if !std::thread::panicking() {
            assert!(
                state.unexpected.is_empty(),
                "requests to paths without a script: {:?}",
                state.unexpected
            );
        }
    }
}

async fn serve(stream: TcpStream, state: Arc<Mutex<State>>) {
    let mut reader: BufReader<TcpStream> = BufReader::new(stream);
    let mut lines: Vec<String> = Vec::new();
    loop {
        let mut raw: Vec<u8> = Vec::new();
        match reader.read_until(b'\n', &mut raw).await {
            Ok(0) | Err(_) => return,
            Ok(_) => {}
        }
        let line: String = raw.iter().map(|byte| char::from(*byte)).collect();
        let line: &str = line.trim_end_matches(['\r', '\n']);
        if line.is_empty() {
            break;
        }
        lines.push(line.to_owned());
    }
    let mut request_line = lines[0].splitn(3, ' ');
    let method: String = request_line.next().unwrap_or_default().to_owned();
    let target: String = request_line.next().unwrap_or_default().to_owned();
    let mut headers: Vec<(String, String)> = lines[1..]
        .iter()
        .map(|line| {
            let (name, value) = line.split_once(':').unwrap_or((line, ""));
            (name.trim().to_lowercase(), value.trim().to_owned())
        })
        .collect();
    let length: usize = headers
        .iter()
        .find(|(name, _)| name == "content-length")
        .map_or(0, |(_, value)| value.parse().expect("length"));
    let mut body: Vec<u8> = vec![0; length];
    if reader.read_exact(&mut body).await.is_err() {
        return;
    }
    headers.retain(|(name, _)| !IGNORED_HEADERS.contains(&name.as_str()));
    headers.sort();
    let path: String = target.split('?').next().unwrap_or_default().to_owned();
    let reply: Value = {
        let mut state = state.lock().unwrap_or_else(PoisonError::into_inner);
        if !state.script.contains_key(&path) {
            state.unexpected.push(format!("{method} {path}"));
            return;
        }
        state.requests.entry(path.clone()).or_default().push(json!({
            "method": method,
            "target": target,
            "headers": headers.iter().map(|(name, value)| json!([name, value])).collect::<Vec<Value>>(),
            "body": b64(&body),
        }));
        match state.script.get_mut(&path) {
            Some(replies) if !replies.is_empty() => replies.remove(0),
            _ => json!({"status": 201}),
        }
    };
    if let Some(delay) = reply["delay"].as_f64().filter(|delay| *delay > 0.0) {
        tokio::time::sleep(Duration::from_secs_f64(delay)).await;
    }
    let content: String = match &reply["body"] {
        Value::String(text) => text.clone(),
        Value::Null => String::new(),
        other => other.to_string(),
    };
    let mut head: String = format!(
        "HTTP/1.1 {} Reason\r\nContent-Length: {}\r\n",
        reply["status"].as_u64().expect("status"),
        content.len()
    );
    for pair in reply["headers"].as_array().into_iter().flatten() {
        head.push_str(pair[0].as_str().expect("name"));
        head.push_str(": ");
        head.push_str(pair[1].as_str().expect("value"));
        head.push_str("\r\n");
    }
    head.push_str("Connection: close\r\n\r\n");
    let mut stream: TcpStream = reader.into_inner();
    let _ = stream
        .write_all(format!("{head}{content}").as_bytes())
        .await;
    let _ = stream.shutdown().await;
}

/// The path of a URL, without query or fragment.
pub fn path_of(url: &str) -> String {
    let after_scheme: &str = url.split_once("://").map_or(url, |(_, rest)| rest);
    let path: &str = after_scheme
        .find('/')
        .map_or("/", |index| &after_scheme[index..]);
    path.split(['?', '#']).next().unwrap_or_default().to_owned()
}

/// The URL with scheme and authority swapped for `http://127.0.0.1:port`,
/// path and query kept.
pub fn local_url(url: &str, port: u16) -> String {
    let after_scheme: &str = url.split_once("://").map_or(url, |(_, rest)| rest);
    let path: &str = after_scheme
        .find('/')
        .map_or("/", |index| &after_scheme[index..]);
    let path: &str = path.split('#').next().unwrap_or_default();
    format!("http://127.0.0.1:{port}{path}")
}

/// Python's `fake_session`: the default session, with private networks
/// allowed, sending every request to the fake server and recording the
/// address the egress check pinned.
pub struct ForwardingSession {
    inner: ReqwestWebPushSession,
    port: u16,
    /// The pinned address of every request, as text.
    pub pinned: Arc<Mutex<Vec<Value>>>,
}

impl ForwardingSession {
    /// Forward to `port`, waiting at most `timeout` seconds.
    pub fn new(port: u16, timeout: f64, resolver: Resolver) -> Self {
        Self {
            inner: ReqwestWebPushSession::new(timeout, true, resolver).expect("builds"),
            port,
            pinned: Arc::new(Mutex::new(Vec::new())),
        }
    }

    /// The pinned addresses recorded, in order.
    pub fn pinned(&self) -> Value {
        Value::Array(
            self.pinned
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone(),
        )
    }
}

impl WebPushSession for ForwardingSession {
    fn post(&self, request: WebPushRequest) -> BoxFuture<'_, Result<u16, WebPushSessionError>> {
        self.pinned
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(
                request
                    .pinned_address
                    .map_or(Value::Null, |address| Value::from(address.to_string())),
            );
        let forwarded: WebPushRequest = WebPushRequest {
            url: local_url(&request.url, self.port),
            ..request
        };
        self.inner.post(forwarded)
    }
}
