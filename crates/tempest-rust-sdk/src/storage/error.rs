//! What a storage call fails with: Python's `ValueError`,
//! `LocalObjectNotFoundError`, the `StorageException` trio the S3 client
//! translates `minio`'s errors into, `StorageIntegrityException`,
//! `IntegrationDisabledException`, `FileTooLargeException`, `OSError` and
//! the privacy module's `SubjectErasureError`, closed in one enum.

use crate::exceptions::{
    AppError, AppException, FileTooLargeException, IntegrationDisabledException, StorageException,
    StorageIntegrityException, StorageObjectNotFoundException, StorageUnavailableException,
};

/// S3 codes that answer `404`: the named object is not there.
///
/// Ported from `tempest_fastapi_sdk`'s `S3_NOT_FOUND_CODES`.
pub const S3_NOT_FOUND_CODES: [&str; 3] = ["NoSuchKey", "NoSuchObject", "NoSuchVersion"];

/// S3 codes that answer `503`: the store is down or asks to retry later.
///
/// Ported from `tempest_fastapi_sdk`'s `S3_UNAVAILABLE_CODES`.
pub const S3_UNAVAILABLE_CODES: [&str; 5] = [
    "InternalError",
    "RequestTimeout",
    "ServiceUnavailable",
    "SlowDown",
    "XMinioServerNotInitialized",
];

/// Statuses of a non-S3 answer that answer `503`: what a proxy in front
/// of the store says when it is down.
///
/// Ported from `tempest_fastapi_sdk`'s `UNAVAILABLE_HTTP_STATUSES`.
pub const UNAVAILABLE_HTTP_STATUSES: [u16; 4] = [500, 502, 503, 504];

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

/// What the S3 store said when a call failed: the cause a translated
/// failure keeps for the log, never for the response.
#[derive(Debug)]
pub enum S3Cause {
    /// An S3 error document, or the error `minio` makes up for a bodiless
    /// answer.
    Answer(S3Error),
    /// An answer that is not an S3 error document (`minio`'s
    /// `ServerError` / `InvalidResponseError`), with its HTTP status.
    Status(u16, String),
    /// The connection was refused, timed out or dropped (`urllib3`'s
    /// `HTTPError`).
    Transport(String),
}

impl std::fmt::Display for S3Cause {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Answer(error) => error.fmt(formatter),
            Self::Status(_, message) | Self::Transport(message) => formatter.write_str(message),
        }
    }
}

/// A failure of the S3 store, as Python's `translate_storage_error` sorts
/// it: which [`StorageError`] variant it lands in says the status.
#[derive(Debug)]
pub struct StorageBackendError {
    /// The S3 error code (`"InvalidAccessKeyId"`, `"NoSuchKey"`...), or
    /// `None` when no S3 answer arrived. Kept out of the response body.
    pub s3_code: Option<String>,
    /// What the store said.
    pub cause: S3Cause,
}

/// Why a storage call failed.
#[derive(Debug)]
pub enum StorageError {
    /// A programming error in the arguments (Python's `ValueError`): an
    /// invalid bucket or key, an expiry out of range, a malformed option.
    /// The message is the Python one.
    Invalid(String),
    /// The object is not stored.
    NotFound(LocalObjectNotFoundError),
    /// The S3 store refused the call: Python's `StorageException`
    /// (`502`).
    Refused(StorageBackendError),
    /// The S3 store is unreachable or asks to retry later: Python's
    /// `StorageUnavailableException` (`503`).
    Unavailable(StorageBackendError),
    /// The S3 store has no such object: Python's
    /// `StorageObjectNotFoundException` (`404`).
    ObjectNotFound(StorageBackendError),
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
    /// An S3 error answer, sorted by its code: `translate_storage_error`
    /// for `minio`'s `S3Error`.
    #[must_use]
    pub fn from_s3(error: S3Error) -> Self {
        let code: Option<String> = error.code.clone();
        let failure: StorageBackendError = StorageBackendError {
            s3_code: code.clone(),
            cause: S3Cause::Answer(error),
        };
        match code.as_deref() {
            Some(code) if S3_NOT_FOUND_CODES.contains(&code) => Self::ObjectNotFound(failure),
            Some(code) if S3_UNAVAILABLE_CODES.contains(&code) => Self::Unavailable(failure),
            _ => Self::Refused(failure),
        }
    }

    /// An answer that is not an S3 error document: `503` for a status of
    /// [`UNAVAILABLE_HTTP_STATUSES`], `502` otherwise.
    #[cfg(feature = "s3")]
    pub(crate) fn from_status(status: u16, message: String) -> Self {
        let failure: StorageBackendError = StorageBackendError {
            s3_code: None,
            cause: S3Cause::Status(status, message),
        };
        if UNAVAILABLE_HTTP_STATUSES.contains(&status) {
            Self::Unavailable(failure)
        } else {
            Self::Refused(failure)
        }
    }

    /// A connection that was refused, timed out or dropped.
    #[cfg(feature = "s3")]
    pub(crate) fn transport(error: impl std::fmt::Display) -> Self {
        Self::Unavailable(StorageBackendError {
            s3_code: None,
            cause: S3Cause::Transport(error.to_string()),
        })
    }

    /// The S3 code of a translated S3 failure.
    #[must_use]
    pub fn s3_code(&self) -> Option<&str> {
        match self {
            Self::Refused(failure) | Self::Unavailable(failure) | Self::ObjectNotFound(failure) => {
                failure.s3_code.as_deref()
            }
            _ => None,
        }
    }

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
            Self::Refused(_) => write!(formatter, "502: {}", StorageException::MESSAGE),
            Self::Unavailable(_) => {
                write!(formatter, "503: {}", StorageUnavailableException::MESSAGE)
            }
            Self::ObjectNotFound(_) => {
                write!(
                    formatter,
                    "404: {}",
                    StorageObjectNotFoundException::MESSAGE
                )
            }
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
            Self::Refused(failure) | Self::Unavailable(failure) | Self::ObjectNotFound(failure) => {
                match &failure.cause {
                    S3Cause::Answer(error) => Some(error),
                    S3Cause::Status(..) | S3Cause::Transport(_) => None,
                }
            }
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
    /// `503 INTEGRATION_DISABLED`, `413 FILE_TOO_LARGE`, the S3 trio, whose
    /// `5xx` cause is logged); anything else is the logged `500` an
    /// unhandled Python exception becomes.
    fn from(error: StorageError) -> Self {
        match error {
            StorageError::Refused(failure) => {
                tracing::error!(error = %failure.cause, "storage backend refused the request");
                StorageException::default().into()
            }
            StorageError::Unavailable(failure) => {
                tracing::error!(error = %failure.cause, "storage backend unavailable");
                StorageUnavailableException::default().into()
            }
            StorageError::ObjectNotFound(_) => StorageObjectNotFoundException::default().into(),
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

#[cfg(all(test, feature = "s3"))]
mod tests {
    use super::{
        AppError, S3_NOT_FOUND_CODES, S3_UNAVAILABLE_CODES, S3Error, StorageError,
        UNAVAILABLE_HTTP_STATUSES,
    };

    fn answer(code: &str) -> StorageError {
        StorageError::from_s3(S3Error {
            status: 400,
            code: Some(code.to_owned()),
            ..S3Error::default()
        })
    }

    #[test]
    fn s3_codes_sort_as_translate_storage_error() {
        for code in S3_NOT_FOUND_CODES {
            assert!(
                matches!(answer(code), StorageError::ObjectNotFound(_)),
                "{code}"
            );
        }
        for code in S3_UNAVAILABLE_CODES {
            assert!(
                matches!(answer(code), StorageError::Unavailable(_)),
                "{code}"
            );
        }
        for code in ["NoSuchBucket", "AccessDenied", "InvalidAccessKeyId"] {
            let error: StorageError = answer(code);
            assert_eq!(error.s3_code(), Some(code));
            assert!(matches!(error, StorageError::Refused(_)), "{code}");
        }
        for status in UNAVAILABLE_HTTP_STATUSES {
            let error: StorageError = StorageError::from_status(status, String::new());
            assert!(matches!(error, StorageError::Unavailable(_)), "{status}");
        }
        assert!(matches!(
            StorageError::from_status(400, String::new()),
            StorageError::Refused(_)
        ));
        assert!(matches!(
            StorageError::transport("refused"),
            StorageError::Unavailable(_)
        ));
    }

    #[test]
    fn the_envelope_carries_no_s3_detail() {
        let error: AppError = answer("NoSuchKey").into();
        assert_eq!(error.status_code, 404);
        assert_eq!(
            error.envelope(),
            r#"{"detail":"The requested object was not found","code":"STORAGE_OBJECT_NOT_FOUND","details":{}}"#
        );
        let error: AppError = answer("AccessDenied").into();
        assert_eq!(error.status_code, 502);
        let error: AppError = answer("SlowDown").into();
        assert_eq!(error.status_code, 503);
    }
}
