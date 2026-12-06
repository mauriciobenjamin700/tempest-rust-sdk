//! Task results: `TaskIQ`'s `TaskiqResult` and the result backends.
//!
//! A result is stored the way `TaskIQ`'s `JSONSerializer` stores it,
//! `json.dumps(model_dump(result))` with the exception in its JSON form, so a
//! Python caller reads the result a Rust worker stored and the other way
//! round.

use std::fmt;
use std::sync::Mutex;

use indexmap::IndexMap;
use serde_json::{Map, Value};

use super::error::TaskQueueError;
use crate::core::BoxFuture;
use crate::python::{dumps_ascii, repr_value};

/// Seconds a stored result lives: Python's `DEFAULT_RESULT_TTL_SECONDS`.
/// `0` keeps results forever.
pub const DEFAULT_RESULT_TTL_SECONDS: u64 = 86_400;

/// Key prefix of stored results: Python's `DEFAULT_RESULT_PREFIX`. Empty
/// writes the bare task id.
pub const DEFAULT_RESULT_PREFIX: &str = "tempest:results";

/// Results the in-memory backend keeps before dropping the oldest:
/// `InmemoryResultBackend`'s `max_stored_results`.
pub const MEMORY_MAX_STORED_RESULTS: usize = 100;

/// An exception in the JSON form `TaskIQ` stores it in
/// (`taskiq.serialization.ExceptionRepr`).
#[derive(Debug, Clone, PartialEq)]
pub struct ExceptionRepr {
    /// The class name.
    pub exc_type: String,
    /// The arguments (`exc.args`).
    pub exc_message: Vec<Value>,
    /// The module the class lives in.
    pub exc_module: Option<String>,
    /// `__cause__`.
    pub exc_cause: Option<Box<ExceptionRepr>>,
    /// `__context__`.
    pub exc_context: Option<Box<ExceptionRepr>>,
    /// `__suppress_context__`.
    pub exc_suppress_context: bool,
}

impl ExceptionRepr {
    pub(crate) fn new(
        exc_type: String,
        exc_module: Option<String>,
        exc_message: Vec<Value>,
    ) -> Self {
        Self {
            exc_type,
            exc_message,
            exc_module,
            exc_cause: None,
            exc_context: None,
            exc_suppress_context: false,
        }
    }

    /// The stored JSON object.
    #[must_use]
    pub fn to_json(&self) -> Value {
        let mut object: Map<String, Value> = Map::new();
        object.insert("exc_type".to_owned(), Value::String(self.exc_type.clone()));
        object.insert(
            "exc_message".to_owned(),
            Value::Array(self.exc_message.clone()),
        );
        object.insert(
            "exc_module".to_owned(),
            self.exc_module.clone().map_or(Value::Null, Value::String),
        );
        object.insert(
            "exc_cause".to_owned(),
            self.exc_cause
                .as_ref()
                .map_or(Value::Null, |cause| cause.to_json()),
        );
        object.insert(
            "exc_context".to_owned(),
            self.exc_context
                .as_ref()
                .map_or(Value::Null, |context| context.to_json()),
        );
        object.insert(
            "exc_suppress_context".to_owned(),
            Value::Bool(self.exc_suppress_context),
        );
        Value::Object(object)
    }

    /// Read the stored JSON object back; `None` when it is not one.
    #[must_use]
    pub fn from_json(value: &Value) -> Option<Self> {
        let object: &Map<String, Value> = value.as_object()?;
        let nested = |name: &str| -> Option<Option<Box<Self>>> {
            match object.get(name) {
                None | Some(Value::Null) => Some(None),
                Some(inner) => Self::from_json(inner).map(|repr| Some(Box::new(repr))),
            }
        };
        Some(Self {
            exc_type: object.get("exc_type")?.as_str()?.to_owned(),
            exc_message: match object.get("exc_message") {
                Some(Value::Array(items)) => items.clone(),
                None | Some(Value::Null) => Vec::new(),
                Some(other) => vec![other.clone()],
            },
            exc_module: object
                .get("exc_module")
                .and_then(Value::as_str)
                .map(str::to_owned),
            exc_cause: nested("exc_cause")?,
            exc_context: nested("exc_context")?,
            exc_suppress_context: object
                .get("exc_suppress_context")
                .and_then(Value::as_bool)
                .unwrap_or(false),
        })
    }
}

impl fmt::Display for ExceptionRepr {
    /// `Type: str(exc)`, where `str(exc)` is the lone argument's text, empty
    /// without arguments, or the `repr` of the argument tuple.
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let text: String = match self.exc_message.as_slice() {
            [] => String::new(),
            [Value::String(only)] => only.clone(),
            [only] => repr_value(only),
            many => format!(
                "({})",
                many.iter()
                    .map(repr_value)
                    .collect::<Vec<String>>()
                    .join(", ")
            ),
        };
        if text.is_empty() {
            formatter.write_str(&self.exc_type)
        } else {
            write!(formatter, "{}: {text}", self.exc_type)
        }
    }
}

/// The outcome of one task run: `TaskIQ`'s `TaskiqResult`.
#[derive(Debug, Clone, PartialEq)]
pub struct TaskiqResult {
    /// Whether the run raised.
    pub is_err: bool,
    /// Deprecated in `TaskIQ`; always `None` here.
    pub log: Option<String>,
    /// What the task returned (`null` on error).
    pub return_value: Value,
    /// Seconds the run took, rounded to two decimals.
    pub execution_time: f64,
    /// The message labels, typed, as JSON.
    pub labels: Map<String, Value>,
    /// The exception, when the run raised.
    pub error: Option<ExceptionRepr>,
}

impl TaskiqResult {
    /// What `DummyResultBackend` answers when no backend stores results.
    #[must_use]
    pub fn empty() -> Self {
        Self {
            is_err: false,
            log: None,
            return_value: Value::Null,
            execution_time: 0.0,
            labels: Map::new(),
            error: None,
        }
    }

    /// The stored JSON document.
    #[must_use]
    pub fn to_json(&self) -> Value {
        let mut object: Map<String, Value> = Map::new();
        object.insert("is_err".to_owned(), Value::Bool(self.is_err));
        object.insert(
            "log".to_owned(),
            self.log.clone().map_or(Value::Null, Value::String),
        );
        object.insert("return_value".to_owned(), self.return_value.clone());
        object.insert(
            "execution_time".to_owned(),
            serde_json::Number::from_f64(self.execution_time).map_or(Value::Null, Value::Number),
        );
        object.insert("labels".to_owned(), Value::Object(self.labels.clone()));
        object.insert(
            "error".to_owned(),
            self.error
                .as_ref()
                .map_or(Value::Null, ExceptionRepr::to_json),
        );
        Value::Object(object)
    }

    /// The bytes `TaskIQ`'s `JSONSerializer` stores: Python's default
    /// separators, non-ASCII escaped.
    #[must_use]
    pub fn encode(&self) -> String {
        dumps_ascii(&self.to_json(), false)
    }

    /// Read stored bytes back.
    ///
    /// # Errors
    ///
    /// [`TaskQueueError::Decode`] when they are not a stored result.
    pub fn decode(bytes: &[u8]) -> Result<Self, TaskQueueError> {
        let value: Value = serde_json::from_slice(bytes)
            .map_err(|error| TaskQueueError::Decode(Box::new(error)))?;
        let invalid = || TaskQueueError::Decode("not a TaskIQ result".into());
        let object: &Map<String, Value> = value.as_object().ok_or_else(invalid)?;
        Ok(Self {
            is_err: object
                .get("is_err")
                .and_then(Value::as_bool)
                .ok_or_else(invalid)?,
            log: object.get("log").and_then(Value::as_str).map(str::to_owned),
            return_value: object.get("return_value").cloned().unwrap_or(Value::Null),
            execution_time: object
                .get("execution_time")
                .and_then(Value::as_f64)
                .ok_or_else(invalid)?,
            labels: object
                .get("labels")
                .and_then(Value::as_object)
                .cloned()
                .unwrap_or_default(),
            error: match object.get("error") {
                None | Some(Value::Null) => None,
                Some(error) => Some(ExceptionRepr::from_json(error).ok_or_else(invalid)?),
            },
        })
    }
}

/// Where results are stored: `TaskIQ`'s `AsyncResultBackend`.
///
/// [`MemoryResultBackend`] and `RedisResultBackend` (feature `tasks-redis`)
/// ship; implement this for any other store.
pub trait ResultBackend: Send + Sync {
    /// Store `result` under `task_id`.
    fn set_result<'a>(
        &'a self,
        task_id: &'a str,
        result: &'a TaskiqResult,
    ) -> BoxFuture<'a, Result<(), TaskQueueError>>;

    /// Whether a result is stored under `task_id`.
    fn is_result_ready<'a>(
        &'a self,
        task_id: &'a str,
    ) -> BoxFuture<'a, Result<bool, TaskQueueError>>;

    /// The result stored under `task_id`.
    ///
    /// [`TaskQueueError::Runtime`] when there is none (`ResultIsMissingError`).
    fn get_result<'a>(
        &'a self,
        task_id: &'a str,
    ) -> BoxFuture<'a, Result<TaskiqResult, TaskQueueError>>;
}

pub(crate) fn missing(task_id: &str) -> TaskQueueError {
    TaskQueueError::runtime(format!("result of task {task_id} is missing"))
}

/// Results in process memory: `TaskIQ`'s `InmemoryResultBackend`, the
/// backend of [`TaskQueue::memory`](super::TaskQueue::memory). Keeps the
/// newest [`MEMORY_MAX_STORED_RESULTS`].
#[derive(Debug, Default)]
pub struct MemoryResultBackend {
    results: Mutex<IndexMap<String, TaskiqResult>>,
}

impl MemoryResultBackend {
    /// An empty backend.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    fn results(&self) -> std::sync::MutexGuard<'_, IndexMap<String, TaskiqResult>> {
        self.results
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

impl ResultBackend for MemoryResultBackend {
    fn set_result<'a>(
        &'a self,
        task_id: &'a str,
        result: &'a TaskiqResult,
    ) -> BoxFuture<'a, Result<(), TaskQueueError>> {
        Box::pin(async move {
            let mut results = self.results();
            if results.len() >= MEMORY_MAX_STORED_RESULTS && !results.contains_key(task_id) {
                results.shift_remove_index(0);
            }
            results.insert(task_id.to_owned(), result.clone());
            Ok(())
        })
    }

    fn is_result_ready<'a>(
        &'a self,
        task_id: &'a str,
    ) -> BoxFuture<'a, Result<bool, TaskQueueError>> {
        Box::pin(async move { Ok(self.results().contains_key(task_id)) })
    }

    fn get_result<'a>(
        &'a self,
        task_id: &'a str,
    ) -> BoxFuture<'a, Result<TaskiqResult, TaskQueueError>> {
        Box::pin(async move {
            self.results()
                .get(task_id)
                .cloned()
                .ok_or_else(|| missing(task_id))
        })
    }
}

/// Results in Redis: `taskiq_redis.RedisAsyncResultBackend` as
/// `TaskQueue.redis` builds it, JSON only.
///
/// The key is `<prefix>:<task_id>` (the bare id with an empty prefix),
/// written with `SET ... EX ttl` (no expiry with `0`), and reads keep the
/// key (`keep_results=True`). Python's `"pickle"` serializer is not ported
/// (D11): reading a pickle runs code.
#[cfg(feature = "tasks-redis")]
pub struct RedisResultBackend {
    client: redis::Client,
    connection: tokio::sync::Mutex<Option<redis::aio::MultiplexedConnection>>,
    ttl_seconds: u64,
    prefix: String,
}

#[cfg(feature = "tasks-redis")]
impl fmt::Debug for RedisResultBackend {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("RedisResultBackend")
            .field("ttl_seconds", &self.ttl_seconds)
            .field("prefix", &self.prefix)
            .finish_non_exhaustive()
    }
}

#[cfg(feature = "tasks-redis")]
impl RedisResultBackend {
    /// A backend on `url` keeping results `ttl_seconds` (`0`: forever) under
    /// `prefix` (empty: the bare task id).
    ///
    /// # Errors
    ///
    /// [`TaskQueueError::Redis`] when the URL does not parse.
    pub fn new(
        url: &str,
        ttl_seconds: u64,
        prefix: impl Into<String>,
    ) -> Result<Self, TaskQueueError> {
        Ok(Self {
            client: redis::Client::open(url)?,
            connection: tokio::sync::Mutex::new(None),
            ttl_seconds,
            prefix: prefix.into(),
        })
    }

    /// The key a result of `task_id` is stored under.
    #[must_use]
    pub fn key(&self, task_id: &str) -> String {
        if self.prefix.is_empty() {
            task_id.to_owned()
        } else {
            format!("{}:{task_id}", self.prefix)
        }
    }

    async fn connection(&self) -> Result<redis::aio::MultiplexedConnection, TaskQueueError> {
        let mut slot = self.connection.lock().await;
        if let Some(connection) = slot.as_ref() {
            return Ok(connection.clone());
        }
        let connection = self.client.get_multiplexed_async_connection().await?;
        *slot = Some(connection.clone());
        Ok(connection)
    }
}

#[cfg(feature = "tasks-redis")]
impl ResultBackend for RedisResultBackend {
    fn set_result<'a>(
        &'a self,
        task_id: &'a str,
        result: &'a TaskiqResult,
    ) -> BoxFuture<'a, Result<(), TaskQueueError>> {
        Box::pin(async move {
            let mut connection = self.connection().await?;
            let mut command: redis::Cmd = redis::cmd("SET");
            command.arg(self.key(task_id)).arg(result.encode());
            if self.ttl_seconds > 0 {
                command.arg("EX").arg(self.ttl_seconds);
            }
            command.query_async::<()>(&mut connection).await?;
            Ok(())
        })
    }

    fn is_result_ready<'a>(
        &'a self,
        task_id: &'a str,
    ) -> BoxFuture<'a, Result<bool, TaskQueueError>> {
        Box::pin(async move {
            let mut connection = self.connection().await?;
            let count: i64 = redis::cmd("EXISTS")
                .arg(self.key(task_id))
                .query_async(&mut connection)
                .await?;
            Ok(count > 0)
        })
    }

    fn get_result<'a>(
        &'a self,
        task_id: &'a str,
    ) -> BoxFuture<'a, Result<TaskiqResult, TaskQueueError>> {
        Box::pin(async move {
            let mut connection = self.connection().await?;
            let stored: Option<Vec<u8>> = redis::cmd("GET")
                .arg(self.key(task_id))
                .query_async(&mut connection)
                .await?;
            TaskiqResult::decode(&stored.ok_or_else(|| missing(task_id))?)
        })
    }
}

/// Python's `round(seconds, 2)`.
pub(crate) fn round_seconds(seconds: f64) -> f64 {
    format!("{seconds:.2}").parse::<f64>().unwrap_or(seconds)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn exception_text_follows_python_str() {
        let repr = |args: Vec<Value>| ExceptionRepr::new("E".to_owned(), None, args).to_string();
        assert_eq!(repr(vec![]), "E");
        assert_eq!(repr(vec![json!("boom")]), "E: boom");
        assert_eq!(repr(vec![json!(1), json!("x")]), "E: (1, 'x')");
    }

    #[test]
    fn a_result_reads_back() {
        let result: TaskiqResult = TaskiqResult {
            error: Some(ExceptionRepr::new(
                "ValueError".to_owned(),
                Some("builtins".to_owned()),
                vec![json!("b")],
            )),
            is_err: true,
            ..TaskiqResult::empty()
        };
        assert_eq!(
            TaskiqResult::decode(result.encode().as_bytes()).ok(),
            Some(result)
        );
        assert!(TaskiqResult::decode(b"[]").is_err());
    }

    #[tokio::test]
    async fn the_memory_backend_keeps_the_newest_hundred() {
        let backend: MemoryResultBackend = MemoryResultBackend::new();
        for index in 0..=MEMORY_MAX_STORED_RESULTS {
            backend
                .set_result(&index.to_string(), &TaskiqResult::empty())
                .await
                .expect("stored");
        }
        assert_eq!(backend.results().len(), MEMORY_MAX_STORED_RESULTS);
        assert!(!backend.is_result_ready("0").await.expect("read"));
        assert!(backend.is_result_ready("1").await.expect("read"));
        backend
            .set_result("1", &TaskiqResult::empty())
            .await
            .expect("stored");
        assert!(backend.is_result_ready("2").await.expect("read"));
    }
}
