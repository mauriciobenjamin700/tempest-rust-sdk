//! Specs to and from the JSON shape `scripts/python_queue_fixtures.py`
//! records (`dataclasses.asdict` with enum values).
#![allow(dead_code)]

use serde_json::{Map, Value, json};
use tempest_rust_sdk::queue::{
    DeadLetterSpec, ExchangeBinding, ExchangeKindEnum, ExchangeSpec, QueueError, QueueSpec,
    QueueSpecOptions, QueueTypeEnum, RetryTopology,
};

/// An exchange spec from its JSON.
pub fn exchange_from_json(value: &Value) -> ExchangeSpec {
    let mut exchange: ExchangeSpec = ExchangeSpec::new(value["name"].as_str().expect("name"));
    exchange.kind =
        ExchangeKindEnum::from_value(value["kind"].as_str().expect("kind")).expect("known kind");
    exchange.durable = value["durable"].as_bool().expect("durable");
    exchange
}

/// The JSON of an exchange spec.
pub fn exchange_json(exchange: &ExchangeSpec) -> Value {
    json!({"name": exchange.name, "kind": exchange.kind.value(), "durable": exchange.durable})
}

/// The options of a spec from its JSON; an absent key keeps the default.
pub fn options_from_json(value: &Value) -> Result<QueueSpecOptions, QueueError> {
    let mut options: QueueSpecOptions = QueueSpecOptions::default();
    if let Some(durable) = value.get("durable").and_then(Value::as_bool) {
        options.durable = durable;
    }
    if let Some(dead_letter) = value.get("dead_letter").filter(|value| !value.is_null()) {
        options.dead_letter = Some(DeadLetterSpec::new(
            dead_letter["exchange"].as_str().expect("exchange"),
            dead_letter
                .get("routing_key")
                .and_then(Value::as_str)
                .map(str::to_owned),
            dead_letter
                .get("queue")
                .and_then(Value::as_str)
                .map(str::to_owned),
        )?);
    }
    options.message_ttl_ms = value.get("message_ttl_ms").and_then(Value::as_i64);
    options.max_priority = value.get("max_priority").and_then(Value::as_i64);
    options.max_length = value.get("max_length").and_then(Value::as_i64);
    if let Some(queue_type) = value.get("queue_type").and_then(Value::as_str) {
        options.queue_type = QueueTypeEnum::from_value(queue_type).expect("known type");
    }
    if let Some(binding) = value.get("binding").filter(|value| !value.is_null()) {
        options.binding = Some(ExchangeBinding {
            exchange: exchange_from_json(&binding["exchange"]),
            routing_key: binding["routing_key"].as_str().expect("key").to_owned(),
        });
    }
    Ok(options)
}

/// A spec from its JSON.
pub fn spec_from_json(value: &Value) -> QueueSpec {
    QueueSpec::new(
        value["name"].as_str().expect("name"),
        options_from_json(value).expect("valid dead letter"),
    )
    .expect("valid spec")
}

/// The JSON of a spec, as Python's `dataclasses.asdict`.
pub fn spec_json(spec: &QueueSpec) -> Value {
    json!({
        "name": spec.name(),
        "durable": spec.durable(),
        "dead_letter": spec.dead_letter().map(|dead_letter| json!({
            "exchange": dead_letter.exchange(),
            "routing_key": dead_letter.routing_key(),
            "queue": dead_letter.queue(),
        })),
        "message_ttl_ms": spec.message_ttl_ms(),
        "max_priority": spec.max_priority(),
        "max_length": spec.max_length(),
        "queue_type": spec.queue_type().value(),
        "binding": spec.binding().map(|binding| json!({
            "exchange": exchange_json(&binding.exchange),
            "routing_key": binding.routing_key,
        })),
    })
}

/// The JSON of a retry chain.
pub fn topology_json(topology: &RetryTopology) -> Value {
    json!({
        "main": spec_json(&topology.main),
        "retry": spec_json(&topology.retry),
        "dead": spec_json(&topology.dead),
        "channel": topology.channel,
        "main_exchange": topology.main_exchange,
        "retry_exchange": topology.retry_exchange,
        "dead_exchange": topology.dead_exchange,
    })
}

/// The `{"ok": ...}` / `{"error": {"type", "message"}}` shape the recorder
/// writes, from a Rust result.
pub fn outcome<T>(result: Result<T, QueueError>, ok: impl FnOnce(T) -> Value) -> Value {
    match result {
        Ok(value) => json!({"ok": ok(value)}),
        Err(error) => {
            let kind: &str = match &error {
                QueueError::UnsupportedTopology(_) => "UnsupportedTopologyError",
                QueueError::Value(_) => "ValueError",
                QueueError::Runtime(_) => "RuntimeError",
                QueueError::NotImplemented(_) => "NotImplementedError",
                _ => "Other",
            };
            json!({"error": {"type": kind, "message": error.to_string()}})
        }
    }
}

/// A JSON object, or an empty one for `null`.
pub fn object(value: &Value) -> Map<String, Value> {
    value.as_object().cloned().unwrap_or_default()
}
