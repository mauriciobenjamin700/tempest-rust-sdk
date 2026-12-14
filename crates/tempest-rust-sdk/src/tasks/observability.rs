//! Retries and dead letters: Python's `tempest_fastapi_sdk.tasks.observability`.

use serde_json::{Map, Value};

use super::error::TaskError;
use super::labels::{LabelValue, Labels, label_flag};
use crate::core::BoxFuture;

/// How a task is retried: Python's `RetryPolicy`, carried as the labels
/// `TaskIQ`'s retry middleware reads.
///
/// Needs [`TaskQueue::enable_retries`](super::TaskQueue::enable_retries)
/// to take effect.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RetryPolicy {
    /// Total attempts before giving up (`max_retries`). Default `3`.
    pub max_retries: i64,
    /// Whether a failure is retried at all (`retry_on_error`). Default
    /// `true`.
    pub on_error: bool,
}

impl Default for RetryPolicy {
    fn default() -> Self {
        Self {
            max_retries: 3,
            on_error: true,
        }
    }
}

impl RetryPolicy {
    /// `{"retry_on_error": on_error, "max_retries": max_retries}`.
    #[must_use]
    pub fn as_labels(&self) -> Labels {
        let mut labels: Labels = Labels::with_capacity(2);
        labels.insert("retry_on_error".to_owned(), LabelValue::Bool(self.on_error));
        labels.insert("max_retries".to_owned(), LabelValue::Int(self.max_retries));
        labels
    }
}

/// A task call that failed for the last time: Python's `DeadLetter`.
#[derive(Debug, Clone, PartialEq)]
pub struct DeadLetter {
    /// The registered task name.
    pub task_name: String,
    /// The failed invocation's id.
    pub task_id: String,
    /// What the last attempt raised.
    pub exception: TaskError,
    /// Attempts made.
    pub retries: i64,
    /// Positional arguments of the call.
    pub args: Vec<Value>,
    /// Keyword arguments of the call.
    pub kwargs: Map<String, Value>,
}

/// The [`TaskError`] of a message naming a task this worker has not
/// registered: Python's `UnknownTaskError`, a `LookupError` whose message
/// names the task.
///
/// A dead-letter sink receives it, with `retries` `0`, for each such
/// message; the usual causes are a task renamed or removed in a deploy
/// while old messages were still queued, or a producer on a newer version
/// than the worker.
#[must_use]
pub fn unknown_task_error(task_name: &str) -> TaskError {
    TaskError::new(
        UNKNOWN_TASK_ERROR,
        "tempest_fastapi_sdk.tasks.undeliverable",
        vec![Value::String(format!(
            "task {} is not registered on this worker; was it renamed, removed, or not \
             imported by the worker module?",
            crate::python::repr_str(task_name)
        ))],
    )
}

/// The class name of [`unknown_task_error`].
pub const UNKNOWN_TASK_ERROR: &str = "UnknownTaskError";

/// Where terminally failed tasks go: Python's `DeadLetterSink`.
///
/// Called at most once per invocation, after the retries (if any) ran out.
/// An `Err` is logged and swallowed, so a broken sink never stops the
/// worker. A closure `Fn(DeadLetter) -> Future` implements it.
pub trait DeadLetterSink: Send + Sync {
    /// Handle one dead letter.
    fn send(&self, dead_letter: DeadLetter) -> BoxFuture<'_, Result<(), crate::core::BoxError>>;
}

impl<F, Fut> DeadLetterSink for F
where
    F: Fn(DeadLetter) -> Fut + Send + Sync,
    Fut: std::future::Future<Output = Result<(), crate::core::BoxError>> + Send + 'static,
{
    fn send(&self, dead_letter: DeadLetter) -> BoxFuture<'_, Result<(), crate::core::BoxError>> {
        Box::pin(self(dead_letter))
    }
}

/// Whether a failing task will not run again: Python's
/// `_is_terminal_failure`, the retry middleware's decision.
///
/// Terminal when retries are off; otherwise once `_retries + 1` reaches
/// `max_retries` (`default_max_retries` when the task sets none).
#[must_use]
pub fn is_terminal_failure(labels: &Labels, default_max_retries: i64) -> bool {
    if !label_flag(labels.get("retry_on_error")).unwrap_or(false) {
        return true;
    }
    attempt(labels) >= max_retries(labels, default_max_retries)
}

/// `int(labels.get("_retries", 0)) + 1`.
pub(crate) fn attempt(labels: &Labels) -> i64 {
    labels
        .get("_retries")
        .and_then(LabelValue::as_int)
        .unwrap_or(0)
        + 1
}

/// `int(labels.get("max_retries", default))`.
pub(crate) fn max_retries(labels: &Labels, default_max_retries: i64) -> i64 {
    labels
        .get("max_retries")
        .and_then(LabelValue::as_int)
        .unwrap_or(default_max_retries)
}

/// One registered task's declared shape: Python's `TaskInfo`.
#[derive(Debug, Clone, PartialEq)]
pub struct TaskInfo {
    /// The registered task name.
    pub name: String,
    /// The schedule entries; empty for an on-demand task.
    pub schedule: Vec<super::ScheduleEntry>,
    /// Whether the task opts into retries: `bool()` of its
    /// `retry_on_error` label.
    pub retry_on_error: bool,
    /// The `max_retries` label, when the task set one.
    pub max_retries: Option<i64>,
}

/// Every task registered on `queue`, sorted by name: Python's
/// `task_inventory`. Reads the declared task set, no live queue state.
#[must_use]
pub fn task_inventory(queue: &super::TaskQueue) -> Vec<TaskInfo> {
    let tasks = super::queue::read(&queue.inner.tasks);
    let mut infos: Vec<TaskInfo> = tasks
        .iter()
        .map(|(name, registered)| TaskInfo {
            name: name.clone(),
            schedule: registered.schedule.clone(),
            retry_on_error: registered
                .labels
                .get("retry_on_error")
                .is_some_and(python_bool),
            max_retries: registered.labels.get("max_retries").and_then(python_int),
        })
        .collect();
    infos.sort_by(|left, right| left.name.cmp(&right.name));
    infos
}

/// Python's `bool(value)` of a label.
fn python_bool(value: &LabelValue) -> bool {
    match value {
        LabelValue::Str(text) | LabelValue::Repr(text) => !text.is_empty(),
        other => label_flag(Some(other)).unwrap_or(false),
    }
}

/// Python's `int(value)` of a label, `None` where `int()` would raise.
fn python_int(value: &LabelValue) -> Option<i64> {
    match value {
        LabelValue::Int(number) => Some(*number),
        LabelValue::Bool(flag) => Some(i64::from(*flag)),
        #[expect(
            clippy::cast_possible_truncation,
            reason = "Python's int() truncates a float toward zero"
        )]
        LabelValue::Float(number) => Some(number.trunc() as i64),
        LabelValue::Str(text) => text.trim().parse().ok(),
        _ => None,
    }
}
