//! The errors of the object stores and of the upload routes: Python's
//! `exceptions.storage` and the size half of `exceptions.upload`.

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
