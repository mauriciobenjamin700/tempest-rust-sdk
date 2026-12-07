//! Contract tests: `SseBroker` over the `AsyncRedisManager` puts on Redis
//! the envelopes Python's `SSEBroker(redis=...)` publishes, and two brokers
//! on one Redis deliver to each other.
//!
//! Runs against the disposable Redis of `make test` (D27). Pub/sub ignores
//! the database number, so each test uses its own channel prefix (the
//! envelope one uses the fixture's `app`, which travels inside it).

#![cfg(all(feature = "sse", feature = "cache"))]

mod redis_support;

use std::sync::Arc;
use std::time::Duration;

use futures_util::StreamExt;
use redis_support::redis_url;
use serde_json::Value;
use tempest_rust_sdk::cache::AsyncRedisManager;
use tempest_rust_sdk::cache::redis;
use tempest_rust_sdk::sse::{
    EventStream, PublishOptions, SseBroker, SseBrokerOptions, SseData, SsePubSub,
};

const FIXTURES: &str = include_str!("fixtures/sse.json");

fn text(value: &Value) -> Option<String> {
    value.as_str().map(ToOwned::to_owned)
}

async fn connected() -> AsyncRedisManager {
    let manager: AsyncRedisManager = AsyncRedisManager::new(redis_url(0));
    manager.connect().await.expect("Redis is up");
    manager
}

fn broker(manager: &AsyncRedisManager, prefix: &str) -> SseBroker {
    SseBroker::new(SseBrokerOptions {
        pubsub: Some(Arc::new(manager.clone()) as Arc<dyn SsePubSub>),
        channel_prefix: prefix.to_owned(),
        heartbeat_seconds: None,
        ..SseBrokerOptions::default()
    })
}

#[tokio::test]
async fn the_envelope_on_redis_is_the_python_json() {
    let fixtures: Value = serde_json::from_str(FIXTURES).expect("fixture is valid JSON");
    let cases: &Vec<Value> = fixtures["broker"]["envelopes"]
        .as_array()
        .expect("envelopes");
    let manager: AsyncRedisManager = connected().await;
    let mut listener: redis::aio::PubSub = redis::Client::open(redis_url(0))
        .expect("valid URL")
        .get_async_pubsub()
        .await
        .expect("pub/sub connection");
    listener.psubscribe("app:*").await.expect("PSUBSCRIBE");
    let publisher: SseBroker = broker(&manager, "app");
    for case in cases {
        let input: &Value = &case["input"];
        let data: SseData = match input.get("data") {
            None => SseData::default(),
            Some(Value::String(value)) => SseData::Text(value.clone()),
            Some(value) => SseData::Json(value.clone()),
        };
        let options: PublishOptions = PublishOptions {
            event: input.get("event").and_then(text),
            id: input.get("id").and_then(text),
            retry: input.get("retry").and_then(Value::as_i64),
        };
        publisher
            .publish("room", data, options)
            .await
            .expect("publish");
    }
    let mut messages = listener.on_message();
    let mut received: Vec<(String, String)> = Vec::new();
    for _ in cases {
        let message: redis::Msg = tokio::time::timeout(Duration::from_secs(5), messages.next())
            .await
            .expect("message in time")
            .expect("stream open");
        received.push((
            message.get_channel_name().to_owned(),
            String::from_utf8(message.get_payload_bytes().to_vec()).expect("utf-8"),
        ));
    }
    let expected: Vec<(String, String)> = cases
        .iter()
        .map(|case| {
            (
                "app:room".to_owned(),
                case["envelope"].as_str().expect("envelope").to_owned(),
            )
        })
        .collect();
    assert_eq!(received, expected);
}

#[tokio::test]
async fn two_brokers_on_one_redis_reach_each_other() {
    let manager: AsyncRedisManager = connected().await;
    let first: SseBroker = broker(&manager, "fanout-test");
    let second: SseBroker = broker(&manager, "fanout-test");
    let stream: EventStream = second.register("room").expect("room");
    let probe: EventStream = second.register("probe").expect("probe");
    let running = tokio::spawn({
        let second: SseBroker = second.clone();
        async move { second.run().await }
    });
    let mut subscribed: bool = false;
    for _ in 0..50 {
        first
            .publish("probe", "ready?", PublishOptions::default())
            .await
            .expect("publish");
        if tokio::time::timeout(Duration::from_millis(100), probe.next_frame())
            .await
            .is_ok()
        {
            subscribed = true;
            break;
        }
    }
    assert!(subscribed, "the second broker never received from Redis");
    first
        .publish("room", "hello", PublishOptions::default())
        .await
        .expect("publish");
    first
        .broadcast("all", PublishOptions::default())
        .await
        .expect("broadcast");
    let mut frames: Vec<String> = Vec::new();
    for _ in 0..2 {
        let frame = tokio::time::timeout(Duration::from_secs(5), stream.next_frame())
            .await
            .expect("frame in time")
            .expect("frame");
        frames.push(String::from_utf8(frame.to_vec()).expect("utf-8"));
    }
    assert_eq!(frames, vec!["data: hello\n\n", "data: all\n\n"]);
    assert_eq!(
        tokio::time::timeout(Duration::from_millis(100), stream.next_frame())
            .await
            .ok(),
        None,
        "only the two frames reach the room"
    );
    second.aclose();
    running.await.expect("joined").expect("run");
}

#[tokio::test]
async fn publish_before_connect_is_a_pubsub_error() {
    let manager: AsyncRedisManager = AsyncRedisManager::new(redis_url(0));
    let error = broker(&manager, "offline-test")
        .publish("room", "hello", PublishOptions::default())
        .await
        .expect_err("not connected");
    assert!(error.to_string().starts_with("pub/sub failed"), "{error}");
}
