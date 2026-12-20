//! Shared mock HTTP server and test doubles for `geo_routing_geocoding_contract`.

#![allow(dead_code)]

use std::num::NonZeroU32;
use std::sync::{Arc, Mutex, PoisonError};

use serde_json::{Map, Value, json};
use tempest_rust_sdk::geo::{
    Coordinate, GeocodeCacheError, GeocodeCacheFuture, GeocodeCacheStore, GeocodeResult,
    GeocodingBackend, GeocodingError, GeocodingFuture, InMemoryGeocodeCacheStore, TravelModeEnum,
};
use tempest_rust_sdk::http_client::{HttpClient, HttpClientOptions};
use tempest_rust_sdk::retry::RetryPolicy;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};

pub fn float(value: &Value) -> f64 {
    value.as_f64().expect("number")
}

pub fn text(value: &Value) -> &str {
    value.as_str().expect("string")
}

pub fn coord(pair: &Value) -> Coordinate {
    Coordinate::new(float(&pair[0]), float(&pair[1]))
}

pub fn mode(name: &str) -> TravelModeEnum {
    [
        TravelModeEnum::Car,
        TravelModeEnum::Motorcycle,
        TravelModeEnum::Bus,
        TravelModeEnum::Bicycle,
        TravelModeEnum::Pedestrian,
    ]
    .into_iter()
    .find(|candidate| candidate.as_ref() == name)
    .expect("travel mode")
}

pub fn same_bits(actual: &Value, expected: &Value) -> bool {
    match (actual, expected) {
        (Value::Number(left), Value::Number(right)) if left.is_f64() || right.is_f64() => {
            left.as_f64().map(f64::to_bits) == right.as_f64().map(f64::to_bits)
        }
        (Value::Array(left), Value::Array(right)) => {
            left.len() == right.len() && left.iter().zip(right).all(|(a, b)| same_bits(a, b))
        }
        (Value::Object(left), Value::Object(right)) => {
            left.len() == right.len()
                && left
                    .iter()
                    .all(|(key, value)| right.get(key).is_some_and(|other| same_bits(value, other)))
        }
        _ => actual == expected,
    }
}

pub fn single_attempt_http() -> HttpClient {
    HttpClient::new(HttpClientOptions {
        retry_policy: RetryPolicy {
            max_attempts: NonZeroU32::MIN,
            ..RetryPolicy::default()
        },
        propagate_request_id: false,
        ..HttpClientOptions::default()
    })
    .expect("http client")
}

pub struct MockServer {
    pub base_url: String,
    requests: Arc<Mutex<Vec<Value>>>,
}

impl MockServer {
    pub async fn start(replies: Vec<Value>) -> Self {
        let queue: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(replies));
        let requests: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
        let listener: TcpListener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let port: u16 = listener.local_addr().expect("addr").port();
        let req_clone: Arc<Mutex<Vec<Value>>> = Arc::clone(&requests);
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let q: Arc<Mutex<Vec<Value>>> = Arc::clone(&queue);
                let r: Arc<Mutex<Vec<Value>>> = Arc::clone(&req_clone);
                tokio::spawn(async move {
                    serve_once(stream, q, r).await;
                });
            }
        });
        Self {
            base_url: format!("http://127.0.0.1:{port}"),
            requests,
        }
    }

    pub fn requests(&self) -> Vec<Value> {
        self.requests
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

async fn serve_once(
    stream: TcpStream,
    queue: Arc<Mutex<Vec<Value>>>,
    requests: Arc<Mutex<Vec<Value>>>,
) {
    let mut reader: BufReader<TcpStream> = BufReader::new(stream);
    let mut lines: Vec<String> = Vec::new();
    loop {
        let mut line: String = String::new();
        let Ok(read) = reader.read_line(&mut line).await else {
            return;
        };
        if read == 0 {
            return;
        }
        let trimmed: &str = line.trim_end_matches(['\r', '\n']);
        if trimmed.is_empty() {
            break;
        }
        lines.push(trimmed.to_owned());
    }
    let Some(first) = lines.first() else {
        return;
    };
    let mut parts = first.splitn(3, ' ');
    let method: String = parts.next().unwrap_or_default().to_owned();
    let target: String = parts.next().unwrap_or_default().to_owned();
    let mut headers: Map<String, Value> = Map::new();
    let mut content_length: usize = 0;
    for line in &lines[1..] {
        if let Some((name, value)) = line.split_once(':') {
            let lower: String = name.trim().to_ascii_lowercase();
            let trimmed: &str = value.trim();
            if lower == "content-length" {
                content_length = trimmed.parse().unwrap_or(0);
            }
            if lower == "user-agent" || lower == "accept-language" {
                headers.insert(lower, Value::String(trimmed.to_owned()));
            }
        }
    }
    if content_length > 0 {
        let mut discard: Vec<u8> = vec![0; content_length];
        let _ = reader.read_exact(&mut discard).await;
    }
    requests
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .push(json!({
            "method": method,
            "target": target,
            "headers": Value::Object(headers),
        }));
    let reply: Value = {
        let mut locked = queue.lock().unwrap_or_else(PoisonError::into_inner);
        if locked.is_empty() {
            json!({"status": 200, "body": "{}"})
        } else {
            locked.remove(0)
        }
    };
    let status: u64 = reply["status"].as_u64().unwrap_or(200);
    let body: &[u8] = reply["body"].as_str().unwrap_or_default().as_bytes();
    let content_type: &str = reply["content_type"].as_str().unwrap_or("application/json");
    let head: String = format!(
        "HTTP/1.1 {status} OK\r\ncontent-type: {content_type}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
        body.len()
    );
    let mut stream: TcpStream = reader.into_inner();
    let _ = stream.write_all(head.as_bytes()).await;
    let _ = stream.write_all(body).await;
    let _ = stream.flush().await;
    let _ = stream.shutdown().await;
}

pub struct SpyStore {
    inner: InMemoryGeocodeCacheStore,
    last_key: Mutex<Option<String>>,
}

impl SpyStore {
    pub fn new() -> Self {
        Self {
            inner: InMemoryGeocodeCacheStore::new(),
            last_key: Mutex::new(None),
        }
    }

    pub fn last_key(&self) -> String {
        self.last_key
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
            .expect("recorded key")
    }
}

impl GeocodeCacheStore for SpyStore {
    fn get<'a>(&'a self, key: &'a str) -> GeocodeCacheFuture<'a, Option<String>> {
        *self.last_key.lock().unwrap_or_else(PoisonError::into_inner) = Some(key.to_owned());
        self.inner.get(key)
    }

    fn set<'a>(
        &'a self,
        key: &'a str,
        value: &'a str,
        ttl_seconds: u64,
    ) -> GeocodeCacheFuture<'a, ()> {
        self.inner.set(key, value, ttl_seconds)
    }
}

pub struct BrokenStore;

impl GeocodeCacheStore for BrokenStore {
    fn get<'a>(&'a self, _key: &'a str) -> GeocodeCacheFuture<'a, Option<String>> {
        Box::pin(async { Err(GeocodeCacheError::from("redis read boom")) })
    }

    fn set<'a>(
        &'a self,
        _key: &'a str,
        _value: &'a str,
        _ttl_seconds: u64,
    ) -> GeocodeCacheFuture<'a, ()> {
        Box::pin(async { Err(GeocodeCacheError::from("redis write boom")) })
    }
}

type GeocoderHandler =
    Box<dyn Fn(&str, &Value) -> Result<Option<GeocodeResult>, GeocodingError> + Send + Sync>;

pub struct RecordingGeocoder {
    handler: GeocoderHandler,
    calls: Mutex<Vec<Value>>,
}

impl RecordingGeocoder {
    pub fn new(
        handler: impl Fn(&str, &Value) -> Result<Option<GeocodeResult>, GeocodingError>
        + Send
        + Sync
        + 'static,
    ) -> Self {
        Self {
            handler: Box::new(handler),
            calls: Mutex::new(Vec::new()),
        }
    }

    pub fn calls(&self) -> Vec<Value> {
        self.calls
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    pub fn clear(&self) {
        self.calls
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clear();
    }
}

impl GeocodingBackend for RecordingGeocoder {
    fn geocode<'a>(&'a self, query: &'a str) -> GeocodingFuture<'a, Option<GeocodeResult>> {
        let arg: Value = json!(query);
        self.calls
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(json!({"op": "geocode", "query": query}));
        let result: Result<Option<GeocodeResult>, GeocodingError> = (self.handler)("geocode", &arg);
        Box::pin(async move { result })
    }

    fn reverse<'a>(
        &'a self,
        coordinate: &'a Coordinate,
    ) -> GeocodingFuture<'a, Option<GeocodeResult>> {
        let arg: Value = json!([coordinate.latitude, coordinate.longitude]);
        self.calls
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(json!({
                "op": "reverse",
                "latitude": coordinate.latitude,
                "longitude": coordinate.longitude,
            }));
        let result: Result<Option<GeocodeResult>, GeocodingError> = (self.handler)("reverse", &arg);
        Box::pin(async move { result })
    }
}
