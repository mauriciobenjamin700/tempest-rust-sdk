//! The fake HTTP server of `scripts/python_http_fixtures.py` (`FakeHttp`),
//! reply for reply, so the Rust client faces what the Python one faced.
#![allow(dead_code)]

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use serde_json::{Value, json};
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

/// Replies per path and requests per path, shared with the connections.
#[derive(Debug, Default)]
struct State {
    script: BTreeMap<String, Vec<Value>>,
    requests: BTreeMap<String, Vec<Value>>,
    unexpected: Vec<String>,
}

/// A running fake server.
pub struct FakeHttp {
    /// The port it listens on.
    pub port: u16,
    state: Arc<Mutex<State>>,
}

impl FakeHttp {
    /// Serve `script` (path to the replies it gets, in order). A path with
    /// no reply left gets an empty `200`; one that is not there is refused.
    pub async fn start(script: &Value) -> Self {
        let mut replies: BTreeMap<String, Vec<Value>> = BTreeMap::new();
        for (path, steps) in script.as_object().expect("script") {
            replies.insert(path.clone(), steps.as_array().expect("steps").clone());
        }
        let state: Arc<Mutex<State>> = Arc::new(Mutex::new(State {
            script: replies,
            requests: BTreeMap::new(),
            unexpected: Vec::new(),
        }));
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

    /// Queue more replies for `path`, after the ones it still has.
    pub fn push(&self, path: &str, replies: &[Value]) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state
            .script
            .entry(path.to_owned())
            .or_default()
            .extend_from_slice(replies);
    }

    /// The paths that still have replies nobody asked for.
    pub fn unused(&self) -> Vec<String> {
        let state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state
            .script
            .iter()
            .filter(|(_, replies)| !replies.is_empty())
            .map(|(path, _)| path.clone())
            .collect()
    }

    /// The requests received so far, per path, as the fixture writes them.
    pub fn requests(&self) -> Value {
        let state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let mut requests: serde_json::Map<String, Value> = serde_json::Map::new();
        for (path, list) in &state.requests {
            requests.insert(path.clone(), Value::Array(list.clone()));
        }
        Value::Object(requests)
    }
}

/// A request nobody scripted fails the test that owns the server: it came
/// from somewhere else, or the test forgot to say it expects it.
impl Drop for FakeHttp {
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

async fn read_body(
    reader: &mut BufReader<TcpStream>,
    headers: &[(String, String)],
) -> Option<Vec<u8>> {
    let find = |name: &str| {
        headers
            .iter()
            .rev()
            .find(|(header, _)| header == name)
            .map(|(_, value)| value.clone())
    };
    if find("transfer-encoding").is_some_and(|value| value.eq_ignore_ascii_case("chunked")) {
        let mut body: Vec<u8> = Vec::new();
        loop {
            let mut size_line: String = String::new();
            reader.read_line(&mut size_line).await.ok()?;
            let size_text: &str = size_line.split(';').next().unwrap_or_default().trim();
            let size: usize = usize::from_str_radix(size_text, 16).ok()?;
            if size == 0 {
                let mut end: String = String::new();
                reader.read_line(&mut end).await.ok()?;
                return Some(body);
            }
            let mut chunk: Vec<u8> = vec![0; size + 2];
            reader.read_exact(&mut chunk).await.ok()?;
            chunk.truncate(size);
            body.extend_from_slice(&chunk);
        }
    }
    let length: usize = find("content-length").map_or(0, |value| value.parse().expect("length"));
    let mut body: Vec<u8> = vec![0; length];
    reader.read_exact(&mut body).await.ok()?;
    Some(body)
}

async fn read_request(
    reader: &mut BufReader<TcpStream>,
) -> Option<(String, String, Vec<(String, String)>, Vec<u8>)> {
    let mut lines: Vec<String> = Vec::new();
    loop {
        let mut raw: Vec<u8> = Vec::new();
        let read: usize = reader.read_until(b'\n', &mut raw).await.ok()?;
        if read == 0 {
            return None;
        }
        let line: String = raw.iter().map(|byte| char::from(*byte)).collect();
        let line: &str = line.trim_end_matches(['\r', '\n']);
        if line.is_empty() {
            break;
        }
        lines.push(line.to_owned());
    }
    let mut request_line = lines.first()?.splitn(3, ' ');
    let method: String = request_line.next()?.to_owned();
    let target: String = request_line.next()?.to_owned();
    let headers: Vec<(String, String)> = lines[1..]
        .iter()
        .map(|line| {
            let (name, value) = line.split_once(':').unwrap_or((line, ""));
            (name.trim().to_lowercase(), value.trim().to_owned())
        })
        .collect();
    let body: Vec<u8> = read_body(reader, &headers).await?;
    Some((method, target, headers, body))
}

/// The request as the fixture records it: method, target, the SDK's
/// headers sorted by name, the body text with the boundary as `BOUNDARY`.
fn record(method: &str, target: &str, headers: &[(String, String)], body: &[u8]) -> Value {
    let mut kept: Vec<(String, String)> = headers
        .iter()
        .filter(|(name, _)| !IGNORED_HEADERS.contains(&name.as_str()))
        .cloned()
        .collect();
    kept.sort_by(|left, right| left.0.cmp(&right.0));
    let mut text: String = String::from_utf8_lossy(body).into_owned();
    let boundary: Option<String> = kept.iter().find_map(|(name, value)| {
        (name == "content-type")
            .then(|| {
                value
                    .split_once("boundary=")
                    .map(|(_, boundary)| boundary.to_owned())
            })
            .flatten()
    });
    if let Some(boundary) = boundary {
        text = text.replace(&boundary, "BOUNDARY");
        kept = kept
            .into_iter()
            .map(|(name, value)| (name, value.replace(&boundary, "BOUNDARY")))
            .collect();
    }
    let headers: Vec<Value> = kept
        .into_iter()
        .map(|(name, value)| json!([name, value]))
        .collect();
    json!({"method": method, "target": target, "headers": headers, "body": text})
}

async fn serve(stream: TcpStream, state: Arc<Mutex<State>>) {
    let mut reader: BufReader<TcpStream> = BufReader::new(stream);
    let Some((method, target, headers, body)) = read_request(&mut reader).await else {
        return;
    };
    let path: String = target.split('?').next().unwrap_or_default().to_owned();
    let step: Value = {
        let mut state = state.lock().unwrap_or_else(PoisonError::into_inner);
        if !state.script.contains_key(&path) {
            state.unexpected.push(format!("{method} {path}"));
            return;
        }
        state
            .requests
            .entry(path.clone())
            .or_default()
            .push(record(&method, &target, &headers, &body));
        match state.script.get_mut(&path) {
            Some(steps) if !steps.is_empty() => steps.remove(0),
            _ => json!({"status": 200}),
        }
    };
    let mut stream: TcpStream = reader.into_inner();
    let _ = reply(&mut stream, &step).await;
    let _ = stream.shutdown().await;
}

async fn pause(seconds: Option<f64>) {
    if let Some(seconds) = seconds.filter(|seconds| *seconds > 0.0) {
        tokio::time::sleep(Duration::from_secs_f64(seconds)).await;
    }
}

async fn reply(stream: &mut TcpStream, step: &Value) -> std::io::Result<()> {
    pause(step["delay"].as_f64()).await;
    if step["close"].as_bool() == Some(true) {
        return Ok(());
    }
    let status: u64 = step["status"].as_u64().expect("status");
    let reason: &str = if status < 400 { "OK" } else { "Error" };
    let mut head: Vec<String> = vec![format!("HTTP/1.1 {status} {reason}")];
    for pair in step["headers"].as_array().into_iter().flatten() {
        head.push(format!(
            "{}: {}",
            pair[0].as_str().expect("name"),
            pair[1].as_str().expect("value")
        ));
    }
    head.push("connection: close".to_owned());
    let latin1 = |text: &str| -> Vec<u8> {
        text.chars()
            .map(|character| u8::try_from(u32::from(character)).expect("latin-1"))
            .collect()
    };
    if let Some(chunks) = step["chunks"].as_array() {
        head.push("transfer-encoding: chunked".to_owned());
        stream
            .write_all(&latin1(&format!("{}\r\n\r\n", head.join("\r\n"))))
            .await?;
        stream.flush().await?;
        for chunk in chunks {
            pause(chunk[0].as_f64()).await;
            let data: &[u8] = chunk[1].as_str().expect("text").as_bytes();
            let mut frame: Vec<u8> = format!("{:x}\r\n", data.len()).into_bytes();
            frame.extend_from_slice(data);
            frame.extend_from_slice(b"\r\n");
            stream.write_all(&frame).await?;
            stream.flush().await?;
        }
        stream.write_all(b"0\r\n\r\n").await?;
    } else {
        let body: &[u8] = step["body"].as_str().unwrap_or_default().as_bytes();
        head.push(format!("content-length: {}", body.len()));
        let mut message: Vec<u8> = latin1(&format!("{}\r\n\r\n", head.join("\r\n")));
        message.extend_from_slice(body);
        stream.write_all(&message).await?;
    }
    stream.flush().await
}
