//! The errors of the object stores and of the upload routes: Python's
//! `exceptions.storage` and `exceptions.upload`.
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
    /// 413: a request body read into memory passed its ceiling. Python makes
    /// it a subclass of [`FileTooLargeException`].
    UploadTooLargeException,
    413,
    "UPLOAD_TOO_LARGE",
    "Upload too large",
    "Raised when ``read_upload_capped`` stops at its byte ceiling."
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
    /// 415: an uploaded file's type is not accepted.
    InvalidFileTypeException,
    415,
    "INVALID_FILE_TYPE",
    "Invalid file type",
    "Raised when an uploaded file's extension or MIME is not allowed."
);

/// 501: the upload backend cannot mint a presigned URL.
///
/// Google Drive serves a file to callers holding a Drive permission, never
/// through a temporary signed link, so its backend answers this instead of
/// a permanent link a caller would treat as one that expires.
///
/// ```
/// use tempest_rust_sdk::{AppError, PresignedUrlUnsupportedException};
///
/// let error: AppError = PresignedUrlUnsupportedException::new("google_drive").into();
/// assert_eq!(error.status_code, 501);
/// assert_eq!(
///     error.envelope(),
///     r#"{"detail":"This storage backend cannot mint presigned URLs","code":"PRESIGNED_URL_UNSUPPORTED","details":{"backend":"google_drive"}}"#,
/// );
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PresignedUrlUnsupportedException {
    /// The backend that refused, such as `"google_drive"`.
    pub backend: String,
    /// Overrides the message.
    pub message: Option<String>,
}

impl PresignedUrlUnsupportedException {
    /// The exception for `backend`, with the default message.
    #[must_use]
    pub fn new(backend: impl Into<String>) -> Self {
        Self {
            backend: backend.into(),
            message: None,
        }
    }
}

impl AppException for PresignedUrlUnsupportedException {
    const STATUS_CODE: u16 = 501;
    const CODE: &'static str = "PRESIGNED_URL_UNSUPPORTED";
    const MESSAGE: &'static str = "This storage backend cannot mint presigned URLs";
    const SUMMARY: &'static str = "Raised by an upload backend that cannot mint a presigned URL.";

    fn details_example() -> Details {
        Self::new("google_drive").details()
    }

    fn message(&self) -> String {
        self.message
            .clone()
            .unwrap_or_else(|| Self::MESSAGE.to_owned())
    }

    fn details(&self) -> Details {
        let mut details: Details = Details::new();
        details.insert("backend".to_owned(), self.backend.clone().into());
        details
    }
}

impl std::fmt::Display for PresignedUrlUnsupportedException {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&AppException::message(self))
    }
}

impl std::error::Error for PresignedUrlUnsupportedException {}

impl axum::response::IntoResponse for PresignedUrlUnsupportedException {
    fn into_response(self) -> axum::response::Response {
        crate::exceptions::AppError::from(self).into_response()
    }
}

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
