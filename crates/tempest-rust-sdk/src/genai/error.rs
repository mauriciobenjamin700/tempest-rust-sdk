//! Why a generation failed.

use std::fmt;

use super::hosted::HostedApiError;
use super::structured::StructuredFormatError;
use crate::core::BoxError;
use crate::exceptions::AppError;
use crate::schemas::{Loc, ValidateError};

/// Why a generation failed: the exceptions Python lets propagate, as one
/// closed type.
///
/// `Display` and `Debug` never show the prompt, the reply or a key. Turned
/// into an [`AppError`] it is a logged `500`, as an unhandled exception in
/// Python; the log line leaves the provider's message out. The exception is
/// [`Refused`](Self::Refused), which keeps its own status.
#[non_exhaustive]
pub enum GenAiError {
    /// An argument the call refuses, before anything is sent: Python's
    /// `ValueError` and `TypeError`.
    Invalid(String),
    /// The reply holds no JSON to read: Python's `ValueError`.
    NoJson(&'static str),
    /// The reply is JSON that does not satisfy the schema:
    /// `pydantic.ValidationError`. The items carry the refused values,
    /// which `Display` and `Debug` leave out.
    Schema(ValidateError),
    /// No attempt of
    /// [`generate_structured_list`](super::generate_structured_list)
    /// produced a list.
    Format(StructuredFormatError),
    /// The provider answered an error status, or an error inside the
    /// stream.
    Hosted(Box<HostedApiError>),
    /// The Ollama daemon answered an error, or something that is not a
    /// reply.
    #[cfg(feature = "genai-ollama")]
    Ollama(Box<super::ollama::OllamaError>),
    /// The input was refused, by the backend or before anything was sent (a
    /// voice it does not have, audio it cannot read, a file too large):
    /// Python's `ValidationException` and `FileTooLargeException`. As an
    /// [`AppError`] it is the one inside, a `422` or a `413`, not logged.
    Refused(Box<AppError>),
    /// Anything else: a timeout, a connection that failed or broke. The
    /// source is the original error.
    Failed(BoxError),
}

/// `loc: type` of each validation error, without the refused values.
fn schema_summary(error: &ValidateError) -> String {
    match error {
        ValidateError::Fields(items) => {
            let lines: Vec<String> = items
                .iter()
                .map(|item| {
                    let path: Vec<String> = item
                        .loc
                        .iter()
                        .map(|step| match step {
                            Loc::Key(key) => key.clone(),
                            Loc::Index(index) => index.to_string(),
                        })
                        .collect();
                    format!("{} ({})", path.join("."), item.error_type)
                })
                .collect();
            format!(
                "{} validation error(s) in the model output: {}",
                items.len(),
                lines.join(", ")
            )
        }
        ValidateError::App(_) => "the model output was refused by a validator".to_owned(),
    }
}

impl fmt::Display for GenAiError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid(message) => formatter.write_str(message),
            Self::NoJson(message) => formatter.write_str(message),
            Self::Schema(error) => formatter.write_str(&schema_summary(error)),
            Self::Format(error) => error.fmt(formatter),
            Self::Hosted(error) => error.fmt(formatter),
            #[cfg(feature = "genai-ollama")]
            Self::Ollama(error) => error.fmt(formatter),
            Self::Refused(error) => error.fmt(formatter),
            Self::Failed(error) => write!(formatter, "generation failed: {error}"),
        }
    }
}

impl fmt::Debug for GenAiError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid(message) => formatter.debug_tuple("Invalid").field(message).finish(),
            Self::NoJson(message) => formatter.debug_tuple("NoJson").field(message).finish(),
            Self::Schema(error) => formatter
                .debug_tuple("Schema")
                .field(&schema_summary(error))
                .finish(),
            Self::Format(error) => formatter.debug_tuple("Format").field(error).finish(),
            Self::Hosted(error) => formatter.debug_tuple("Hosted").field(error).finish(),
            #[cfg(feature = "genai-ollama")]
            Self::Ollama(error) => formatter.debug_tuple("Ollama").field(error).finish(),
            Self::Refused(error) => formatter
                .debug_struct("Refused")
                .field("status_code", &error.status_code)
                .field("message", &error.message)
                .finish(),
            Self::Failed(error) => formatter
                .debug_tuple("Failed")
                .field(&error.to_string())
                .finish(),
        }
    }
}

impl std::error::Error for GenAiError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Format(error) => Some(error),
            Self::Hosted(error) => Some(error.as_ref()),
            #[cfg(feature = "genai-ollama")]
            Self::Ollama(error) => Some(error.as_ref()),
            Self::Refused(error) => Some(error.as_ref()),
            Self::Failed(error) => Some(error.as_ref()),
            _ => None,
        }
    }
}

impl From<HostedApiError> for GenAiError {
    fn from(error: HostedApiError) -> Self {
        Self::Hosted(Box::new(error))
    }
}

impl From<StructuredFormatError> for GenAiError {
    fn from(error: StructuredFormatError) -> Self {
        Self::Format(error)
    }
}

impl From<GenAiError> for AppError {
    fn from(error: GenAiError) -> Self {
        let error: GenAiError = match error {
            GenAiError::Refused(refusal) => return *refusal,
            other => other,
        };
        #[cfg(feature = "genai-ollama")]
        if let GenAiError::Ollama(ollama) = &error {
            tracing::error!(
                provider = "ollama",
                model = ollama.model,
                kind = ?ollama.kind,
                "generation failed"
            );
            return Self::default();
        }
        if let GenAiError::Hosted(hosted) = &error {
            tracing::error!(
                provider = hosted.provider,
                status = hosted.status_code,
                error_type = hosted.error_type,
                request_id = hosted.request_id,
                "generation failed"
            );
        } else {
            tracing::error!(error = %error, "generation failed");
        }
        Self::default()
    }
}

impl axum::response::IntoResponse for GenAiError {
    fn into_response(self) -> axum::response::Response {
        AppError::from(self).into_response()
    }
}
