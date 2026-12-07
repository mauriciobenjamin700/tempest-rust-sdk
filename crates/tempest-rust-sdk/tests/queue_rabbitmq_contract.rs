//! Contract tests: the broker publishes, declares and consumes on a real
//! `RabbitMQ` as Python's `MessageBroker` does.
//!
//! `tests/fixtures/queue_rabbitmq.json` is recorded by
//! `scripts/python_queue_rabbitmq_fixtures.py` against a disposable
//! `RabbitMQ` (pinned v0.385.0, `FastStream` 0.7.5). These tests run each
//! scenario against the disposable `RabbitMQ` of `make test`
//! (`scripts/with_rabbitmq.sh`), one vhost per scenario, and read the
//! broker back through the management API, as the recorder does.

#![cfg(all(feature = "queue", feature = "http"))]

mod rabbitmq_support;

use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use tempest_rust_sdk::core::{BoxError, BoxFuture, with_request_id};
use tempest_rust_sdk::queue::{
    ConsumeMiddleware, ConsumeResult, ConsumerOptions, ConsumerRetryPolicy, DeadLetter,
    DeadLetterSpec, ExchangeKindEnum, ExchangeSpec, MemoryDedupStore, MessageBroker, Next, Payload,
    PublishExchange, PublishOptions, QueueMessage, QueueSpec, QueueSpecOptions, QueueTypeEnum,
    RabbitOptions, ReplayOptions, RetryQueuesOptions, RetryTopology, delivery_attempt,
    retry_queues,
};

use rabbitmq_support::{
    bind, broker_state, create_vhost, declare_queue, depth, drop_vhost, normalize, publish_raw,
    take, until, with_rust_app_id,
};

const FIXTURES: &str = include_str!("fixtures/queue_rabbitmq.json");

static FIXTURE: LazyLock<Value> =
    LazyLock::new(|| serde_json::from_str(FIXTURES).expect("valid JSON"));

const RAW_BYTES: &[u8] = b"\x00raw\xff";

const RAW_BYTES_B64: &str = "AHJhd/8=";

type Received = Arc<Mutex<Vec<Value>>>;

#[derive(Debug, Serialize, Deserialize)]
#[expect(
    clippy::struct_field_names,
    reason = "the fields of Python's `Order` model, as the recorder serializes them"
)]
struct Order {
    order_id: String,
    #[serde(default = "default_total")]
    total: f64,
    #[serde(default = "default_name")]
    name: String,
}

fn default_total() -> f64 {
    1.5
}

fn default_name() -> String {
    "café".to_owned()
}

fn vhost(name: &str) -> String {
    format!("rust.{name}")
}

async fn connected(url: &str, options: RabbitOptions) -> MessageBroker {
    let broker: MessageBroker = MessageBroker::rabbitmq(url, options);
    broker.connect().await.expect("connect");
    broker
}

fn push(received: &Received, value: Value) {
    received.lock().expect("lock").push(value);
}

fn len(received: &Received) -> usize {
    received.lock().expect("lock").len()
}

fn payload(message: &Value) -> Payload {
    if let Some(encoded) = message.get("bytes_b64").and_then(Value::as_str) {
        assert_eq!(encoded, RAW_BYTES_B64, "the one bytes case");
        return Payload::Bytes(RAW_BYTES.to_vec());
    }
    if let Some(model) = message.get("model") {
        let order: Order = serde_json::from_value(model.clone()).expect("an order");
        return Payload::json(&order).expect("serializes");
    }
    match message {
        Value::String(text) => Payload::Text(text.clone()),
        other => Payload::Json(other.clone()),
    }
}

fn publish_options(case: &Value) -> PublishOptions {
    let text = |key: &str| case.get(key).and_then(Value::as_str).map(str::to_owned);
    PublishOptions {
        message_id: text("message_id"),
        headers: case.get("headers").and_then(Value::as_object).cloned(),
        correlation_id: text("correlation_id"),
        persist: case.get("persist").and_then(Value::as_bool),
        priority: case
            .get("priority")
            .and_then(Value::as_u64)
            .map(|priority| u8::try_from(priority).expect("a priority")),
        reply_to: text("reply_to"),
        content_type: text("content_type"),
        content_encoding: text("content_encoding"),
        message_type: text("message_type"),
        expiration: case
            .get("expiration")
            .and_then(Value::as_u64)
            .map(Duration::from_secs),
        ..PublishOptions::default()
    }
}

async fn publish_case(broker: &MessageBroker, vhost: &str, case: &Value) -> Vec<Value> {
    let name: &str = case["name"].as_str().expect("name");
    let queue: String = format!("publish.{name}");
    declare_queue(vhost, &queue).await;
    let mut options: PublishOptions = publish_options(case);
    let mut channel: tempest_rust_sdk::queue::Channel = queue.as_str().into();
    if let Some(exchange) = case.get("exchange") {
        let routing: &str = case
            .get("channel")
            .and_then(Value::as_str)
            .unwrap_or("billing");
        let exchange_name: String = match exchange {
            Value::String(name) => {
                options.exchange = Some(PublishExchange::from(name.as_str()));
                name.clone()
            }
            spec => {
                let mut exchange: ExchangeSpec =
                    ExchangeSpec::new(spec["name"].as_str().expect("name"));
                exchange.kind = ExchangeKindEnum::from_value(spec["kind"].as_str().expect("kind"))
                    .expect("known kind");
                rabbitmq_support::api(
                    reqwest::Method::PUT,
                    &format!(
                        "/exchanges/{}/{}",
                        rabbitmq_support::segment(vhost),
                        rabbitmq_support::segment(&exchange.name)
                    ),
                    Some(&json!({"type": exchange.kind.value(), "durable": exchange.durable})),
                )
                .await;
                let name: String = exchange.name.clone();
                options.exchange = Some(exchange.into());
                name
            }
        };
        bind(vhost, &queue, &exchange_name, routing).await;
        if let Some(routing) = case.get("channel").and_then(Value::as_str) {
            channel = routing.into();
        }
        if let Some(consumer) = case.get("channel_spec").and_then(Value::as_str) {
            channel = QueueSpec::consumer(
                consumer,
                "order.paid",
                ExchangeSpec::new("events"),
                None,
                QueueTypeEnum::Classic,
            )
            .into();
            bind(vhost, &queue, "events", "order.paid").await;
        }
    }
    let message: Payload = payload(&case["message"]);
    let publish = broker.publish(channel, message, options);
    if let Some(request_id) = case.get("request_id").and_then(Value::as_str) {
        with_request_id(request_id.to_owned(), publish)
            .await
            .expect("published");
    } else if case.get("trace").and_then(Value::as_bool) == Some(true) {
        traced(publish).await.expect("published");
    } else {
        publish.await.expect("published");
    }
    until(&format!("the message in {queue}"), || {
        let queue: String = queue.clone();
        async move { depth(vhost, &queue).await >= 1 }
    })
    .await;
    take(vhost, &queue, 100).await
}

#[cfg(feature = "otel")]
async fn traced<F: Future>(future: F) -> F::Output {
    use opentelemetry::Context;
    use opentelemetry::context::FutureExt as _;
    use opentelemetry::trace::{
        SpanContext, SpanId, TraceContextExt as _, TraceFlags, TraceId, TraceState,
    };

    let span: SpanContext = SpanContext::new(
        TraceId::from_hex("4bf92f3577b34da6a3ce929d0e0e4736").expect("trace id"),
        SpanId::from_hex("00f067aa0ba902b7").expect("span id"),
        TraceFlags::SAMPLED,
        false,
        TraceState::default(),
    );
    future
        .with_context(Context::new().with_remote_span_context(span))
        .await
}

#[cfg(not(feature = "otel"))]
async fn traced<F: Future>(future: F) -> F::Output {
    future.await
}

#[tokio::test]
async fn published_messages_match_python() {
    let cases: &Vec<Value> = FIXTURE["publish"].as_array().expect("cases");
    assert_eq!(cases.len(), 15);
    let vhost: String = vhost("publish");
    let url: String = create_vhost(&vhost).await;
    let broker: MessageBroker = connected(&url, RabbitOptions::default()).await;
    for recorded in cases {
        let case: &Value = &recorded["case"];
        if case["name"] == "trace" && !cfg!(feature = "otel") {
            continue;
        }
        let got: Vec<Value> = publish_case(&broker, &vhost, case).await;
        let expected: Vec<Value> = recorded["messages"]
            .as_array()
            .expect("messages")
            .iter()
            .cloned()
            .map(with_rust_app_id)
            .collect();
        assert_eq!(got, expected, "{case}");
    }
    broker.disconnect().await;
    drop_vhost(&vhost).await;
}

#[tokio::test]
async fn publishing_before_connect_is_refused() {
    let broker: MessageBroker =
        MessageBroker::rabbitmq("amqp://127.0.0.1:1", RabbitOptions::default());
    let error = broker
        .publish("orders", "x", PublishOptions::default())
        .await
        .expect_err("refused");
    assert_eq!(
        error.to_string(),
        "MessageBroker.connect() must be called before publishing."
    );
    assert!(!broker.is_connected());
}

async fn noop(_: Value) -> Result<(), BoxError> {
    Ok(())
}

fn retry_topology() -> RetryTopology {
    retry_queues(
        "orders",
        Some(ConsumerRetryPolicy::new(3, 200).expect("valid")),
        RetryQueuesOptions {
            retry_exchange: "rx".to_owned(),
            main_exchange: "mx".to_owned(),
            dead_exchange: "dx".to_owned(),
            queue_type: QueueTypeEnum::Classic,
        },
    )
}

fn setup(broker: &MessageBroker, scenario: &str) {
    let events: ExchangeSpec = ExchangeSpec::new("events");
    let on = |spec: tempest_rust_sdk::queue::Channel| {
        broker
            .on(spec, ConsumerOptions::default(), noop)
            .expect("subscribed");
    };
    match scenario {
        "bare" => on("bare.q".into()),
        "full" => on(QueueSpec::new(
            "full.q",
            QueueSpecOptions {
                dead_letter: Some(
                    DeadLetterSpec::new(
                        "dlx",
                        Some("full.dead".to_owned()),
                        Some("full.dlq".to_owned()),
                    )
                    .expect("valid"),
                ),
                message_ttl_ms: Some(30_000),
                max_priority: Some(10),
                max_length: Some(1000),
                ..QueueSpecOptions::default()
            },
        )
        .expect("valid")
        .into()),
        "fanout" | "fanout_undeclared" => {
            on(QueueSpec::consumer(
                "gamification",
                "task.completed",
                events,
                Some("dlx"),
                QueueTypeEnum::Classic,
            )
            .into());
            let mut fan: ExchangeSpec = ExchangeSpec::new("events.fan");
            fan.kind = ExchangeKindEnum::Fanout;
            fan.durable = false;
            on(
                QueueSpec::consumer("rules", "task.created", fan, None, QueueTypeEnum::Quorum)
                    .into(),
            );
            on(QueueSpec::new(
                "plain.dl",
                QueueSpecOptions {
                    dead_letter: Some(DeadLetterSpec::new("dlx2", None, None).expect("valid")),
                    ..QueueSpecOptions::default()
                },
            )
            .expect("valid")
            .into());
        }
        "retry" => on(retry_topology().main.into()),
        other => panic!("unknown scenario {other}"),
    }
}

#[tokio::test]
async fn declared_topology_matches_python() {
    let scenarios: &Vec<Value> = FIXTURE["topology"].as_array().expect("scenarios");
    assert_eq!(scenarios.len(), 5);
    for scenario in scenarios {
        let name: &str = scenario["name"].as_str().expect("name");
        let declare: bool = !scenario["declared"].is_null();
        let vhost: String = vhost(&format!("topology.{name}"));
        let url: String = create_vhost(&vhost).await;
        let broker: MessageBroker = MessageBroker::rabbitmq(
            url,
            RabbitOptions {
                declare_topology: declare,
                prefetch: None,
            },
        );
        setup(&broker, name);
        broker.connect().await.expect("connect");
        if name == "retry" {
            broker
                .declare_retry_topology(&retry_topology())
                .await
                .expect("declared");
        }
        let declared: Value = if declare {
            json!(broker.declare_topology().await.expect("declared"))
        } else {
            Value::Null
        };
        broker.disconnect().await;
        assert_eq!(declared, scenario["declared"], "{name}");
        assert_eq!(broker_state(&vhost).await, scenario["broker"], "{name}");
        drop_vhost(&vhost).await;
    }
}

fn consume_spec(kind: &str) -> QueueSpec {
    QueueSpec::new(
        format!("consume.{kind}"),
        QueueSpecOptions {
            dead_letter: Some(
                DeadLetterSpec::new(
                    "dlx",
                    Some(kind.to_owned()),
                    Some(format!("consume.{kind}.dlq")),
                )
                .expect("valid"),
            ),
            ..QueueSpecOptions::default()
        },
    )
    .expect("valid")
}

#[tokio::test]
async fn consumed_messages_decode_as_python() {
    let cases: &Vec<Value> = FIXTURE["consume"].as_array().expect("cases");
    assert_eq!(cases.len(), 9);
    let vhost: String = vhost("consume");
    let url: String = create_vhost(&vhost).await;
    let received: HashMap<&str, Received> = ["dict", "str", "model"]
        .into_iter()
        .map(|kind| (kind, Received::default()))
        .collect();
    let broker: MessageBroker = MessageBroker::rabbitmq(url, RabbitOptions::default());
    let sink: Received = Arc::clone(&received["dict"]);
    broker
        .on(
            consume_spec("dict"),
            ConsumerOptions::default(),
            move |message: Map<String, Value>| {
                push(&sink, Value::Object(message));
                async { Ok(()) }
            },
        )
        .expect("subscribed");
    let sink: Received = Arc::clone(&received["str"]);
    broker
        .on(
            consume_spec("str"),
            ConsumerOptions::default(),
            move |message: String| {
                push(&sink, Value::String(message));
                async { Ok(()) }
            },
        )
        .expect("subscribed");
    let sink: Received = Arc::clone(&received["model"]);
    broker
        .on(
            consume_spec("model"),
            ConsumerOptions::default(),
            move |message: Order| {
                push(&sink, serde_json::to_value(&message).expect("serializes"));
                async { Ok(()) }
            },
        )
        .expect("subscribed");
    broker.connect().await.expect("connect");
    for case in cases {
        let kind: &str = case["handler"].as_str().expect("handler");
        let value: &Value = &case["value"];
        let message: Payload = match case["encoding"].as_str().expect("encoding") {
            "bytes" | "bytes_json" => {
                Payload::Bytes(value.as_str().expect("text").as_bytes().to_vec())
            }
            "text" => Payload::Text(value.as_str().expect("text").to_owned()),
            _ => Payload::Json(value.clone()),
        };
        let before: usize = len(&received[kind]);
        broker
            .publish(
                format!("consume.{kind}"),
                message,
                PublishOptions::default(),
            )
            .await
            .expect("published");
        let dlq: String = format!("consume.{kind}.dlq");
        until(&format!("{kind} handling {case}"), || {
            let handled: bool = len(&received[kind]) > before;
            let (vhost, dlq) = (vhost.clone(), dlq.clone());
            async move { handled || depth(&vhost, &dlq).await > 0 }
        })
        .await;
        let got: Value = received[kind]
            .lock()
            .expect("lock")
            .get(before)
            .cloned()
            .unwrap_or(Value::Null);
        let dead: Vec<Value> = take(&vhost, &dlq, 100)
            .await
            .into_iter()
            .map(|message| message["payload"].clone())
            .collect();
        assert_eq!(got, case["received"], "{case}");
        assert_eq!(json!(dead), case["dead"], "{case}");
    }
    broker.disconnect().await;
    drop_vhost(&vhost).await;
}

#[tokio::test]
async fn deduplication_runs_each_message_id_once_as_python() {
    let vhost: String = vhost("dedup");
    let url: String = create_vhost(&vhost).await;
    let ran: Received = Received::default();
    let broker: MessageBroker = MessageBroker::rabbitmq(url, RabbitOptions::default());
    broker.deduplicate(Arc::new(MemoryDedupStore::default()), None);
    let sink: Received = Arc::clone(&ran);
    broker
        .on(
            "dedup.q",
            ConsumerOptions::default(),
            move |message: String| {
                push(&sink, Value::String(message));
                async { Ok(()) }
            },
        )
        .expect("subscribed");
    broker.connect().await.expect("connect");
    for (text, message_id) in [
        ("first", "dup"),
        ("second", "dup"),
        ("other", "solo"),
        ("third", "dup"),
        ("last", "end"),
    ] {
        broker
            .publish(
                "dedup.q",
                text,
                PublishOptions {
                    message_id: Some(message_id.to_owned()),
                    ..PublishOptions::default()
                },
            )
            .await
            .expect("published");
    }
    until("the last message", || {
        let done: bool = ran.lock().expect("lock").contains(&json!("last"));
        async move { done }
    })
    .await;
    broker.disconnect().await;
    assert_eq!(json!({"ran": *ran.lock().expect("lock")}), FIXTURE["dedup"]);
    drop_vhost(&vhost).await;
}

fn letter_json(letter: &DeadLetter) -> Value {
    json!({
        "task_name": letter.task_name,
        "task_id": letter.task_id,
        "retries": letter.retries,
        "args": letter.args,
        "body": letter.kwargs["body"],
        "exception": letter.exception.to_string(),
    })
}

#[tokio::test]
async fn a_failed_message_is_dead_lettered_as_python() {
    let vhost: String = vhost("dead_letter");
    let url: String = create_vhost(&vhost).await;
    let sunk: Received = Received::default();
    let broker: MessageBroker = MessageBroker::rabbitmq(url, RabbitOptions::default());
    let sink_log: Received = Arc::clone(&sunk);
    broker.dead_letter(
        move |letter: DeadLetter| {
            push(&sink_log, letter_json(&letter));
            async { Ok(()) }
        },
        Some(1),
    );
    let spec: QueueSpec = QueueSpec::consumer(
        "billing",
        "order.paid",
        ExchangeSpec::new("events"),
        Some("dlx"),
        QueueTypeEnum::Classic,
    );
    broker
        .on(
            spec.clone(),
            ConsumerOptions::default(),
            |message: String| async move {
                Err::<(), BoxError>(format!("cannot bill {message}").into())
            },
        )
        .expect("subscribed");
    broker.connect().await.expect("connect");
    broker
        .publish(
            spec,
            "o-1",
            PublishOptions {
                exchange: Some(ExchangeSpec::new("events").into()),
                message_id: Some("m-1".to_owned()),
                ..PublishOptions::default()
            },
        )
        .await
        .expect("published");
    until("the dead-lettered message", || {
        let vhost: String = vhost.clone();
        async move { depth(&vhost, "billing.order.paid.dlq").await == 1 }
    })
    .await;
    let dead: Vec<Value> = take(&vhost, "billing.order.paid.dlq", 100).await;
    broker.disconnect().await;
    let expected: &Value = &FIXTURE["dead_letter"];
    assert_eq!(json!(*sunk.lock().expect("lock")), expected["sunk"]);
    let recorded: Vec<Value> = expected["dead"]
        .as_array()
        .expect("dead")
        .iter()
        .cloned()
        .map(with_rust_app_id)
        .collect();
    assert_eq!(dead, recorded);
    drop_vhost(&vhost).await;
}

struct Record {
    deliveries: Received,
}

impl ConsumeMiddleware for Record {
    fn consume<'a>(
        &'a self,
        message: &'a QueueMessage,
        next: Next<'a>,
    ) -> BoxFuture<'a, ConsumeResult> {
        let headers: Map<String, Value> = message
            .headers
            .iter()
            .filter(|(key, _)| key.starts_with("x-"))
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect();
        push(
            &self.deliveries,
            json!({
                "attempt": delivery_attempt(&message.headers),
                "headers": normalize(Value::Object(headers)),
            }),
        );
        next.run(message)
    }
}

#[tokio::test]
async fn the_retry_budget_matches_python_then_dead_letters_once() {
    let vhost: String = vhost("retry");
    let url: String = create_vhost(&vhost).await;
    let deliveries: Received = Received::default();
    let sunk: Received = Received::default();
    let topology: RetryTopology = retry_topology();
    let broker: MessageBroker = MessageBroker::rabbitmq(url, RabbitOptions::default());
    let sink_log: Received = Arc::clone(&sunk);
    let seen: Received = Arc::clone(&deliveries);
    broker.dead_letter(
        move |letter: DeadLetter| {
            push(
                &sink_log,
                json!({
                    "task_name": letter.task_name,
                    "retries": letter.retries,
                    "at_delivery": len(&seen),
                }),
            );
            async { Ok(()) }
        },
        Some(3),
    );
    broker.add_middleware(Arc::new(Record {
        deliveries: Arc::clone(&deliveries),
    }));
    broker
        .on(
            topology.main.clone(),
            ConsumerOptions::default(),
            |_: String| async { Err::<(), BoxError>("boom".into()) },
        )
        .expect("subscribed");
    broker.connect().await.expect("connect");
    broker
        .declare_retry_topology(&topology)
        .await
        .expect("declared");
    broker
        .publish(
            "orders",
            "o-1",
            PublishOptions {
                exchange: Some("mx".into()),
                ..PublishOptions::default()
            },
        )
        .await
        .expect("published");
    until("the message in the dead queue", || {
        let vhost: String = vhost.clone();
        async move { depth(&vhost, "orders.dead").await == 1 }
    })
    .await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    let dead: Vec<Value> = take(&vhost, "orders.dead", 100).await;
    broker.disconnect().await;
    let expected: &Value = &FIXTURE["retry"];
    let recorded: &Vec<Value> = expected["deliveries"].as_array().expect("deliveries");
    assert_eq!(
        *deliveries.lock().expect("lock"),
        recorded[..3],
        "the first three deliveries are Python's; there is no fourth (D11)"
    );
    assert_eq!(
        *sunk.lock().expect("lock"),
        expected["sunk"].as_array().expect("sunk")[..1],
        "the sink runs once, at the third delivery (D11: Python runs it on every later one)"
    );
    assert_eq!(dead.len(), 1);
    assert_eq!(dead[0]["payload"], "o-1");
    assert_eq!(dead[0]["exchange"], "dx");
    assert_eq!(dead[0]["routing_key"], "orders");
    drop_vhost(&vhost).await;
}

fn dead_letter_properties(index: usize) -> Value {
    json!({
        "message_id": format!("id-{index}"),
        "correlation_id": format!("corr-{index}"),
        "content_type": "text/plain",
        "content_encoding": "utf-8",
        "priority": 3,
        "timestamp": 1_700_000_000 + index,
        "type": "order.paid",
        "reply_to": "replies",
        "expiration": "600000",
        "app_id": "billing",
        "user_id": rabbitmq_support::env("TEMPEST_TEST_RABBITMQ_USER"),
        "delivery_mode": 1,
        "headers": {
            "x-death": [{"count": 2, "reason": "rejected", "queue": "origin", "exchange": "", "routing-keys": ["origin"]}],
            "x-first-death-queue": "origin",
            "x-first-death-reason": "rejected",
            "x-first-death-exchange": "",
            "x-last-death-queue": "origin",
            "x-last-death-reason": "rejected",
            "x-last-death-exchange": "",
            "x-request-id": format!("req-{index}"),
            "message_id": format!("id-{index}"),
        },
    })
}

#[tokio::test]
async fn replaying_dead_letters_matches_python() {
    let vhost: String = vhost("replay");
    let url: String = create_vhost(&vhost).await;
    for queue in ["origin", "origin.dlq"] {
        declare_queue(&vhost, queue).await;
    }
    for index in 0..3 {
        publish_raw(
            &vhost,
            "origin.dlq",
            &format!("m-{index}"),
            dead_letter_properties(index),
        )
        .await;
    }
    let broker: MessageBroker = connected(&url, RabbitOptions::default()).await;
    let into = || ReplayOptions {
        into: Some("origin".to_owned()),
        ..ReplayOptions::default()
    };
    let first: u64 = broker
        .replay_dead_letters("origin.dlq", ReplayOptions { limit: 2, ..into() })
        .await
        .expect("replayed");
    let moved: Vec<Value> = take(&vhost, "origin", 100).await;
    let left: Vec<Value> = take(&vhost, "origin.dlq", 100).await;
    for message in &left {
        publish_raw(
            &vhost,
            "origin.dlq",
            message["payload"].as_str().expect("payload"),
            json!({}),
        )
        .await;
    }
    let second: u64 = broker
        .replay_dead_letters("origin.dlq", into())
        .await
        .expect("replayed");
    let third: u64 = broker
        .replay_dead_letters("origin.dlq", into())
        .await
        .expect("replayed");
    let moved_after: Vec<Value> = take(&vhost, "origin", 100).await;
    broker.disconnect().await;
    let expected: &Value = &FIXTURE["replay"];
    let rust = |key: &str| -> Value {
        Value::Array(
            expected[key]
                .as_array()
                .expect("messages")
                .iter()
                .cloned()
                .map(with_rust_app_id)
                .collect(),
        )
    };
    assert_eq!(
        json!([first, second, third]),
        json!([expected["first"], expected["second"], expected["third"]])
    );
    assert_eq!(json!(moved), rust("moved"));
    assert_eq!(json!(left), expected["left"]);
    assert_eq!(json!(moved_after), rust("moved_after"));
    drop_vhost(&vhost).await;
}

#[tokio::test]
async fn health_follows_the_connection() {
    let vhost: String = vhost("health");
    let url: String = create_vhost(&vhost).await;
    let broker: MessageBroker = MessageBroker::rabbitmq(url, RabbitOptions::default());
    assert!(!broker.health_check().await);
    broker.connect().await.expect("connect");
    assert!(broker.is_connected());
    assert!(broker.health_check().await);
    broker.disconnect().await;
    assert!(!broker.is_connected());
    assert!(!broker.health_check().await);
    drop_vhost(&vhost).await;
}

#[tokio::test]
async fn declaring_before_connect_is_a_runtime_error() {
    let broker: MessageBroker =
        MessageBroker::rabbitmq("amqp://127.0.0.1:1", RabbitOptions::default());
    for error in [
        broker
            .declare_topology()
            .await
            .map(|_| ())
            .expect_err("refused"),
        broker
            .declare_retry_topology(&retry_topology())
            .await
            .expect_err("refused"),
    ] {
        assert!(
            matches!(&error, tempest_rust_sdk::queue::QueueError::Runtime(message)
                if message == "MessageBroker.connect() must be called before declaring."),
            "{error:?}"
        );
    }
}
