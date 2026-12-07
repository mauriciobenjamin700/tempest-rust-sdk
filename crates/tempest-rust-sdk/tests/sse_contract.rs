//! Contract tests: the SSE frames, `EventStream`, `sse_response` and
//! `SseBroker` behave as Python's `tempest_fastapi_sdk.sse`.
//!
//! `tests/fixtures/sse.json` is recorded by `scripts/python_sse_fixtures.py`:
//! the wire bytes of every `ServerSentEvent`, the frames each `EventStream`
//! scenario yields, the responses a FastAPI app serves, and the broker's
//! fan-out, envelope and pub/sub decoding.

#![cfg(feature = "sse")]

use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{HeaderMap, HeaderValue, Request, StatusCode};
use axum::response::Response;
use axum::routing::get;
use serde_json::{Map, Value, json};
use tempest_rust_sdk::core::{BoxError, BoxFuture};
use tempest_rust_sdk::sse::{
    BROADCAST_CHANNEL, EventStream, EventStreamOptions, HeartbeatEvent, MemoryPubSub,
    OverflowPolicy, PubSubMessage, PublishOptions, ServerSentEvent, SseBroker, SseBrokerError,
    SseBrokerOptions, SseData, SseDispatchError, SsePubSub, SseResponseOptions, sse_response,
};
use tokio::sync::mpsc;
use tower::ServiceExt;

const FIXTURES: &str = include_str!("fixtures/sse.json");

fn fixtures() -> Value {
    serde_json::from_str(FIXTURES).expect("fixture is valid JSON")
}

fn text(value: &Value) -> Option<String> {
    value.as_str().map(ToOwned::to_owned)
}

fn event_from(input: &Value) -> ServerSentEvent {
    let data: SseData = match input.get("data") {
        None => SseData::default(),
        Some(Value::String(value)) => SseData::Text(value.clone()),
        Some(value) => SseData::Json(value.clone()),
    };
    ServerSentEvent {
        data,
        event: input.get("event").and_then(text),
        id: input.get("id").and_then(text),
        retry: input.get("retry").and_then(Value::as_i64),
        comment: input.get("comment").and_then(text),
    }
}

fn publish_options(input: &Value) -> PublishOptions {
    PublishOptions {
        event: input.get("event").and_then(text),
        id: input.get("id").and_then(text),
        retry: input.get("retry").and_then(Value::as_i64),
    }
}

fn data_from(input: &Value) -> SseData {
    event_from(input).data
}

#[test]
fn every_frame_encodes_as_python() {
    let fixtures: Value = fixtures();
    let mut failures: Vec<String> = Vec::new();
    for case in fixtures["encode"].as_array().expect("encode") {
        let encoded: String = event_from(&case["input"]).encode();
        if Value::String(encoded.clone()) != case["encoded"] {
            failures.push(format!(
                "{}\n  rust:   {encoded:?}\n  python: {}",
                case["input"], case["encoded"]
            ));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn a_line_break_cannot_inject_a_field() {
    let fixtures: Value = fixtures();
    let rust: Vec<String> = fixtures["injection"]
        .as_array()
        .expect("injection")
        .iter()
        .map(|case| event_from(&case["input"]).encode())
        .collect();
    assert_eq!(
        rust,
        vec![
            "event: adata: injected\ndata: \n\n",
            "id: 1event: evil\n\n",
            ": line one\n: line two\n\n",
        ]
    );
    let python: Vec<&str> = fixtures["injection"]
        .as_array()
        .expect("injection")
        .iter()
        .map(|case| case["encoded"].as_str().expect("encoded"))
        .collect();
    assert_eq!(
        python,
        vec![
            "event: a\ndata: injected\ndata: \n\n",
            "id: 1\r\nevent: evil\n\n",
            ": line one\nline two\n\n",
        ]
    );
}

fn stream_options(options: &Value) -> EventStreamOptions {
    EventStreamOptions {
        heartbeat_seconds: None,
        heartbeat_event: None,
        max_queue: options
            .get("max_queue")
            .and_then(Value::as_u64)
            .map_or(1000, |bound| usize::try_from(bound).expect("usize")),
        overflow: match options.get("overflow").and_then(Value::as_str) {
            None | Some("drop_oldest") => OverflowPolicy::DropOldest,
            Some("drop_newest") => OverflowPolicy::DropNewest,
            Some("block") => OverflowPolicy::Block,
            Some(other) => panic!("unknown policy {other}"),
        },
    }
}

async fn drain(stream: &EventStream) -> Vec<String> {
    let mut frames: Vec<String> = Vec::new();
    while let Some(frame) = stream.next_frame().await {
        frames.push(String::from_utf8(frame.to_vec()).expect("utf-8"));
    }
    frames
}

#[tokio::test(start_paused = true)]
async fn every_stream_scenario_yields_the_python_frames() {
    let fixtures: Value = fixtures();
    for scenario in fixtures["streams"].as_array().expect("streams") {
        let name: &str = scenario["name"].as_str().expect("name");
        let options: &Value = &scenario["options"];
        let (frames, dropped): (Vec<String>, Option<u64>) =
            if let Some(beats) = scenario.get("beats") {
                let counter: Arc<Mutex<u64>> = Arc::new(Mutex::new(0));
                let heartbeat_event: Option<HeartbeatEvent> = if options.get("callable").is_some() {
                    let counter: Arc<Mutex<u64>> = Arc::clone(&counter);
                    Some(HeartbeatEvent::Build(Arc::new(move || {
                        let mut count = counter.lock().expect("lock");
                        *count += 1;
                        ServerSentEvent {
                            event: Some("beat".to_owned()),
                            ..ServerSentEvent::new(json!({"n": *count}))
                        }
                    })))
                } else {
                    options
                        .get("heartbeat_event")
                        .map(|fields| HeartbeatEvent::Fixed(event_from(fields)))
                };
                let stream: EventStream = EventStream::new(EventStreamOptions {
                    heartbeat_seconds: Some(0.005),
                    heartbeat_event,
                    ..EventStreamOptions::default()
                });
                let mut frames: Vec<String> = Vec::new();
                for _ in 0..beats.as_u64().expect("beats") {
                    let frame = stream.next_frame().await.expect("heartbeat");
                    frames.push(String::from_utf8(frame.to_vec()).expect("utf-8"));
                }
                stream.publish("after", PublishOptions::default()).await;
                stream.close().await;
                frames.extend(drain(&stream).await);
                (frames, None)
            } else if name == "block_full" {
                let stream: EventStream = EventStream::new(stream_options(options));
                stream.publish("b0", PublishOptions::default()).await;
                stream.publish("b1", PublishOptions::default()).await;
                let blocked: bool = tokio::time::timeout(
                    Duration::from_millis(50),
                    stream.publish("b2", PublishOptions::default()),
                )
                .await
                .is_err();
                assert_eq!(Value::Bool(blocked), scenario["blocked"], "{name}");
                stream.close().await;
                let frames: Vec<String> = drain(&stream).await;
                (frames, Some(stream.dropped_events()))
            } else {
                let stream: EventStream = EventStream::new(stream_options(options));
                for fields in scenario["events"].as_array().expect("events") {
                    stream
                        .publish(data_from(fields), publish_options(fields))
                        .await;
                }
                stream.close().await;
                let frames: Vec<String> = drain(&stream).await;
                (frames, Some(stream.dropped_events()))
            };
        assert_eq!(json!(frames), scenario["frames"], "{name}");
        if let Some(dropped) = dropped {
            assert_eq!(json!(dropped), scenario["dropped_events"], "{name}");
        }
    }
}

#[tokio::test]
async fn close_gets_in_even_when_a_blocking_queue_is_full() {
    let stream: EventStream = EventStream::new(EventStreamOptions {
        heartbeat_seconds: None,
        max_queue: 1,
        overflow: OverflowPolicy::Block,
        ..EventStreamOptions::default()
    });
    stream.publish("only", PublishOptions::default()).await;
    tokio::time::timeout(Duration::from_millis(50), stream.close())
        .await
        .expect("close does not wait for the consumer");
    assert_eq!(drain(&stream).await, vec!["data: only\n\n"]);
}

fn sse_app(log: Arc<Mutex<Vec<String>>>) -> Router {
    let events_log: Arc<Mutex<Vec<String>>> = Arc::clone(&log);
    Router::new()
        .route(
            "/events",
            get(move || {
                let log: Arc<Mutex<Vec<String>>> = Arc::clone(&events_log);
                async move {
                    let stream: EventStream = EventStream::new(EventStreamOptions {
                        heartbeat_seconds: None,
                        ..EventStreamOptions::default()
                    });
                    stream
                        .publish(
                            json!({"hello": "world"}),
                            PublishOptions {
                                event: Some("greeting".to_owned()),
                                id: Some("1".to_owned()),
                                retry: None,
                            },
                        )
                        .await;
                    stream.publish("bye", PublishOptions::default()).await;
                    stream.close().await;
                    stream.response(SseResponseOptions {
                        on_disconnect: Some(Box::new(move || {
                            log.lock().expect("lock").push("events".to_owned());
                        })),
                        ..SseResponseOptions::default()
                    })
                }
            }),
        )
        .route(
            "/custom",
            get(|| async {
                let stream: EventStream = EventStream::new(EventStreamOptions {
                    heartbeat_seconds: None,
                    ..EventStreamOptions::default()
                });
                stream.publish("x", PublishOptions::default()).await;
                stream.close().await;
                let mut headers: HeaderMap = HeaderMap::new();
                headers.insert("x-extra", HeaderValue::from_static("1"));
                headers.insert("cache-control", HeaderValue::from_static("max-age=5"));
                headers.insert("x-accel-buffering", HeaderValue::from_static("yes"));
                sse_response(
                    stream.body(),
                    SseResponseOptions {
                        status_code: StatusCode::CREATED,
                        headers,
                        on_disconnect: None,
                    },
                )
            }),
        )
        .route(
            "/lowercase",
            get(|| async {
                let stream: EventStream = EventStream::new(EventStreamOptions::default());
                stream.close().await;
                let mut headers: HeaderMap = HeaderMap::new();
                headers.insert("cache-control", HeaderValue::from_static("max-age=5"));
                sse_response(
                    stream.body(),
                    SseResponseOptions {
                        headers,
                        ..SseResponseOptions::default()
                    },
                )
            }),
        )
        .route(
            "/async-disconnect",
            get(move || {
                let log: Arc<Mutex<Vec<String>>> = Arc::clone(&log);
                async move {
                    let stream: EventStream = EventStream::new(EventStreamOptions::default());
                    stream.publish("only", PublishOptions::default()).await;
                    stream.close().await;
                    sse_response(
                        stream.body(),
                        SseResponseOptions {
                            on_disconnect: Some(Box::new(move || {
                                log.lock().expect("lock").push("async".to_owned());
                            })),
                            ..SseResponseOptions::default()
                        },
                    )
                }
            }),
        )
}

fn sorted_pairs(pairs: &Value) -> Vec<(String, String)> {
    let mut pairs: Vec<(String, String)> = pairs
        .as_array()
        .expect("pairs")
        .iter()
        .map(|pair| {
            (
                pair[0].as_str().expect("name").to_owned(),
                pair[1].as_str().expect("value").to_owned(),
            )
        })
        .collect();
    pairs.sort();
    pairs
}

#[tokio::test]
async fn every_response_matches_starlette() {
    let fixtures: Value = fixtures();
    let log: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    for case in fixtures["http"].as_array().expect("http") {
        let path: &str = case["path"].as_str().expect("path");
        log.lock().expect("lock").clear();
        let response: Response = sse_app(Arc::clone(&log))
            .oneshot(Request::get(path).body(Body::empty()).expect("request"))
            .await
            .expect("infallible");
        let status: u16 = response.status().as_u16();
        let mut headers: Vec<(String, String)> = response
            .headers()
            .iter()
            .map(|(name, value)| {
                (
                    name.as_str().to_owned(),
                    value.to_str().expect("ascii").to_owned(),
                )
            })
            .collect();
        headers.sort();
        let body: String = String::from_utf8(
            to_bytes(response.into_body(), usize::MAX)
                .await
                .expect("body")
                .to_vec(),
        )
        .expect("utf-8");
        let mut expected_headers: Vec<(String, String)> = sorted_pairs(&case["headers"]);
        if path == "/lowercase" {
            assert!(
                expected_headers.contains(&("cache-control".to_owned(), "max-age=5".to_owned()))
            );
            expected_headers
                .retain(|pair| pair != &("cache-control".to_owned(), "max-age=5".to_owned()));
        }
        assert_eq!(json!(status), case["status"], "{path}");
        assert_eq!(headers, expected_headers, "{path}");
        assert_eq!(json!(body), case["body"], "{path}");
        assert_eq!(
            json!(*log.lock().expect("lock")),
            case["disconnects"],
            "{path}"
        );
    }
}

fn broker() -> SseBroker {
    SseBroker::new(SseBrokerOptions {
        heartbeat_seconds: None,
        ..SseBrokerOptions::default()
    })
}

#[tokio::test]
async fn the_broker_fans_out_as_python() {
    let fixtures: Value = fixtures();
    let expected: &Value = &fixtures["broker"];
    assert_eq!(json!(BROADCAST_CHANNEL), expected["broadcast_channel"]);
    let broker: SseBroker = broker();
    let a1: EventStream = broker.register("a").expect("a");
    let a2: EventStream = broker.register("a").expect("a");
    let b1: EventStream = broker.register("b").expect("b");
    let counts: Map<String, Value> = ["a", "b", "c"]
        .into_iter()
        .map(|name| (name.to_owned(), json!(broker.local_subscribers(name))))
        .collect();
    assert_eq!(Value::Object(counts), expected["counts_before"]);
    assert_eq!(json!(broker.local_channels()), expected["channels_before"]);
    let to_a: PublishOptions = PublishOptions {
        event: Some("msg".to_owned()),
        id: Some("1".to_owned()),
        retry: None,
    };
    broker.publish("a", "to-a", to_a).await.expect("publish");
    broker
        .publish("c", "to-nobody", PublishOptions::default())
        .await
        .expect("publish");
    let system: PublishOptions = PublishOptions {
        event: Some("system".to_owned()),
        ..PublishOptions::default()
    };
    broker
        .broadcast(json!({"notice": "maintenance"}), system)
        .await
        .expect("broadcast");
    broker.unregister("b", &b1);
    broker.unregister("b", &b1);
    broker.unregister("zzz", &b1);
    broker
        .broadcast("after-unregister", PublishOptions::default())
        .await
        .expect("broadcast");
    assert_eq!(json!(broker.local_channels()), expected["channels_after"]);
    for stream in [&a1, &a2, &b1] {
        stream.close().await;
    }
    let fanout: Value =
        json!({"a1": drain(&a1).await, "a2": drain(&a2).await, "b1": drain(&b1).await});
    assert_eq!(fanout, expected["fanout"]);

    let register: String = broker
        .register(BROADCAST_CHANNEL)
        .expect_err("reserved")
        .to_string();
    let publish: String = match broker
        .publish(BROADCAST_CHANNEL, "x", PublishOptions::default())
        .await
    {
        Err(SseBrokerError::Reserved(error)) => error.to_string(),
        other => panic!("expected the reserved channel error, got {other:?}"),
    };
    assert_eq!(
        json!({"register": register, "publish": publish}),
        expected["reserved"]
    );
}

#[derive(Default)]
struct RecordingPubSub {
    published: Mutex<Vec<(String, String)>>,
}

impl SsePubSub for RecordingPubSub {
    fn publish(
        &self,
        channel: String,
        message: String,
    ) -> BoxFuture<'static, Result<(), BoxError>> {
        self.published
            .lock()
            .expect("lock")
            .push((channel, message));
        Box::pin(async { Ok(()) })
    }

    fn psubscribe(
        &self,
        _pattern: String,
    ) -> BoxFuture<'static, Result<mpsc::UnboundedReceiver<PubSubMessage>, BoxError>> {
        Box::pin(async { Err::<_, BoxError>("not subscribed".into()) })
    }
}

#[tokio::test]
async fn the_envelope_is_the_python_json() {
    let fixtures: Value = fixtures();
    let bus: Arc<RecordingPubSub> = Arc::new(RecordingPubSub::default());
    let broker: SseBroker = SseBroker::new(SseBrokerOptions {
        pubsub: Some(Arc::clone(&bus) as Arc<dyn SsePubSub>),
        channel_prefix: "app".to_owned(),
        heartbeat_seconds: None,
        ..SseBrokerOptions::default()
    });
    let cases: &Vec<Value> = fixtures["broker"]["envelopes"]
        .as_array()
        .expect("envelopes");
    for case in cases {
        let input: &Value = &case["input"];
        broker
            .publish("room", data_from(input), publish_options(input))
            .await
            .expect("publish");
    }
    broker
        .broadcast("all", PublishOptions::default())
        .await
        .expect("broadcast");
    let published: Vec<(String, String)> = bus.published.lock().expect("lock").clone();
    let envelopes: Vec<&str> = cases
        .iter()
        .map(|case| case["envelope"].as_str().expect("envelope"))
        .collect();
    assert_eq!(
        published[..cases.len()]
            .iter()
            .map(|(channel, message)| {
                assert_eq!(channel, "app:room");
                message.as_str()
            })
            .collect::<Vec<&str>>(),
        envelopes
    );
    assert_eq!(published[cases.len()].0, "app:__broadcast__");
}

fn latin1_bytes(text: &str) -> Vec<u8> {
    text.chars()
        .map(|character| u8::try_from(u32::from(character)).expect("latin-1"))
        .collect()
}

#[tokio::test]
async fn every_pubsub_message_dispatches_as_python() {
    let fixtures: Value = fixtures();
    let mut failures: Vec<String> = Vec::new();
    for case in fixtures["broker"]["dispatch"].as_array().expect("dispatch") {
        let raw: &str = case["raw"].as_str().expect("raw");
        if raw.contains("NaN") {
            continue;
        }
        let target: SseBroker = SseBroker::new(SseBrokerOptions {
            channel_prefix: "app".to_owned(),
            heartbeat_seconds: None,
            ..SseBrokerOptions::default()
        });
        let streams: Vec<(&str, EventStream)> = vec![
            ("room", target.register("room").expect("room")),
            ("odd key", target.register("other:room").expect("odd")),
            ("lobby", target.register("lobby").expect("lobby")),
        ];
        let key: Vec<u8> = latin1_bytes(case["channel_key"].as_str().expect("key"));
        let body: Vec<u8> = if case["bytes"] == Value::Bool(true) {
            latin1_bytes(raw)
        } else {
            raw.as_bytes().to_vec()
        };
        let error: Value = match target.dispatch(&key, &body).await {
            Ok(()) => Value::Null,
            Err(SseDispatchError::Utf8) => json!("UnicodeDecodeError"),
            Err(SseDispatchError::InvalidJson) => json!("JSONDecodeError"),
            Err(SseDispatchError::InvalidEnvelope) => json!("ValueError"),
        };
        let mut delivered: Map<String, Value> = Map::new();
        for (name, stream) in &streams {
            stream.close().await;
            delivered.insert((*name).to_owned(), json!(drain(stream).await));
        }
        let actual: Value = json!({"error": error, "delivered": delivered});
        let expected: Value = json!({"error": case["error"], "delivered": case["delivered"]});
        if actual != expected {
            failures.push(format!("{raw}\n  rust:   {actual}\n  python: {expected}"));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[tokio::test]
async fn nan_in_an_envelope_is_refused() {
    let fixtures: Value = fixtures();
    let case: &Value = fixtures["broker"]["dispatch"]
        .as_array()
        .expect("dispatch")
        .iter()
        .find(|case| case["raw"].as_str().is_some_and(|raw| raw.contains("NaN")))
        .expect("the NaN case");
    assert_eq!(case["error"], Value::Null);
    assert_eq!(case["delivered"]["room"], json!(["data: NaN\n\n"]));
    let target: SseBroker = broker();
    assert_eq!(
        target.dispatch(b"sse:room", br#"{"data": NaN}"#).await,
        Err(SseDispatchError::InvalidJson)
    );
}

#[tokio::test]
async fn two_brokers_on_one_bus_reach_each_other() {
    let bus: Arc<dyn SsePubSub> = Arc::new(MemoryPubSub::new());
    let options: SseBrokerOptions = SseBrokerOptions {
        pubsub: Some(Arc::clone(&bus)),
        channel_prefix: "app".to_owned(),
        heartbeat_seconds: None,
        ..SseBrokerOptions::default()
    };
    let first: SseBroker = SseBroker::new(options.clone());
    let second: SseBroker = SseBroker::new(options);
    let nested: SseBroker = SseBroker::new(SseBrokerOptions {
        pubsub: Some(bus),
        channel_prefix: "app:chat".to_owned(),
        heartbeat_seconds: None,
        ..SseBrokerOptions::default()
    });
    let stream: EventStream = second.register("room").expect("room");
    let running = tokio::spawn({
        let second: SseBroker = second.clone();
        async move { second.run().await }
    });
    tokio::task::yield_now().await;
    nested
        .publish("room", "nested", PublishOptions::default())
        .await
        .expect("publish");
    first
        .publish("room", "hello", PublishOptions::default())
        .await
        .expect("publish");
    first
        .broadcast("all", PublishOptions::default())
        .await
        .expect("broadcast");
    let frames: Vec<String> = vec![
        String::from_utf8(stream.next_frame().await.expect("frame").to_vec()).expect("utf-8"),
        String::from_utf8(stream.next_frame().await.expect("frame").to_vec()).expect("utf-8"),
    ];
    assert_eq!(frames, vec!["data: hello\n\n", "data: all\n\n"]);
    second.aclose();
    running.await.expect("joined").expect("run");
    assert!(matches!(
        broker().run().await,
        Err(SseBrokerError::NoPubSub)
    ));
}

#[tokio::test]
async fn the_broker_response_unregisters_on_drop() {
    let broker: SseBroker = broker();
    let response: Response = broker
        .response("room", SseResponseOptions::default())
        .expect("response");
    assert_eq!(broker.local_subscribers("room"), 1);
    drop(response);
    assert_eq!(broker.local_subscribers("room"), 0);
    assert!(
        broker
            .response(BROADCAST_CHANNEL, SseResponseOptions::default())
            .is_err()
    );
}
