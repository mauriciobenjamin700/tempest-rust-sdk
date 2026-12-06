//! What a storage call fails with: Python's `ValueError`,
//! `LocalObjectNotFoundError`, `StorageIntegrityException`,
//! `IntegrationDisabledException`, `FileTooLargeException` and `OSError`,
//! closed in one enum.

use crate::exceptions::{
    AppError, AppException, FileTooLargeException, IntegrationDisabledException,
    StorageIntegrityException,
};

/// A key that is not stored in the bucket: Python's
/// `LocalObjectNotFoundError`, a `FileNotFoundError` carrying the S3 code.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalObjectNotFoundError {
    /// The bucket that was read.
    pub bucket: String,
    /// The key that is missing.
    pub key: String,
}

impl LocalObjectNotFoundError {
    /// The S3 error code, so code written against S3 branches the same way.
    pub const CODE: &'static str = "NoSuchKey";
}

impl std::fmt::Display for LocalObjectNotFoundError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "NoSuchKey: {}/{}", self.bucket, self.key)
    }
}

impl std::error::Error for LocalObjectNotFoundError {}

/// Why a storage call failed.
#[derive(Debug)]
pub enum StorageError {
    /// A programming error in the arguments (Python's `ValueError`): an
    /// invalid bucket or key, an expiry out of range, a malformed option.
    /// The message is the Python one.
    Invalid(String),
    /// The object is not stored.
    NotFound(LocalObjectNotFoundError),
    /// The stored object failed its integrity check (`500`).
    Integrity(StorageIntegrityException),
    /// The store was built with `enabled: false` (`503`).
    Disabled(IntegrationDisabledException),
    /// A streamed payload passed its cap (`413`).
    TooLarge(FileTooLargeException),
    /// The filesystem refused (disk full, permissions, a key that needs a
    /// directory where a file is).
    Io(std::io::Error),
}

impl StorageError {
    /// The [`StorageError::Integrity`] of `reason`.
    pub(crate) fn integrity(reason: &str) -> Self {
        Self::Integrity(StorageIntegrityException::new(reason))
    }

    /// The [`StorageError::TooLarge`] of a `max_bytes` cap, with
    /// `details.max_size_bytes`.
    pub(crate) fn too_large(max_bytes: u64) -> Self {
        let mut exception: FileTooLargeException = FileTooLargeException::default();
        exception
            .details
            .insert("max_size_bytes".to_owned(), max_bytes.into());
        Self::TooLarge(exception)
    }
}

impl std::fmt::Display for StorageError {
    /// Python's `str(exc)`: the bare message of a `ValueError` or
    /// `OSError`, `"<status>: <message>"` for an `AppException`.
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Invalid(message) => formatter.write_str(message),
            Self::NotFound(error) => error.fmt(formatter),
            Self::Integrity(error) => write!(formatter, "500: {}", error.message()),
            Self::Disabled(error) => write!(formatter, "503: {}", error.message()),
            Self::TooLarge(error) => write!(formatter, "413: {}", error.message()),
            Self::Io(error) => error.fmt(formatter),
        }
    }
}

impl std::error::Error for StorageError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            _ => None,
        }
    }
}

impl From<std::io::Error> for StorageError {
    fn from(error: std::io::Error) -> Self {
        Self::Io(error)
    }
}

impl From<StorageIntegrityException> for StorageError {
    fn from(error: StorageIntegrityException) -> Self {
        Self::Integrity(error)
    }
}

impl From<StorageError> for AppError {
    /// The envelope of the exceptions (`500 STORAGE_INTEGRITY_ERROR`,
    /// `503 INTEGRATION_DISABLED`, `413 FILE_TOO_LARGE`); anything else is
    /// the logged `500` an unhandled Python exception becomes.
    fn from(error: StorageError) -> Self {
        match error {
            StorageError::Integrity(exception) => exception.into(),
            StorageError::Disabled(exception) => exception.into(),
            StorageError::TooLarge(exception) => exception.into(),
            other => {
                tracing::error!(error = %other, "storage call failed");
                Self::default()
            }
        }
    }
}
