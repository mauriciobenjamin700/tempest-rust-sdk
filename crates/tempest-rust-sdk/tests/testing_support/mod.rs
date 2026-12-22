//! Replay of the steps `scripts/python_testing_fakes_fixtures.py` recorded.
#![allow(dead_code)]

use std::fmt::Display;
use std::future::Future;

use serde_json::{Value, json};
use tempest_rust_sdk::http_client::HttpClientError;
use tempest_rust_sdk::testing::fakes::FakeHttpFailure;

/// What a step answered, as the recorder writes it.
pub type Outcome = Result<Value, Value>;

/// The section `name` of the fixture.
pub fn section(name: &str) -> Value {
    let fixture: Value =
        serde_json::from_str(include_str!("../fixtures/testing_fakes.json")).expect("JSON");
    fixture[name].clone()
}

/// Run every step of `section` and compare each answer with Python's.
pub async fn replay<F>(section: &Value, mut run: impl FnMut(String, Value) -> F)
where
    F: Future<Output = Outcome>,
{
    let steps: &Vec<Value> = section["steps"].as_array().expect("steps");
    assert!(!steps.is_empty());
    for (index, step) in steps.iter().enumerate() {
        let op: String = text(&step["op"]);
        let answer: Value = match Box::pin(run(op.clone(), step["args"].clone())).await {
            Ok(value) => json!({"ok": value}),
            Err(error) => json!({"error": error}),
        };
        assert_eq!(
            answer, step["result"],
            "step {index}: {op} {}",
            step["args"]
        );
    }
}

/// The string in `value`.
pub fn text(value: &Value) -> String {
    value.as_str().expect("string").to_owned()
}

/// The string in `value`, unless it is null.
pub fn optional(value: &Value) -> Option<String> {
    value.as_str().map(str::to_owned)
}

/// Python's `ValueError`.
pub fn invalid(message: impl Display) -> Value {
    json!({"invalid": message.to_string()})
}

/// The queued failure.
pub fn failed(message: impl Display) -> Value {
    json!({"failed": message.to_string()})
}

/// What to queue for the recorder's `http_failure`.
pub fn http_failure(kind: &Value) -> FakeHttpFailure {
    match text(kind).as_str() {
        "read_timeout" => FakeHttpFailure::ReadTimeout,
        "connect" => FakeHttpFailure::Connect,
        status => FakeHttpFailure::status(status.parse().expect("a status"), json!({})),
    }
}

/// How the recorder names a transport failure.
pub fn transport(error: &HttpClientError) -> Value {
    match error {
        HttpClientError::ReadTimeout => json!({"read_timeout": true}),
        HttpClientError::Connect(_) => json!({"connect": true}),
        other => panic!("unexpected {other:?}"),
    }
}
