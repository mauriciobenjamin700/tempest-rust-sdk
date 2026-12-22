//! The error of the RAG layer.

use std::error::Error;
use std::fmt;

use crate::core::BoxError;
use crate::exceptions::AppError;
use crate::genai::GenAiError;

/// Why a RAG call failed.
///
/// `Display` and `Debug` never show a query, a page body or a credential.
/// Turned into an [`AppError`] it is a logged `500`, as [`GenAiError`].
///
/// The traits a service implements (an embedder, a store, a reranker, a web
/// search) fail with [`GenAiError`], and what they return arrives here whole
/// in [`GenAi`](Self::GenAi):
///
/// ```
/// use tempest_rust_sdk::genai::rag::RagError;
/// use tempest_rust_sdk::genai::{GenAiError, HostedErrorKind};
///
/// fn worth_repeating(error: &RagError) -> bool {
///     match error {
///         RagError::GenAi(GenAiError::Hosted(hosted)) => {
///             matches!(hosted.kind, HostedErrorKind::RateLimit | HostedErrorKind::Server)
///         }
///         _ => false,
///     }
/// }
/// # assert!(!worth_repeating(&RagError::Invalid("x".to_owned())));
/// ```
#[non_exhaustive]
pub enum RagError {
    /// An argument out of its domain: Python's `ValueError`, with the same
    /// message.
    Invalid(String),
    /// A backend that answered something unusable, or lacks what was asked:
    /// Python's `RuntimeError`.
    Failed(String),
    /// The embedder, the reranker, the store or the web search failed: the
    /// exception Python lets through, with its type.
    GenAi(GenAiError),
    /// The database failed. The source is the driver's error.
    Database(BoxError),
}

impl fmt::Display for RagError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid(message) | Self::Failed(message) => formatter.write_str(message),
            Self::GenAi(error) => error.fmt(formatter),
            Self::Database(error) => error.fmt(formatter),
        }
    }
}

impl fmt::Debug for RagError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid(message) => formatter.debug_tuple("Invalid").field(message).finish(),
            Self::Failed(message) => formatter.debug_tuple("Failed").field(message).finish(),
            Self::GenAi(error) => formatter.debug_tuple("GenAi").field(error).finish(),
            Self::Database(error) => formatter
                .debug_tuple("Database")
                .field(&error.to_string())
                .finish(),
        }
    }
}

impl Error for RagError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::GenAi(error) => error.source(),
            Self::Database(error) => Some(error.as_ref()),
            Self::Invalid(_) | Self::Failed(_) => None,
        }
    }
}

impl From<GenAiError> for RagError {
    /// A [`RagError`] that crossed a trait boundary comes back as itself;
    /// anything else is [`GenAi`](Self::GenAi).
    fn from(error: GenAiError) -> Self {
        match error {
            GenAiError::Invalid(message) => Self::Invalid(message),
            GenAiError::Failed(source) => match source.downcast::<Self>() {
                Ok(own) => *own,
                Err(other) => Self::GenAi(GenAiError::Failed(other)),
            },
            other => Self::GenAi(other),
        }
    }
}

impl From<RagError> for GenAiError {
    /// How the SDK's own stores and retrievers answer through the traits of
    /// `genai`: what came from there leaves as it was.
    fn from(error: RagError) -> Self {
        match error {
            RagError::Invalid(message) => Self::Invalid(message),
            RagError::GenAi(error) => error,
            other => Self::Failed(Box::new(other)),
        }
    }
}

#[cfg(feature = "db")]
impl From<sea_orm::DbErr> for RagError {
    fn from(error: sea_orm::DbErr) -> Self {
        Self::Database(Box::new(error))
    }
}

impl From<RagError> for AppError {
    fn from(error: RagError) -> Self {
        match error {
            RagError::GenAi(error) => error.into(),
            other => {
                tracing::error!(error = %other, "retrieval failed");
                Self::default()
            }
        }
    }
}

impl axum::response::IntoResponse for RagError {
    fn into_response(self) -> axum::response::Response {
        AppError::from(self).into_response()
    }
}

/// An [`RagError::Invalid`] with `message`.
pub(super) fn invalid(message: impl Into<String>) -> RagError {
    RagError::Invalid(message.into())
}
