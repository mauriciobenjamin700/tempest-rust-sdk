//! What the Google Drive backend fails with.

use std::fmt;

use crate::core::BoxError;
use crate::exceptions::{
    AppError, FileTooLargeException, GoogleDriveException, GoogleDriveFolderNotFoundException,
    InvalidFileTypeException, ValidationException,
};

/// A backend, client or credential that cannot be built. No variant quotes
/// the key.
#[derive(Debug)]
#[non_exhaustive]
pub enum GoogleDriveConfigError {
    /// Python's `ValueError`, with its message.
    Invalid(String),
    /// The key file cannot be read: Python's `OSError`.
    Io(std::io::Error),
}

impl GoogleDriveConfigError {
    pub(super) fn invalid(message: impl Into<String>) -> Self {
        Self::Invalid(message.into())
    }
}

impl fmt::Display for GoogleDriveConfigError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid(message) => formatter.write_str(message),
            Self::Io(error) => error.fmt(formatter),
        }
    }
}

impl std::error::Error for GoogleDriveConfigError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            Self::Invalid(_) => None,
        }
    }
}

/// Why a Google Drive storage call failed. Each variant is the exception
/// Python raises, and converts into the same [`AppError`].
#[derive(Debug)]
#[non_exhaustive]
pub enum GoogleDriveError {
    /// Drive or the token endpoint refused the call (`502`).
    Drive(GoogleDriveException),
    /// The configured folder is missing or not shared (`502`).
    FolderNotFound(GoogleDriveFolderNotFoundException),
    /// The key or a metadata property is too long for Drive (`422`).
    Validation(ValidationException),
    /// The validator refused the first chunk (`415`).
    InvalidFileType(InvalidFileTypeException),
    /// The stream passed `max_size_bytes` (`413`).
    FileTooLarge(FileTooLargeException),
    /// The metadata sets the reserved key property (Python's `ValueError`).
    ReservedMetadata(String),
    /// The caller's own stream failed; an [`AppError`] in it is kept by the
    /// conversion into [`AppError`].
    Source(BoxError),
}

impl GoogleDriveError {
    /// The Drive exception of a [`Drive`](Self::Drive) failure.
    #[must_use]
    pub const fn drive(&self) -> Option<&GoogleDriveException> {
        match self {
            Self::Drive(error) => Some(error),
            _ => None,
        }
    }
}

impl fmt::Display for GoogleDriveError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Drive(error) => error.fmt(formatter),
            Self::FolderNotFound(error) => error.fmt(formatter),
            Self::Validation(error) => error.fmt(formatter),
            Self::InvalidFileType(error) => error.fmt(formatter),
            Self::FileTooLarge(error) => error.fmt(formatter),
            Self::ReservedMetadata(message) => formatter.write_str(message),
            Self::Source(error) => error.fmt(formatter),
        }
    }
}

impl std::error::Error for GoogleDriveError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Source(error) => Some(error.as_ref()),
            _ => None,
        }
    }
}

impl From<GoogleDriveException> for GoogleDriveError {
    fn from(error: GoogleDriveException) -> Self {
        Self::Drive(error)
    }
}

/// The error an `axum` body stream wrapped (once per body layer), or
/// `error` itself.
fn unwrap_body_error(mut error: BoxError) -> BoxError {
    loop {
        match error.downcast::<axum::Error>() {
            Ok(wrapped) => error = wrapped.into_inner(),
            Err(error) => return error,
        }
    }
}

impl From<GoogleDriveError> for AppError {
    fn from(error: GoogleDriveError) -> Self {
        match error {
            GoogleDriveError::Drive(error) => error.into(),
            GoogleDriveError::FolderNotFound(error) => error.into(),
            GoogleDriveError::Validation(error) => error.into(),
            GoogleDriveError::InvalidFileType(error) => error.into(),
            GoogleDriveError::FileTooLarge(error) => error.into(),
            GoogleDriveError::ReservedMetadata(message) => {
                tracing::error!(error = %message, "Google Drive upload failed");
                Self::default()
            }
            GoogleDriveError::Source(error) => match unwrap_body_error(error).downcast::<Self>() {
                Ok(error) => *error,
                Err(error) => {
                    tracing::error!(error = %error, "Google Drive upload source failed");
                    Self::default()
                }
            },
        }
    }
}

impl axum::response::IntoResponse for GoogleDriveError {
    fn into_response(self) -> axum::response::Response {
        AppError::from(self).into_response()
    }
}
