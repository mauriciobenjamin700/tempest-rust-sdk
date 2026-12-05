//! Contract tests: `AttemptThrottle` and `InMemoryThrottleBackend` answer as
//! the Python ones.
//!
//! `tests/fixtures/rate_limit.json` (section `throttle`) is recorded by
//! `scripts/python_rate_limit_fixtures.py`: throttle operations and raw
//! backend verbs in order on a fake clock, and `login_throttle_key` values.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock};

use serde_json::{Map, Value, json};
use tempest_rust_sdk::throttle::{
    AttemptThrottle, AttemptThrottleOptions, InMemoryThrottleBackend, ThrottleBackend,
    ThrottleError, ThrottleRefusalOptions, ThrottleStatus, login_throttle_key,
};
use tempest_rust_sdk::{AppError, BoxError, BoxFuture, Clock, TooManyRequestsException};

const FIXTURES: &str = include_str!("fixtures/rate_limit.json");

static FIXTURE: LazyLock<Value> =
    LazyLock::new(|| serde_json::from_str(FIXTURES).expect("valid JSON"));

struct FakeClock(AtomicU64);

impl FakeClock {
    fn start() -> Arc<Self> {
        Arc::new(Self(AtomicU64::new(
            FIXTURE["start"].as_f64().expect("start").to_bits(),
        )))
    }

    fn advance(&self, seconds: f64) {
        let now: f64 = f64::from_bits(self.0.load(Ordering::SeqCst));
        self.0.store((now + seconds).to_bits(), Ordering::SeqCst);
    }

    fn clock(self: &Arc<Self>) -> Clock {
        let reading: Arc<Self> = Arc::clone(self);
        Arc::new(move || f64::from_bits(reading.0.load(Ordering::SeqCst)))
    }
}

fn down<'a, T: Send + 'a>() -> BoxFuture<'a, Result<T, BoxError>> {
    Box::pin(async { Err::<T, BoxError>("down".into()) })
}

struct FailingBackend;

impl ThrottleBackend for FailingBackend {
    fn incr<'a>(&'a self, _name: &'a str) -> BoxFuture<'a, Result<i64, BoxError>> {
        down()
    }

    fn expire<'a>(&'a self, _name: &'a str, _seconds: u64) -> BoxFuture<'a, Result<(), BoxError>> {
        down()
    }

    fn ttl<'a>(&'a self, _name: &'a str) -> BoxFuture<'a, Result<i64, BoxError>> {
        down()
    }

    fn get<'a>(&'a self, _name: &'a str) -> BoxFuture<'a, Result<Option<String>, BoxError>> {
        down()
    }

    fn delete<'a>(&'a self, _name: &'a str) -> BoxFuture<'a, Result<(), BoxError>> {
        down()
    }

    fn decr<'a>(&'a self, _name: &'a str) -> Option<BoxFuture<'a, Result<i64, BoxError>>> {
        Some(down())
    }
}

struct NoDecrBackend(InMemoryThrottleBackend);

impl ThrottleBackend for NoDecrBackend {
    fn incr<'a>(&'a self, name: &'a str) -> BoxFuture<'a, Result<i64, BoxError>> {
        self.0.incr(name)
    }

    fn expire<'a>(&'a self, name: &'a str, seconds: u64) -> BoxFuture<'a, Result<(), BoxError>> {
        self.0.expire(name, seconds)
    }

    fn ttl<'a>(&'a self, name: &'a str) -> BoxFuture<'a, Result<i64, BoxError>> {
        self.0.ttl(name)
    }

    fn get<'a>(&'a self, name: &'a str) -> BoxFuture<'a, Result<Option<String>, BoxError>> {
        self.0.get(name)
    }

    fn delete<'a>(&'a self, name: &'a str) -> BoxFuture<'a, Result<(), BoxError>> {
        self.0.delete(name)
    }
}

fn slow_down(message: Option<String>, retry_after_seconds: u64) -> AppError {
    let mut error: AppError = TooManyRequestsException {
        message: message.or_else(|| Some("slow down".to_owned())),
        retry_after_seconds: Some(retry_after_seconds),
        ..TooManyRequestsException::default()
    }
    .into();
    "SLOW_DOWN".clone_into(&mut error.code);
    error
}

struct Built {
    throttle: AttemptThrottle,
    backend: Arc<dyn ThrottleBackend>,
    namespace: String,
}

fn build(options: &Value, clock: &Arc<FakeClock>) -> Built {
    let backend: Arc<dyn ThrottleBackend> = match options["backend"].as_str().expect("backend") {
        "memory" => Arc::new(InMemoryThrottleBackend::with_clock(clock.clock())),
        "no_decr" => Arc::new(NoDecrBackend(InMemoryThrottleBackend::with_clock(
            clock.clock(),
        ))),
        _ => Arc::new(FailingBackend),
    };
    let defaults: AttemptThrottleOptions = AttemptThrottleOptions::default();
    let namespace: String = options
        .get("namespace")
        .and_then(Value::as_str)
        .map_or(defaults.namespace, ToOwned::to_owned);
    let throttle: AttemptThrottle = AttemptThrottle::new(
        Arc::clone(&backend),
        options["max_attempts"].as_i64().expect("max"),
        options["window_seconds"].as_u64().expect("window"),
        AttemptThrottleOptions {
            namespace: namespace.clone(),
            fail_open: options
                .get("fail_open")
                .and_then(Value::as_bool)
                .unwrap_or(defaults.fail_open),
        },
    )
    .expect("valid throttle");
    Built {
        throttle,
        backend,
        namespace,
    }
}

fn status(status: ThrottleStatus) -> Value {
    json!({"status": {
        "attempts": status.attempts,
        "blocked": status.blocked,
        "retry_after_seconds": status.retry_after_seconds,
    }})
}

fn outcome<T>(result: Result<T, ThrottleError>, ok: impl FnOnce(T) -> Value) -> Value {
    match result {
        Ok(value) => ok(value),
        Err(ThrottleError::Throttled(error)) => {
            let headers: Map<String, Value> = error
                .headers
                .iter()
                .map(|(name, value)| (name.clone(), Value::String(value.clone())))
                .collect();
            json!({"refused": {
                "status_code": error.status_code,
                "code": error.code,
                "message": error.message,
                "details": error.details,
                "headers": headers,
            }})
        }
        Err(ThrottleError::Backend(_)) => json!({"backend_error": true}),
    }
}

async fn run_step(built: &Built, step: &Value) -> Value {
    let throttle: &AttemptThrottle = &built.throttle;
    let key: &str = step["key"].as_str().expect("key");
    let refusal = || ThrottleRefusalOptions {
        message: step
            .get("message")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned),
        exception: if step.get("exception").is_some() {
            slow_down
        } else {
            ThrottleRefusalOptions::default().exception
        },
    };
    match step["op"].as_str().expect("op") {
        "status" => outcome(throttle.status(key).await, status),
        "hit" => outcome(throttle.hit(key).await, status),
        "reserve" => outcome(throttle.reserve(key, refusal()).await, status),
        "raise_if_blocked" => outcome(throttle.raise_if_blocked(key, refusal()).await, status),
        "reset" => outcome(throttle.reset(key).await, |()| json!({"none": true})),
        "release" => outcome(throttle.release(key).await, |()| json!({"none": true})),
        "peek" => {
            let name: String = format!("{}:{key}", built.namespace);
            json!({
                "raw": built.backend.get(&name).await.expect("get"),
                "ttl": built.backend.ttl(&name).await.expect("ttl"),
            })
        }
        other => panic!("unknown op {other}"),
    }
}

#[tokio::test]
async fn every_throttle_operation_matches_python() {
    let section: &Value = &FIXTURE["throttle"];
    let clock: Arc<FakeClock> = FakeClock::start();
    let throttles: HashMap<String, Built> = section["throttles"]
        .as_object()
        .expect("throttles")
        .iter()
        .map(|(name, options)| (name.clone(), build(options, &clock)))
        .collect();
    let mut outcomes: Vec<Value> = Vec::new();
    for step in section["steps"].as_array().expect("steps") {
        if let Some(seconds) = step.get("advance").and_then(Value::as_f64) {
            clock.advance(seconds);
            continue;
        }
        let built: &Built = &throttles[step["throttle"].as_str().expect("name")];
        outcomes.push(run_step(built, step).await);
    }
    let expected: &Vec<Value> = section["outcomes"].as_array().expect("outcomes");
    assert_eq!(outcomes.len(), expected.len());
    for ((actual, expected), step) in outcomes.iter().zip(expected).zip(
        section["steps"]
            .as_array()
            .expect("steps")
            .iter()
            .filter(|step| step.get("advance").is_none()),
    ) {
        assert_eq!(actual, expected, "{step}");
    }
}

#[tokio::test]
async fn every_backend_verb_matches_python() {
    let section: &Value = &FIXTURE["throttle"];
    let clock: Arc<FakeClock> = FakeClock::start();
    let backend: InMemoryThrottleBackend = InMemoryThrottleBackend::with_clock(clock.clock());
    let mut answers: Vec<Value> = Vec::new();
    for step in section["backend_steps"].as_array().expect("steps") {
        if let Some(seconds) = step.get("advance").and_then(Value::as_f64) {
            clock.advance(seconds);
            continue;
        }
        let name: &str = step["name"].as_str().expect("name");
        let result: Value = match step["op"].as_str().expect("op") {
            "incr" => json!(backend.incr(name).await.expect("incr")),
            "decr" => json!(backend.decr(name).expect("decr").await.expect("decr")),
            "ttl" => json!(backend.ttl(name).await.expect("ttl")),
            "get" => json!(backend.get(name).await.expect("get")),
            "delete" => {
                backend.delete(name).await.expect("delete");
                Value::Null
            }
            "expire" => {
                backend
                    .expire(name, step["seconds"].as_u64().expect("seconds"))
                    .await
                    .expect("expire");
                Value::Null
            }
            other => panic!("unknown verb {other}"),
        };
        answers.push(json!({"result": result}));
    }
    assert_eq!(&json!(answers), &section["backend_answers"]);
}

#[test]
fn every_login_key_matches_python() {
    for case in FIXTURE["throttle"]["login_keys"].as_array().expect("keys") {
        assert_eq!(
            login_throttle_key(case["identifier"].as_str().expect("identifier")),
            case["expected"].as_str().expect("expected"),
        );
    }
}

#[test]
fn every_config_error_matches_python() {
    for case in FIXTURE["config_errors"].as_array().expect("errors") {
        if case["target"] != "throttle" {
            continue;
        }
        let arguments: &Value = &case["arguments"];
        let error = AttemptThrottle::new(
            Arc::new(InMemoryThrottleBackend::new()),
            arguments["max_attempts"].as_i64().expect("max"),
            arguments["window_seconds"].as_u64().expect("window"),
            AttemptThrottleOptions::default(),
        )
        .expect_err("invalid");
        assert_eq!(
            error.to_string(),
            case["message"].as_str().expect("message")
        );
    }
}

#[tokio::test]
async fn a_backend_failure_becomes_a_500_envelope() {
    let throttle: AttemptThrottle = AttemptThrottle::new(
        Arc::new(FailingBackend),
        1,
        60,
        AttemptThrottleOptions {
            fail_open: false,
            ..AttemptThrottleOptions::default()
        },
    )
    .expect("valid");
    let error: ThrottleError = throttle.hit("k").await.expect_err("fails closed");
    assert_eq!(AppError::from(error).status_code, 500);
}
