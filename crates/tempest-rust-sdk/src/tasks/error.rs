//! Why a task queue operation failed, and why a task failed.

use std::fmt;

use serde_json::Value;

use super::result::ExceptionRepr;
use crate::core::BoxError;

/// Why a [`TaskQueue`](super::TaskQueue) operation failed: the Python
/// exception the same call raises, with its message.
#[derive(Debug)]
pub enum TaskQueueError {
    /// Python's `ValueError`: an argument the call refuses.
    Value(String),
    /// Python's `RuntimeError`: the queue is not connected, or a call came
    /// in the wrong order.
    Runtime(String),
    /// `TaskIQ`'s `SendTaskError`: the broker refused the message, or the
    /// in-memory broker knows no task by that name.
    Send(String),
    /// The `RabbitMQ` connection or an `AMQP` operation failed.
    Amqp(lapin::Error),
    /// A Redis command failed.
    #[cfg(feature = "cache")]
    Redis(redis::RedisError),
    /// A stored result could not be read back.
    Decode(BoxError),
}

impl TaskQueueError {
    pub(crate) fn value(message: impl Into<String>) -> Self {
        Self::Value(message.into())
    }

    pub(crate) fn runtime(message: impl Into<String>) -> Self {
        Self::Runtime(message.into())
    }
}

impl fmt::Display for TaskQueueError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Value(message) | Self::Runtime(message) | Self::Send(message) => {
                formatter.write_str(message)
            }
            Self::Amqp(error) => write!(formatter, "{error}"),
            #[cfg(feature = "cache")]
            Self::Redis(error) => write!(formatter, "{error}"),
            Self::Decode(error) => write!(formatter, "{error}"),
        }
    }
}

impl std::error::Error for TaskQueueError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Amqp(error) => Some(error),
            #[cfg(feature = "cache")]
            Self::Redis(error) => Some(error),
            Self::Decode(error) => Some(error.as_ref()),
            Self::Value(_) | Self::Runtime(_) | Self::Send(_) => None,
        }
    }
}

impl From<lapin::Error> for TaskQueueError {
    fn from(error: lapin::Error) -> Self {
        Self::Amqp(error)
    }
}

#[cfg(feature = "cache")]
impl From<redis::RedisError> for TaskQueueError {
    fn from(error: redis::RedisError) -> Self {
        Self::Redis(error)
    }
}

/// Why a task body failed: the Python exception a reader of the stored
/// result sees.
///
/// The result backend stores it as `TaskIQ` stores an exception
/// (`exc_type`, `exc_message`, `exc_module`), so a Python caller's
/// `wait_result()` rebuilds a `ValueError` from [`TaskError::value_error`],
/// a `RuntimeError` from [`TaskError::runtime_error`], and so on.
#[derive(Debug, Clone, PartialEq)]
pub struct TaskError {
    repr: ExceptionRepr,
    no_result: bool,
}

impl TaskError {
    /// An exception of class `exc_type` in module `exc_module` with these
    /// arguments (Python's `exc.args`).
    #[must_use]
    pub fn new(
        exc_type: impl Into<String>,
        exc_module: impl Into<String>,
        args: Vec<Value>,
    ) -> Self {
        Self {
            repr: ExceptionRepr::new(exc_type.into(), Some(exc_module.into()), args),
            no_result: false,
        }
    }

    /// Python's `Exception(message)`.
    #[must_use]
    pub fn exception(message: impl Into<String>) -> Self {
        Self::builtin("Exception", message)
    }

    /// Python's `ValueError(message)`.
    #[must_use]
    pub fn value_error(message: impl Into<String>) -> Self {
        Self::builtin("ValueError", message)
    }

    /// Python's `RuntimeError(message)`.
    #[must_use]
    pub fn runtime_error(message: impl Into<String>) -> Self {
        Self::builtin("RuntimeError", message)
    }

    /// Python's `TimeoutError()`, what a task outliving its `timeout` label
    /// fails with.
    #[must_use]
    pub fn timeout() -> Self {
        Self::new("TimeoutError", "builtins", Vec::new())
    }

    /// `TaskIQ`'s `NoResultError`: the task ran, and nothing is stored.
    #[must_use]
    pub fn no_result() -> Self {
        Self {
            repr: ExceptionRepr::new(
                "NoResultError".to_owned(),
                Some("taskiq.exceptions".to_owned()),
                vec![Value::String("User doesn't want to set result".to_owned())],
            ),
            no_result: true,
        }
    }

    /// Any Rust error, as Python's `Exception(str(error))`.
    #[must_use]
    pub fn from_error(error: &dyn std::error::Error) -> Self {
        Self::exception(error.to_string())
    }

    fn builtin(exc_type: &str, message: impl Into<String>) -> Self {
        Self::new(exc_type, "builtins", vec![Value::String(message.into())])
    }

    /// Whether this is [`TaskError::no_result`].
    #[must_use]
    pub fn is_no_result(&self) -> bool {
        self.no_result
    }

    /// The exception as the result backend stores it.
    #[must_use]
    pub fn repr(&self) -> &ExceptionRepr {
        &self.repr
    }
}

impl fmt::Display for TaskError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}", self.repr)
    }
}

impl std::error::Error for TaskError {}

impl From<ExceptionRepr> for TaskError {
    fn from(repr: ExceptionRepr) -> Self {
        Self {
            no_result: repr.exc_type == "NoResultError",
            repr,
        }
    }
}
