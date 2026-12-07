//! What a storage call fails with: Python's `ValueError`,
//! `LocalObjectNotFoundError`, `minio`'s `S3Error`,
//! `StorageIntegrityException`, `IntegrationDisabledException`,
//! `FileTooLargeException`, `OSError` and the privacy module's
//! `SubjectErasureError`, closed in one enum.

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

/// An error response of an S3-compatible store: `minio`'s `S3Error`.
///
/// The fields are the ones of the XML error body (`Code`, `Message`,
/// `Resource`, `RequestId`, `HostId`, `BucketName`, `Key`), or the ones
/// `minio` makes up for a bodiless answer (`NoSuchKey` for a `HEAD` of a
/// missing object).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct S3Error {
    /// HTTP status of the answer.
    pub status: u16,
    /// The S3 error code: `NoSuchKey`, `NoSuchBucket`, `AccessDenied`, ...
    pub code: Option<String>,
    /// Human-readable message.
    pub message: Option<String>,
    /// The resource the store names.
    pub resource: Option<String>,
    /// The store's request id.
    pub request_id: Option<String>,
    /// The store's host id.
    pub host_id: Option<String>,
    /// The bucket of the failed call.
    pub bucket_name: Option<String>,
    /// The object key of the failed call.
    pub object_name: Option<String>,
}

impl std::fmt::Display for S3Error {
    /// `str(S3Error)`: `S3 operation failed; code: ..., message: ...`.
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        fn or_none(value: Option<&String>) -> &str {
            value.map_or("None", String::as_str)
        }
        write!(
            formatter,
            "S3 operation failed; code: {}, message: {}, resource: {}, request_id: {}, host_id: {}",
            or_none(self.code.as_ref()),
            or_none(self.message.as_ref()),
            or_none(self.resource.as_ref()),
            or_none(self.request_id.as_ref()),
            or_none(self.host_id.as_ref()),
        )?;
        if let Some(bucket) = self
            .bucket_name
            .as_ref()
            .filter(|bucket| !bucket.is_empty())
        {
            write!(formatter, ", bucket_name: {bucket}")?;
        }
        if let Some(object) = self
            .object_name
            .as_ref()
            .filter(|object| !object.is_empty())
        {
            write!(formatter, ", object_name: {object}")?;
        }
        Ok(())
    }
}

impl std::error::Error for S3Error {}

/// Why a storage call failed.
#[derive(Debug)]
pub enum StorageError {
    /// A programming error in the arguments (Python's `ValueError`): an
    /// invalid bucket or key, an expiry out of range, a malformed option.
    /// The message is the Python one.
    Invalid(String),
    /// The object is not stored.
    NotFound(LocalObjectNotFoundError),
    /// The S3-compatible store answered with an error.
    S3(S3Error),
    /// The stored object failed its integrity check (`500`).
    Integrity(StorageIntegrityException),
    /// The store was built with `enabled: false` (`503`).
    Disabled(IntegrationDisabledException),
    /// A streamed payload passed its cap (`413`).
    TooLarge(FileTooLargeException),
    /// The filesystem refused (disk full, permissions, a key that needs a
    /// directory where a file is).
    Io(std::io::Error),
    /// The store refused to delete some of a data subject's objects
    /// ([`SubjectObjectStorage::delete_all`](crate::privacy::SubjectObjectStorage::delete_all)).
    SubjectErasure(crate::privacy::SubjectErasureError),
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
            Self::S3(error) => error.fmt(formatter),
            Self::Integrity(error) => write!(formatter, "500: {}", error.message()),
            Self::Disabled(error) => write!(formatter, "503: {}", error.message()),
            Self::TooLarge(error) => write!(formatter, "413: {}", error.message()),
            Self::Io(error) => error.fmt(formatter),
            Self::SubjectErasure(error) => error.fmt(formatter),
        }
    }
}

impl std::error::Error for StorageError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            Self::S3(error) => Some(error),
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
