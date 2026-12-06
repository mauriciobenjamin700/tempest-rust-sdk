//! Contract tests: the queue topology, header readers and dedup stores
//! answer as Python's `tempest_fastapi_sdk.queue` does.
//!
//! `tests/fixtures/queue.json` is recorded by
//! `scripts/python_queue_fixtures.py` (pinned v0.385.0). The `redis_dedup`
//! section runs against the disposable Redis of `make test` (D27); the
//! rest needs no broker.

#![cfg(feature = "queue")]

mod queue_support;
#[cfg(feature = "cache")]
mod redis_support;

use std::sync::LazyLock;

use serde_json::{Map, Value, json};
use tempest_rust_sdk::queue::{
    AckPolicy, ConsumerOptions, ConsumerRetryPolicy, DeadLetterSpec, DedupStateEnum, DedupStore,
    ExchangeSpec, MemoryDedupStore, MessageBroker, QueueError, QueueMessage, QueueSpec,
    QueueSpecOptions, QueueTypeEnum, RabbitOptions, ReplayOptions, ReplaySource,
    RetryQueuesOptions, TransportEnum, delivery_attempt, message_key, rabbit_arguments,
    replay_headers, require_supported, retry_queues, unsupported_fields,
};

use queue_support::{
    exchange_from_json, object, options_from_json, outcome, spec_from_json, spec_json,
    topology_json,
};

const FIXTURES: &str = include_str!("fixtures/queue.json");

static FIXTURE: LazyLock<Value> =
    LazyLock::new(|| serde_json::from_str(FIXTURES).expect("valid JSON"));

const NOT_CONNECTED: &str = "replay_dead_letters needs a connected broker";

fn cases(section: &str) -> &'static Vec<Value> {
    FIXTURE[section].as_array().expect("a list section")
}

fn broker() -> MessageBroker {
    MessageBroker::rabbitmq("amqp://127.0.0.1:1", RabbitOptions::default())
}

fn rx_mx_dx(queue_type: QueueTypeEnum) -> RetryQueuesOptions {
    RetryQueuesOptions {
        retry_exchange: "rx".to_owned(),
        main_exchange: "mx".to_owned(),
        dead_exchange: "dx".to_owned(),
        queue_type,
    }
}

#[test]
fn rabbit_arguments_match_python() {
    let cases: &Vec<Value> = cases("rabbit_arguments");
    assert_eq!(cases.len(), 9);
    for case in cases {
        let spec: QueueSpec = spec_from_json(&case["spec"]);
        assert_eq!(spec_json(&spec), case["spec"]);
        assert_eq!(
            Value::Object(rabbit_arguments(&spec)),
            case["arguments"],
            "{case}"
        );
        let arguments: Map<String, Value> = rabbit_arguments(&spec);
        let keys: Vec<&String> = arguments.keys().collect();
        let expected: Vec<&String> = case["arguments"]
            .as_object()
            .expect("object")
            .keys()
            .collect();
        assert_eq!(keys, expected, "argument order of {case}");
    }
}

#[test]
fn unsupported_fields_and_require_supported_match_python() {
    let cases: &Vec<Value> = cases("unsupported");
    assert_eq!(cases.len(), 45);
    for case in cases {
        let spec: QueueSpec = spec_from_json(&case["spec"]);
        let transport: TransportEnum =
            TransportEnum::from_value(case["transport"].as_str().expect("transport"))
                .expect("known transport");
        assert_eq!(
            json!(unsupported_fields(&spec, transport)),
            case["fields"],
            "{case}"
        );
        let required: Value = outcome(
            require_supported(&spec, transport).map_err(QueueError::from),
            |()| Value::Null,
        );
        assert_eq!(required, case["require"], "{case}");
    }
}

#[test]
fn spec_validation_matches_python() {
    let cases: &Vec<Value> = cases("spec_errors");
    assert_eq!(cases.len(), 12);
    for case in cases {
        let kwargs: &Value = &case["kwargs"];
        let got: Value = match case["kind"].as_str().expect("kind") {
            "queue" => outcome(
                options_from_json(kwargs).and_then(|options: QueueSpecOptions| {
                    QueueSpec::new(kwargs["name"].as_str().expect("name"), options)
                }),
                |spec| spec_json(&spec),
            ),
            "dead_letter" => outcome(
                DeadLetterSpec::new(
                    kwargs["exchange"].as_str().expect("exchange"),
                    kwargs
                        .get("routing_key")
                        .and_then(Value::as_str)
                        .map(str::to_owned),
                    kwargs
                        .get("queue")
                        .and_then(Value::as_str)
                        .map(str::to_owned),
                ),
                |spec| {
                    json!({
                        "exchange": spec.exchange(),
                        "routing_key": spec.routing_key(),
                        "queue": spec.queue(),
                    })
                },
            ),
            "retry_policy" => outcome(
                ConsumerRetryPolicy::new(
                    kwargs["max_attempts"].as_i64().expect("max_attempts"),
                    kwargs
                        .get("delay_ms")
                        .and_then(Value::as_i64)
                        .unwrap_or(tempest_rust_sdk::queue::DEFAULT_RETRY_DELAY_MS),
                ),
                |policy| json!({"max_attempts": policy.max_attempts(), "delay_ms": policy.delay_ms()}),
            ),
            other => panic!("unknown kind {other}"),
        };
        assert_eq!(got, case["outcome"], "{case}");
    }
}

#[test]
fn consumer_specs_match_python() {
    let cases: &Vec<Value> = cases("consumer_specs");
    assert_eq!(cases.len(), 3);
    for case in cases {
        let args: &Value = &case["args"];
        let exchange: ExchangeSpec = match &args["exchange"] {
            Value::String(name) => ExchangeSpec::new(name.as_str()),
            object => exchange_from_json(object),
        };
        let queue_type: QueueTypeEnum = args
            .get("queue_type")
            .and_then(Value::as_str)
            .map_or_else(QueueTypeEnum::default, |value| {
                QueueTypeEnum::from_value(value).expect("known type")
            });
        let spec: QueueSpec = QueueSpec::consumer(
            args["consumer"].as_str().expect("consumer"),
            args["channel"].as_str().expect("channel"),
            exchange,
            args.get("dead_letter_exchange").and_then(Value::as_str),
            queue_type,
        );
        assert_eq!(spec_json(&spec), case["spec"], "{case}");
    }
}

#[test]
fn retry_queues_match_python() {
    let cases: &Vec<Value> = cases("retry_queues");
    assert_eq!(cases.len(), 2);
    for case in cases {
        let args: &Value = &case["args"];
        let policy: Option<ConsumerRetryPolicy> = args.get("max_attempts").map(|max_attempts| {
            ConsumerRetryPolicy::new(
                max_attempts.as_i64().expect("int"),
                args["delay_ms"].as_i64().expect("int"),
            )
            .expect("valid policy")
        });
        let queue_type: QueueTypeEnum = args
            .get("queue_type")
            .and_then(Value::as_str)
            .map_or_else(QueueTypeEnum::default, |value| {
                QueueTypeEnum::from_value(value).expect("known type")
            });
        let topology = retry_queues(
            args["channel"].as_str().expect("channel"),
            policy,
            rx_mx_dx(queue_type),
        );
        assert_eq!(topology_json(&topology), case["topology"], "{case}");
    }
}

#[test]
fn delivery_attempt_matches_python() {
    let cases: &Vec<Value> = cases("delivery_attempt");
    assert_eq!(cases.len(), 12);
    for case in cases {
        assert_eq!(
            json!(delivery_attempt(&object(&case["headers"]))),
            case["attempt"],
            "{case}"
        );
    }
}

#[test]
fn replay_headers_match_python() {
    let cases: &Vec<Value> = cases("replay_headers");
    assert_eq!(cases.len(), 4);
    for case in cases {
        let headers: Option<Map<String, Value>> = case["headers"].as_object().cloned();
        assert_eq!(
            Value::Object(replay_headers(headers.as_ref())),
            case["result"],
            "{case}"
        );
    }
}

#[test]
fn message_key_matches_python() {
    let cases: &Vec<Value> = cases("message_key");
    assert_eq!(cases.len(), 8);
    for case in cases {
        let mut message: QueueMessage = QueueMessage::new(Vec::new(), &object(&case["headers"]));
        case["message_id"]
            .as_str()
            .unwrap_or_default()
            .clone_into(&mut message.message_id);
        case["correlation_id"]
            .as_str()
            .unwrap_or_default()
            .clone_into(&mut message.correlation_id);
        assert_eq!(json!(message_key(&message)), case["key"], "{case}");
    }
}

#[test]
fn the_message_key_ignores_headers_that_are_not_a_mapping_by_construction() {
    let case: &Value = &cases("message_key")[7];
    assert_eq!(case["headers"], json!("not a mapping"));
    let mut message: QueueMessage = QueueMessage::new(Vec::new(), &Map::new());
    "prop".clone_into(&mut message.message_id);
    message.correlation_id.clear();
    assert_eq!(json!(message_key(&message)), case["key"]);
}

#[test]
fn a_new_message_without_ids_gets_fresh_uuids_as_faststream_parses_it() {
    let first: QueueMessage = QueueMessage::new(Vec::new(), &Map::new());
    let second: QueueMessage = QueueMessage::new(Vec::new(), &Map::new());
    for id in [&first.message_id, &first.correlation_id] {
        assert_eq!(
            uuid::Uuid::parse_str(id).expect("a UUID").get_version_num(),
            4
        );
    }
    assert_ne!(first.message_id, second.message_id);
    assert_eq!(message_key(&first), Some(first.message_id.clone()));
}

fn ack_channel(label: &str) -> tempest_rust_sdk::queue::Channel {
    match label {
        "bare" => "orders".into(),
        "spec" => QueueSpec::named("orders").into(),
        "dead_letter" => QueueSpec::new(
            "orders",
            QueueSpecOptions {
                dead_letter: Some(DeadLetterSpec::new("dlx", None, None).expect("valid")),
                ..QueueSpecOptions::default()
            },
        )
        .expect("valid")
        .into(),
        other => panic!("unknown channel {other}"),
    }
}

#[test]
fn the_ack_policy_checks_match_python() {
    let cases: &Vec<Value> = cases("ack_policy");
    assert_eq!(cases.len(), 18);
    let mut checked: usize = 0;
    for case in cases {
        let asked: Option<&str> = case["asked"].as_str();
        if asked == Some("manual") {
            continue;
        }
        let policy: Option<AckPolicy> =
            asked.map(|value| AckPolicy::from_value(value).expect("known policy"));
        let options: ConsumerOptions = ConsumerOptions {
            prefetch: None,
            ack_policy: policy,
        };
        let result: Result<(), QueueError> = broker().on(
            ack_channel(case["channel"].as_str().expect("channel")),
            options,
            |_: Value| async { Ok(()) },
        );
        match &case["outcome"] {
            Value::Object(outcome) if outcome.contains_key("ok") => {
                assert!(result.is_ok(), "{case}: {result:?}");
            }
            expected => {
                let python: &str = expected["error"]["message"].as_str().expect("message");
                let message: String = result.expect_err("refused").to_string();
                assert_eq!(
                    message,
                    python.replace(" or MANUAL.", "."),
                    "{case} (D11: no MANUAL policy)"
                );
            }
        }
        checked += 1;
    }
    assert_eq!(checked, 15);
}

#[test]
fn the_ack_policy_has_no_manual_member() {
    assert!(AckPolicy::from_value("manual").is_none());
    assert_eq!(
        AckPolicy::MEMBERS
            .iter()
            .map(|policy| policy.value())
            .collect::<Vec<_>>(),
        ["ack_first", "ack", "reject_on_error", "nack_on_error"]
    );
}

#[tokio::test]
async fn the_replay_routes_match_python() {
    let cases: &Vec<Value> = cases("replay_route");
    assert_eq!(cases.len(), 8);
    for case in cases {
        let source: ReplaySource = match case["kind"].as_str().expect("kind") {
            "bare" => case["source"].as_str().expect("source").into(),
            "spec" => spec_from_json(&case["spec"]).into(),
            "topology" => retry_queues(
                case["source"].as_str().expect("source"),
                None,
                rx_mx_dx(QueueTypeEnum::Classic),
            )
            .into(),
            other => panic!("unknown kind {other}"),
        };
        let options: ReplayOptions = ReplayOptions {
            into: case["into"].as_str().map(str::to_owned),
            ..ReplayOptions::default()
        };
        let result: Result<u64, QueueError> = broker().replay_dead_letters(source, options).await;
        match &case["outcome"] {
            Value::Object(expected) if expected.contains_key("ok") => {
                assert!(
                    matches!(&result, Err(QueueError::Runtime(message)) if message.contains("connect")),
                    "{case}: the route passed, so only the connection is missing ({NOT_CONNECTED}): {result:?}"
                );
            }
            expected => {
                assert_eq!(outcome(result, |count| json!(count)), *expected, "{case}");
            }
        }
    }
}

#[tokio::test]
async fn the_replay_limit_must_be_positive() {
    let result: Result<u64, QueueError> = broker()
        .replay_dead_letters(
            "orders.dlq",
            ReplayOptions {
                into: Some("orders".to_owned()),
                limit: 0,
            },
        )
        .await;
    assert_eq!(
        result.expect_err("refused").to_string(),
        "limit must be at least 1, got 0."
    );
}

#[tokio::test]
async fn the_memory_dedup_store_matches_python() {
    let cases: &Vec<Value> = cases("memory_dedup");
    assert_eq!(cases.len(), 10);
    let store: MemoryDedupStore = MemoryDedupStore::default();
    for case in cases {
        let key: &str = case["key"].as_str().expect("key");
        let answer: Value = match case["op"].as_str().expect("op") {
            "claim" => json!(store.claim(key, 60).await.expect("claim").value()),
            "complete" => {
                store.complete(key, 120).await.expect("complete");
                Value::Null
            }
            "release" => {
                store.release(key).await.expect("release");
                Value::Null
            }
            other => panic!("unknown op {other}"),
        };
        assert_eq!(answer, case["answer"], "{case}");
    }
}

#[tokio::test(start_paused = true)]
async fn a_memory_dedup_claim_expires_after_its_ttl() {
    let store: MemoryDedupStore = MemoryDedupStore::default();
    assert_eq!(
        store.claim("k", 5).await.expect("claim"),
        DedupStateEnum::New
    );
    tokio::time::advance(std::time::Duration::from_secs(4)).await;
    assert_eq!(
        store.claim("k", 5).await.expect("claim"),
        DedupStateEnum::InFlight
    );
    tokio::time::advance(std::time::Duration::from_secs(2)).await;
    assert_eq!(
        store.claim("k", 5).await.expect("claim"),
        DedupStateEnum::New
    );
}

#[cfg(feature = "cache")]
mod redis_dedup {
    use serde_json::{Value, json};
    use tempest_rust_sdk::cache::AsyncRedisManager;
    use tempest_rust_sdk::queue::{DedupStore, RedisDedupStore};

    use super::redis_support::{dump, flush, redis_url};

    const DEDUP_DB: u8 = 11;

    #[tokio::test]
    async fn the_redis_dedup_store_writes_redis_as_python() {
        let fixture: &Value = &super::FIXTURE["redis_dedup"];
        for (scenario, prefix) in [
            ("default_prefix", RedisDedupStore::DEFAULT_PREFIX),
            ("custom_prefix", "svc:"),
        ] {
            flush(DEDUP_DB).await;
            let redis: AsyncRedisManager = AsyncRedisManager::new(redis_url(DEDUP_DB));
            redis.connect().await.expect("valid URL");
            let store: RedisDedupStore = RedisDedupStore::new(redis.client_proxy(), prefix);
            let steps: &Vec<Value> = fixture[scenario].as_array().expect("steps");
            assert!(!steps.is_empty());
            for step in steps {
                let key: &str = step["key"].as_str().expect("key");
                let answer: Value = match step["op"].as_str().expect("op") {
                    "claim" => json!(store.claim(key, 60).await.expect("claim").value()),
                    "complete" => {
                        store.complete(key, 120).await.expect("complete");
                        Value::Null
                    }
                    "release" => {
                        store.release(key).await.expect("release");
                        Value::Null
                    }
                    other => panic!("unknown op {other}"),
                };
                assert_eq!(answer, step["answer"], "{scenario}: {step}");
                assert_eq!(dump(DEDUP_DB).await, step["redis"], "{scenario}: {step}");
            }
        }
        flush(DEDUP_DB).await;
    }
}

struct Silent;

impl tempest_rust_sdk::queue::Consumer for Silent {
    fn subscriptions(self: std::sync::Arc<Self>) -> Vec<tempest_rust_sdk::queue::Subscription> {
        Vec::new()
    }
}

#[test]
fn registering_a_consumer_without_subscriptions_is_refused() {
    let error: QueueError = broker()
        .register(std::sync::Arc::new(Silent))
        .expect_err("refused");
    assert_eq!(
        error.to_string(),
        "Silent declares no subscription; return at least one from Consumer::subscriptions."
    );
}

#[test]
fn the_app_id_names_the_rust_sdk() {
    assert_eq!(
        tempest_rust_sdk::queue::APP_ID,
        format!("tempest-rust-sdk-{}", env!("CARGO_PKG_VERSION"))
    );
}
