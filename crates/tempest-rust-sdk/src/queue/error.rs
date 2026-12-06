//! Why a queue operation failed: Python's exceptions, one variant each.

use std::fmt;

use crate::core::BoxError;
use crate::exceptions::AppError;

/// A [`QueueSpec`](super::QueueSpec) asks for something the transport
/// cannot do: Python's `UnsupportedTopologyError`.
///
/// Raised where the queue is bound ([`MessageBroker::on`](super::MessageBroker::on),
/// [`MessageBroker::register`](super::MessageBroker::register),
/// [`MessageBroker::publisher_for`](super::MessageBroker::publisher_for)),
/// which is startup, not per message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnsupportedTopologyError {
    message: String,
}

impl UnsupportedTopologyError {
    pub(crate) fn new(message: String) -> Self {
        Self { message }
    }

    /// The message, as Python's `str(exc)` writes it.
    #[must_use]
    pub fn message(&self) -> &str {
        &self.message
    }
}

impl fmt::Display for UnsupportedTopologyError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for UnsupportedTopologyError {}

/// Why a queue operation failed.
///
/// Each variant is the Python exception the same call raises, with its
/// message, so `to_string()` reads the same in both SDKs.
#[derive(Debug)]
pub enum QueueError {
    /// Python's `UnsupportedTopologyError`.
    UnsupportedTopology(UnsupportedTopologyError),
    /// Python's `ValueError`: an argument the call refuses.
    Value(String),
    /// Python's `RuntimeError`: the broker is not connected.
    Runtime(String),
    /// Python's `NotImplementedError`: the transport has no such concept.
    NotImplemented(String),
    /// The broker refused an operation or the connection failed: the
    /// `aiormq` exceptions in Python.
    Amqp(lapin::Error),
    /// A message could not be encoded for publishing.
    Encode(BoxError),
}

impl QueueError {
    pub(crate) fn value(message: impl Into<String>) -> Self {
        Self::Value(message.into())
    }

    pub(crate) fn unsupported(message: String) -> Self {
        Self::UnsupportedTopology(UnsupportedTopologyError::new(message))
    }
}

impl fmt::Display for QueueError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnsupportedTopology(error) => write!(formatter, "{error}"),
            Self::Value(message) | Self::Runtime(message) | Self::NotImplemented(message) => {
                formatter.write_str(message)
            }
            Self::Amqp(error) => write!(formatter, "{error}"),
            Self::Encode(error) => write!(formatter, "{error}"),
        }
    }
}

impl std::error::Error for QueueError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::UnsupportedTopology(error) => Some(error),
            Self::Amqp(error) => Some(error),
            Self::Encode(error) => Some(error.as_ref()),
            Self::Value(_) | Self::Runtime(_) | Self::NotImplemented(_) => None,
        }
    }
}

impl From<lapin::Error> for QueueError {
    fn from(error: lapin::Error) -> Self {
        Self::Amqp(error)
    }
}

impl From<UnsupportedTopologyError> for QueueError {
    fn from(error: UnsupportedTopologyError) -> Self {
        Self::UnsupportedTopology(error)
    }
}

impl From<QueueError> for AppError {
    /// A `500`, as the unhandled exception is in Python; the cause goes to
    /// the log, never to the response.
    fn from(error: QueueError) -> Self {
        tracing::error!(error = %error, "queue operation failed");
        Self::default()
    }
}
