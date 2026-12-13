//! The errors of the object stores and of the upload routes: Python's
//! `exceptions.storage` and the size half of `exceptions.upload`.
//!
//! The S3 trio ([`StorageException`], [`StorageUnavailableException`],
//! [`StorageObjectNotFoundException`]) is what a
//! [`StorageError`](crate::storage::StorageError) of the S3 client answers:
//! the body carries neither the bucket, the key, the endpoint nor the S3
//! message.

use super::http::generic_exception;
use crate::exceptions::{AppException, Details, MessageParams};

/// 500: an encrypted object failed its integrity check.
///
/// The local store built with encryption keys raises it instead of
/// returning bytes it could not authenticate: a block whose tag does not
/// verify (wrong key, a byte changed on disk, a block moved, a file copied
/// to another key), a file cut short, a header it cannot parse, a key id it
/// does not hold, or a plaintext file while plaintext reads are off.
///
/// The response carries `details.reason` only, never the bucket, the key or
/// any byte of the file.
///
/// ```
/// use tempest_rust_sdk::{AppError, StorageIntegrityException};
///
/// let error: AppError = StorageIntegrityException::new("authentication").into();
/// assert_eq!(error.status_code, 500);
/// assert_eq!(
///     error.envelope(),
///     r#"{"detail":"The stored object failed its integrity check","code":"STORAGE_INTEGRITY_ERROR","details":{"reason":"authentication"}}"#,
/// );
/// ```
#[derive(Debug, Clone, PartialEq, Eq, crate::AppException)]
#[app_exception(
    code = "STORAGE_INTEGRITY_ERROR",
    status = 500,
    message = "The stored object failed its integrity check",
    summary = "Raised when an encrypted object cannot be authenticated or parsed.",
    details_example = r#"{"reason": "authentication"}"#
)]
pub struct StorageIntegrityException {
    /// Which check failed: `"authentication"`, `"format"`, `"unknown_key"`
    /// or `"plaintext"`.
    pub reason: String,
}

impl StorageIntegrityException {
    /// The exception for `reason`.
    #[must_use]
    pub fn new(reason: impl Into<String>) -> Self {
        Self {
            reason: reason.into(),
        }
    }
}

generic_exception!(
    /// 413: an uploaded file is larger than the limit.
    FileTooLargeException,
    413,
    "FILE_TOO_LARGE",
    "File too large",
    "Raised when an uploaded file exceeds the configured size limit."
);

generic_exception!(
    /// 400: an uploaded file is smaller than the signed minimum.
    FileTooSmallException,
    400,
    "FILE_TOO_SMALL",
    "File too small",
    "Raised when an uploaded file is below the signed minimum size."
);

generic_exception!(
    /// 502: the object store answered and refused the call.
    ///
    /// A rejected credential (`InvalidAccessKeyId`,
    /// `SignatureDoesNotMatch`), a policy that denies the call
    /// (`AccessDenied`), a configured bucket that does not exist
    /// (`NoSuchBucket`) or any other S3 code that is neither "try later"
    /// nor a missing object.
    ///
    /// ```
    /// use tempest_rust_sdk::{AppError, StorageException};
    ///
    /// let error: AppError = StorageException::default().into();
    /// assert_eq!(error.status_code, 502);
    /// assert_eq!(error.code, "STORAGE_ERROR");
    /// ```
    StorageException,
    502,
    "STORAGE_ERROR",
    "The storage backend refused the request",
    "Raised when the object store refuses or fails an operation."
);

generic_exception!(
    /// 503: the object store cannot be reached or asks to retry later.
    ///
    /// The connection is refused, times out or drops, the store answers a
    /// `500`/`502`/`503`/`504` that is not an S3 error document, or an S3
    /// code of [`S3_UNAVAILABLE_CODES`](crate::storage::S3_UNAVAILABLE_CODES).
    StorageUnavailableException,
    503,
    "STORAGE_UNAVAILABLE",
    "The storage backend is unavailable; try again later",
    "Raised when the object store cannot be reached or is overloaded."
);

generic_exception!(
    /// 404: the object a call names is not in the bucket.
    ///
    /// The S3 codes of [`S3_NOT_FOUND_CODES`](crate::storage::S3_NOT_FOUND_CODES).
    /// A missing **bucket** is a [`StorageException`].
    StorageObjectNotFoundException,
    404,
    "STORAGE_OBJECT_NOT_FOUND",
    "The requested object was not found",
    "Raised when the object a call names is not in the bucket."
);
