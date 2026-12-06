//! Failure handling for the event path: Python's
//! `tempest_fastapi_sdk.queue.reliability`.
//!
//! A handler that fails has its message rejected without requeue, which on
//! its own **discards** it. [`MessageBroker::dead_letter`](super::MessageBroker::dead_letter)
//! hands the terminal failure to a [`DeadLetterSink`], and [`retry_queues`]
//! builds the delayed-retry chain on stock AMQP, so a transient failure is
//! retried by the broker rather than by a loop that dies with the pod.

use std::fmt;
use std::sync::Arc;

use serde_json::{Map, Value};

use super::error::QueueError;
use super::topology::{DeadLetterSpec, QueueSpec, QueueSpecOptions, QueueTypeEnum};
use crate::core::{BoxError, BoxFuture};

/// Suffix of the waiting queue a message sits in between attempts.
pub const RETRY_SUFFIX: &str = ".retry";

/// Suffix of the terminal queue a message lands in once attempts run out.
pub const DEAD_SUFFIX: &str = ".dead";

/// Delay before a failed message is offered to the consumer again: thirty
/// seconds, a starting point, not a measurement.
pub const DEFAULT_RETRY_DELAY_MS: i64 = 30_000;

/// How many times a message is delivered before it is given up on.
pub const DEFAULT_MAX_ATTEMPTS: i64 = 3;

/// Messages [`MessageBroker::replay_dead_letters`](super::MessageBroker::replay_dead_letters)
/// moves per call when no limit is given.
pub const DEFAULT_REPLAY_LIMIT: u64 = 1000;

/// Headers `RabbitMQ` writes when it dead-letters a message.
///
/// The same set Python measured on `rabbitmq:4-alpine`; the contract test
/// reads them back from the broker of `make test`.
pub const DEATH_HEADERS: [&str; 7] = [
    "x-death",
    "x-first-death-exchange",
    "x-first-death-queue",
    "x-first-death-reason",
    "x-last-death-exchange",
    "x-last-death-queue",
    "x-last-death-reason",
];

/// `x-death` reason recorded when a message is dead-lettered by a TTL: the
/// retry queue's waiting room emptying itself, not a failed delivery.
pub const EXPIRED_REASON: &str = "expired";

/// How many times to retry a failing consumer, and how long to wait:
/// Python's `ConsumerRetryPolicy`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ConsumerRetryPolicy {
    max_attempts: i64,
    delay_ms: i64,
}

impl Default for ConsumerRetryPolicy {
    fn default() -> Self {
        Self {
            max_attempts: DEFAULT_MAX_ATTEMPTS,
            delay_ms: DEFAULT_RETRY_DELAY_MS,
        }
    }
}

impl ConsumerRetryPolicy {
    /// A policy of `max_attempts` deliveries (the first included), `delay_ms`
    /// apart.
    ///
    /// # Errors
    ///
    /// [`QueueError::Value`] when `max_attempts` is below 1 or `delay_ms` is
    /// not positive.
    pub fn new(max_attempts: i64, delay_ms: i64) -> Result<Self, QueueError> {
        if max_attempts < 1 {
            return Err(QueueError::value(format!(
                "ConsumerRetryPolicy.max_attempts must be at least 1, got {max_attempts}."
            )));
        }
        if delay_ms <= 0 {
            return Err(QueueError::value(format!(
                "ConsumerRetryPolicy.delay_ms must be positive, got {delay_ms}."
            )));
        }
        Ok(Self {
            max_attempts,
            delay_ms,
        })
    }

    /// Total deliveries, including the first.
    #[must_use]
    pub fn max_attempts(&self) -> i64 {
        self.max_attempts
    }

    /// Milliseconds a message waits before being offered again.
    #[must_use]
    pub fn delay_ms(&self) -> i64 {
        self.delay_ms
    }
}

/// The three queues a retried channel needs, with the exchanges they are
/// bound to: Python's `RetryTopology`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RetryTopology {
    /// What the consumer subscribes to; dead-letters to the retry exchange.
    pub main: QueueSpec,
    /// The waiting room: a TTL that dead-letters back to the main exchange.
    pub retry: QueueSpec,
    /// Terminal; read by a human or the admin panel.
    pub dead: QueueSpec,
    /// The routing key every binding uses.
    pub channel: String,
    /// Exchange the main queue is bound to.
    pub main_exchange: String,
    /// Exchange the retry queue is bound to.
    pub retry_exchange: String,
    /// Exchange the dead queue is bound to.
    pub dead_exchange: String,
}

/// The exchanges of a [`retry_queues`] chain, Python's keyword arguments.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RetryQueuesOptions {
    /// Exchange the main queue dead-letters to.
    pub retry_exchange: String,
    /// Exchange the retry queue returns messages to.
    pub main_exchange: String,
    /// Exchange the terminal queue is fed from.
    pub dead_exchange: String,
    /// Queue implementation for all three.
    pub queue_type: QueueTypeEnum,
}

/// Build the delayed-retry topology for `channel`: Python's `retry_queues`.
///
/// The main queue dead-letters a rejected message into a retry queue whose
/// TTL dead-letters it back to the main exchange `delay_ms` later. The
/// attempt budget is enforced by the consumer middleware of
/// [`MessageBroker::dead_letter`](super::MessageBroker::dead_letter), which
/// reads the `x-death` header; once it is spent the message goes to the
/// dead queue (D11: Python keeps looping).
#[must_use]
pub fn retry_queues(
    channel: &str,
    policy: Option<ConsumerRetryPolicy>,
    options: RetryQueuesOptions,
) -> RetryTopology {
    let effective: ConsumerRetryPolicy = policy.unwrap_or_default();
    let RetryQueuesOptions {
        retry_exchange,
        main_exchange,
        dead_exchange,
        queue_type,
    } = options;
    let spec = |name: String, dead_letter: Option<DeadLetterSpec>, ttl: Option<i64>| {
        QueueSpec::with_options(
            name,
            QueueSpecOptions {
                dead_letter,
                message_ttl_ms: ttl,
                queue_type,
                ..QueueSpecOptions::default()
            },
        )
    };
    RetryTopology {
        main: spec(
            channel.to_owned(),
            Some(DeadLetterSpec::unchecked(retry_exchange.clone(), None)),
            None,
        ),
        retry: spec(
            format!("{channel}{RETRY_SUFFIX}"),
            Some(DeadLetterSpec::unchecked(
                main_exchange.clone(),
                Some(channel.to_owned()),
            )),
            Some(effective.delay_ms),
        ),
        dead: spec(format!("{channel}{DEAD_SUFFIX}"), None, None),
        channel: channel.to_owned(),
        main_exchange,
        retry_exchange,
        dead_exchange,
    }
}

/// Which delivery this is, counting from 1: Python's `delivery_attempt`.
///
/// Sums the `count` of every `x-death` entry whose `reason` is not
/// `"expired"`: the retry chain dead-letters twice per round, and only the
/// rejection is a failed delivery. A missing or malformed header reads as
/// the first delivery. A `bool` count counts as `0`/`1`, Python's `int`.
#[must_use]
pub fn delivery_attempt(headers: &Map<String, Value>) -> i64 {
    let Some(Value::Array(deaths)) = headers.get("x-death") else {
        return 1;
    };
    let mut total: i64 = 0;
    for entry in deaths {
        let Value::Object(entry) = entry else {
            continue;
        };
        if entry.get("reason").and_then(Value::as_str) == Some(EXPIRED_REASON) {
            continue;
        }
        total += match entry.get("count") {
            Some(Value::Number(count)) => count.as_i64().unwrap_or(0),
            Some(Value::Bool(count)) => i64::from(*count),
            _ => 0,
        };
    }
    total + 1
}

/// A dead-lettered message's headers without the death record: Python's
/// `replay_headers`.
///
/// A replayed message is a fresh attempt after a fix, so it starts with a
/// fresh budget.
#[must_use]
pub fn replay_headers(headers: Option<&Map<String, Value>>) -> Map<String, Value> {
    headers
        .into_iter()
        .flatten()
        .filter(|(key, _)| !DEATH_HEADERS.contains(&key.as_str()))
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect()
}

/// A consume that failed terminally, handed to a [`DeadLetterSink`]:
/// Python's `tasks.DeadLetter`, with the queue's mapping.
///
/// `task_name` carries the **channel** (the routing key the message
/// arrived under), `task_id` the message id, and `kwargs` the body under
/// `"body"`: a string when it is UTF-8, else its bytes as a JSON array
/// (D11: Python keeps the `bytes`).
#[derive(Debug, Clone)]
pub struct DeadLetter {
    /// The channel.
    pub task_name: String,
    /// The message id.
    pub task_id: String,
    /// The error that ended the last attempt.
    pub exception: Arc<dyn std::error::Error + Send + Sync>,
    /// Attempts made before giving up, minus one.
    pub retries: i64,
    /// Positional arguments: always empty for a message.
    pub args: Vec<Value>,
    /// The body, under `"body"`.
    pub kwargs: Map<String, Value>,
}

/// Where terminally-failed consumes go: Python's `DeadLetterSink`.
///
/// Implemented for every `Fn(DeadLetter) -> impl Future<Output = Result<(), BoxError>>`,
/// so a closure is a sink. A sink that fails is logged; the message is
/// still rejected.
pub trait DeadLetterSink: Send + Sync {
    /// Handle one dead letter.
    fn call(&self, dead_letter: DeadLetter) -> BoxFuture<'_, Result<(), BoxError>>;
}

impl<F, Fut> DeadLetterSink for F
where
    F: Fn(DeadLetter) -> Fut + Send + Sync,
    Fut: Future<Output = Result<(), BoxError>> + Send + 'static,
{
    fn call(&self, dead_letter: DeadLetter) -> BoxFuture<'_, Result<(), BoxError>> {
        Box::pin(self(dead_letter))
    }
}

impl fmt::Debug for dyn DeadLetterSink {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("DeadLetterSink")
    }
}
