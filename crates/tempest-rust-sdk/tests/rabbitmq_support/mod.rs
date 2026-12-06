//! The disposable `RabbitMQ` the queue contract tests run against, read
//! through its management API in the shape
//! `scripts/python_queue_rabbitmq_fixtures.py` records.
#![allow(dead_code)]

use std::fmt::Write as _;
use std::sync::LazyLock;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::{Map, Value, json};

/// Upper bound on waiting for the broker; bounds the failure, not the pass.
pub const DEADLINE: Duration = Duration::from_secs(15);

const APP_ID_PYTHON: &str = "faststream-0.7.5";

static HTTP: LazyLock<reqwest::Client> = LazyLock::new(|| {
    reqwest::Client::builder()
        .pool_max_idle_per_host(0)
        .build()
        .expect("a client")
});

/// A variable `scripts/with_rabbitmq.sh` exports.
///
/// Panics without it: a test that needs `RabbitMQ` fails instead of
/// skipping. `make test` starts the container and sets it.
pub fn env(name: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| {
        panic!("{name} must be set by scripts/with_rabbitmq.sh: run the tests with `make test`")
    })
}

/// Percent-encode one path segment.
pub fn segment(value: &str) -> String {
    let mut encoded: String = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            encoded.push(char::from(byte));
        } else {
            write!(encoded, "%{byte:02X}").expect("writing to a String");
        }
    }
    encoded
}

/// Call the management API; `Value::Null` for an empty answer.
pub async fn api(method: reqwest::Method, path: &str, body: Option<&Value>) -> Value {
    let mut request = HTTP
        .request(
            method.clone(),
            format!("{}/api{path}", env("TEMPEST_TEST_RABBITMQ_API")),
        )
        .basic_auth(
            env("TEMPEST_TEST_RABBITMQ_USER"),
            Some(env("TEMPEST_TEST_RABBITMQ_PASSWORD")),
        )
        .header("content-type", "application/json");
    if let Some(body) = body {
        request = request.body(serde_json::to_vec(body).expect("JSON"));
    }
    let response = request.send().await.expect("the management API answers");
    let status = response.status();
    let raw = response.bytes().await.expect("a body");
    assert!(
        status.is_success(),
        "{method} {path}: {status} {}",
        String::from_utf8_lossy(&raw)
    );
    if raw.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&raw).expect("JSON answer")
    }
}

/// Create `vhost` afresh with every permission for the test user; its AMQP
/// URL.
pub async fn create_vhost(vhost: &str) -> String {
    let existing: Value = api(reqwest::Method::GET, "/vhosts", None).await;
    if existing
        .as_array()
        .expect("list")
        .iter()
        .any(|item| item["name"] == vhost)
    {
        drop_vhost(vhost).await;
    }
    api(
        reqwest::Method::PUT,
        &format!("/vhosts/{}", segment(vhost)),
        None,
    )
    .await;
    api(
        reqwest::Method::PUT,
        &format!(
            "/permissions/{}/{}",
            segment(vhost),
            env("TEMPEST_TEST_RABBITMQ_USER")
        ),
        Some(&json!({"configure": ".*", "write": ".*", "read": ".*"})),
    )
    .await;
    format!("{}/{}", env("TEMPEST_TEST_AMQP_URL"), segment(vhost))
}

/// Delete `vhost` and everything in it.
pub async fn drop_vhost(vhost: &str) {
    api(
        reqwest::Method::DELETE,
        &format!("/vhosts/{}", segment(vhost)),
        None,
    )
    .await;
}

fn pick(item: &Value, keys: &[&str]) -> Value {
    Value::Object(
        keys.iter()
            .map(|key| ((*key).to_owned(), item[*key].clone()))
            .collect(),
    )
}

fn list(value: Value) -> Vec<Value> {
    match value {
        Value::Array(items) => items,
        other => panic!("a list, got {other}"),
    }
}

/// The sorted queues, exchanges and bindings of `vhost`, without the
/// default and `amq.*` exchanges and the default-exchange bindings.
pub async fn broker_state(vhost: &str) -> Value {
    let path: String = segment(vhost);
    let mut queues: Vec<Value> =
        list(api(reqwest::Method::GET, &format!("/queues/{path}"), None).await)
            .iter()
            .map(|queue| {
                pick(
                    queue,
                    &["name", "durable", "auto_delete", "exclusive", "arguments"],
                )
            })
            .collect();
    queues.sort_by(|a, b| a["name"].as_str().cmp(&b["name"].as_str()));
    let mut exchanges: Vec<Value> =
        list(api(reqwest::Method::GET, &format!("/exchanges/{path}"), None).await)
            .iter()
            .filter(|exchange| {
                exchange["name"]
                    .as_str()
                    .is_some_and(|name| !name.is_empty() && !name.starts_with("amq."))
            })
            .map(|exchange| {
                pick(
                    exchange,
                    &[
                        "name",
                        "type",
                        "durable",
                        "auto_delete",
                        "internal",
                        "arguments",
                    ],
                )
            })
            .collect();
    exchanges.sort_by(|a, b| a["name"].as_str().cmp(&b["name"].as_str()));
    let mut bindings: Vec<Value> =
        list(api(reqwest::Method::GET, &format!("/bindings/{path}"), None).await)
            .iter()
            .filter(|binding| {
                binding["source"]
                    .as_str()
                    .is_some_and(|source| !source.is_empty())
            })
            .map(|binding| {
                pick(
                    binding,
                    &[
                        "source",
                        "destination",
                        "destination_type",
                        "routing_key",
                        "arguments",
                    ],
                )
            })
            .collect();
    bindings.sort_by(|a, b| {
        let key = |item: &Value| {
            (
                item["source"].as_str().unwrap_or_default().to_owned(),
                item["destination"].as_str().unwrap_or_default().to_owned(),
                item["routing_key"].as_str().unwrap_or_default().to_owned(),
            )
        };
        key(a).cmp(&key(b))
    });
    json!({"queues": queues, "exchanges": exchanges, "bindings": bindings})
}

fn is_uuid4(text: &str) -> bool {
    uuid::Uuid::parse_str(text).is_ok_and(|id| {
        id.get_version_num() == 4 && text.len() == 36 && text == id.hyphenated().to_string()
    })
}

fn is_uuid4_hex(text: &str) -> bool {
    text.len() == 32
        && uuid::Uuid::parse_str(text)
            .is_ok_and(|id| id.get_version_num() == 4 && text == id.simple().to_string())
}

/// Replace random ids and `x-death` times by the recorder's markers.
pub fn normalize(value: Value) -> Value {
    match value {
        Value::Object(map) => Value::Object(
            map.into_iter()
                .map(|(key, item)| {
                    let item: Value = if key == "time" {
                        json!("<time>")
                    } else {
                        normalize(item)
                    };
                    (key, item)
                })
                .collect(),
        ),
        Value::Array(items) => Value::Array(items.into_iter().map(normalize).collect()),
        Value::String(text) if is_uuid4(&text) => json!("<uuid4>"),
        Value::String(text) if is_uuid4_hex(&text) => json!("<uuid4-hex>"),
        other => other,
    }
}

fn now() -> i64 {
    i64::try_from(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("after the epoch")
            .as_secs(),
    )
    .expect("fits")
}

/// Remove up to `count` messages from `queue` and describe them as the
/// recorder does.
pub async fn take(vhost: &str, queue: &str, count: u32) -> Vec<Value> {
    let messages: Vec<Value> = list(
        api(
            reqwest::Method::POST,
            &format!("/queues/{}/{}/get", segment(vhost), segment(queue)),
            Some(&json!({"count": count, "ackmode": "ack_requeue_false", "encoding": "auto"})),
        )
        .await,
    );
    messages
        .into_iter()
        .map(|message| {
            let mut properties: Map<String, Value> = message["properties"]
                .as_object()
                .cloned()
                .unwrap_or_default();
            if let Some(stamp) = properties.get("timestamp").and_then(Value::as_i64)
                && (stamp - now()).abs() < 60
            {
                properties.insert("timestamp".to_owned(), json!("<now>"));
            }
            normalize(json!({
                "payload": message["payload"],
                "payload_encoding": message["payload_encoding"],
                "exchange": message["exchange"],
                "routing_key": message["routing_key"],
                "redelivered": message["redelivered"],
                "properties": properties,
            }))
        })
        .collect()
}

/// How many messages `queue` holds, from a `get` that requeues them.
pub async fn depth(vhost: &str, queue: &str) -> usize {
    list(
        api(
            reqwest::Method::POST,
            &format!("/queues/{}/{}/get", segment(vhost), segment(queue)),
            Some(&json!({"count": 1000, "ackmode": "reject_requeue_true", "encoding": "auto"})),
        )
        .await,
    )
    .len()
}

/// Declare a durable classic `queue` through the API.
pub async fn declare_queue(vhost: &str, queue: &str) {
    api(
        reqwest::Method::PUT,
        &format!("/queues/{}/{}", segment(vhost), segment(queue)),
        Some(&json!({"durable": true, "arguments": {"x-queue-type": "classic"}})),
    )
    .await;
}

/// Bind `queue` to `exchange` under `routing_key` through the API.
pub async fn bind(vhost: &str, queue: &str, exchange: &str, routing_key: &str) {
    api(
        reqwest::Method::POST,
        &format!(
            "/bindings/{}/e/{}/q/{}",
            segment(vhost),
            segment(exchange),
            segment(queue)
        ),
        Some(&json!({"routing_key": routing_key})),
    )
    .await;
}

/// Publish through the default exchange of `vhost` with the API.
pub async fn publish_raw(vhost: &str, routing_key: &str, payload: &str, properties: Value) {
    api(
        reqwest::Method::POST,
        &format!("/exchanges/{}/amq.default/publish", segment(vhost)),
        Some(&json!({
            "routing_key": routing_key,
            "payload": payload,
            "payload_encoding": "string",
            "properties": properties,
        })),
    )
    .await;
}

/// Wait until `predicate` holds, failing after [`DEADLINE`].
pub async fn until<F, Fut>(what: &str, mut predicate: F)
where
    F: FnMut() -> Fut,
    Fut: Future<Output = bool>,
{
    let deadline: tokio::time::Instant = tokio::time::Instant::now() + DEADLINE;
    while tokio::time::Instant::now() < deadline {
        if predicate().await {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("timed out waiting for {what}");
}

/// The recorded message with Python's `app_id` replaced by the Rust one
/// (D11).
pub fn with_rust_app_id(mut message: Value) -> Value {
    if message["properties"]["app_id"] == APP_ID_PYTHON {
        message["properties"]["app_id"] = json!(tempest_rust_sdk::queue::APP_ID);
    }
    message
}
