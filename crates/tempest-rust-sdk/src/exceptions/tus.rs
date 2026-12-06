//! The errors the tus resumable-upload router answers: Python's
//! `exceptions/tus.py`.
//!
//! [`make_tus_router`](crate::storage::make_tus_router) raises these so a
//! refused tus request carries the same envelope as every other SDK error,
//! and attaches `Tus-Resumable` to every one of them, as the tus 1.0.0 spec
//! asks of every response except to `OPTIONS`.

/// 412: `Tus-Resumable` is missing or names another version.
///
/// The router adds the `Tus-Version` header listing what it speaks.
#[derive(Debug, Clone, PartialEq, Eq, crate::AppException)]
#[app_exception(
    code = "TUS_VERSION_UNSUPPORTED",
    status = 412,
    message = "Unsupported tus protocol version",
    summary = "Raised when ``Tus-Resumable`` is missing or names another version.",
    details_example = r#"{"supported": ["1.0.0"]}"#
)]
pub struct TusVersionException {
    /// The versions the server speaks.
    pub supported: Vec<String>,
}

/// 404: the upload does not exist or belongs to someone else.
///
/// Both cases answer the same `404`: telling them apart would confirm to a
/// caller that an upload id it does not own is real.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, crate::AppException)]
#[app_exception(
    code = "TUS_UPLOAD_NOT_FOUND",
    status = 404,
    message = "Upload not found",
    summary = "Raised when an upload does not exist or belongs to someone else."
)]
pub struct TusUploadNotFoundException;

/// 410: an incomplete upload is past its `Upload-Expires`; the client
/// restarts from zero.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, crate::AppException)]
#[app_exception(
    code = "TUS_UPLOAD_EXPIRED",
    status = 410,
    message = "Upload expired",
    summary = "Raised when an incomplete upload is past its ``Upload-Expires``."
)]
pub struct TusUploadExpiredException;

/// 409: a `PATCH` writes at an offset the server does not hold.
///
/// `details.offset` is the stored offset, so the client continues from there
/// without a `HEAD`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, crate::AppException)]
#[app_exception(
    code = "TUS_OFFSET_MISMATCH",
    status = 409,
    message = "Upload-Offset does not match the stored offset",
    summary = "Raised when a ``PATCH`` writes at an offset the server does not hold.",
    details_example = r#"{"offset": 5242880}"#
)]
pub struct TusOffsetMismatchException {
    /// The offset the server holds.
    pub offset: u64,
}

/// 415: a `PATCH` is not `application/offset+octet-stream`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, crate::AppException)]
#[app_exception(
    code = "TUS_CONTENT_TYPE_INVALID",
    status = 415,
    message = "PATCH requires Content-Type: application/offset+octet-stream",
    summary = "Raised when a ``PATCH`` is not ``application/offset+octet-stream``."
)]
pub struct TusContentTypeException;

/// 400: a tus header is missing or malformed.
///
/// Covers `Upload-Length` and `Upload-Offset` (absent, not a non-negative
/// integer) and `Upload-Metadata` (a pair that is not base64 of UTF-8
/// text). `details.header` names the header.
#[derive(Debug, Clone, Default, PartialEq, Eq, crate::AppException)]
#[app_exception(
    code = "TUS_HEADER_INVALID",
    status = 400,
    message = "Invalid tus header",
    summary = "Raised when a tus header is missing or malformed.",
    details_example = r#"{"header": "Upload-Length"}"#
)]
pub struct TusInvalidHeaderException {
    /// The header, as the router names it.
    pub header: String,
}

/// 413: an upload or a chunk is bigger than allowed.
///
/// `Upload-Length` over the router's `max_size` (the response then carries
/// `Tus-Max-Size`), or a `PATCH` body past the declared length or past
/// `max_chunk_size`. `details.max_bytes` is the limit that was hit.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, crate::AppException)]
#[app_exception(
    code = "TUS_UPLOAD_TOO_LARGE",
    status = 413,
    message = "Upload exceeds the allowed size",
    summary = "Raised when an upload or a chunk is bigger than allowed.",
    details_example = r#"{"max_bytes": 104857600}"#
)]
pub struct TusUploadTooLargeException {
    /// The limit that was hit.
    pub max_bytes: u64,
}

/// 422: an `Idempotency-Key` is replayed with another `Upload-Length`.
///
/// Replaying the first upload would hand back the URL of a file of the
/// wrong size.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, crate::AppException)]
#[app_exception(
    code = "TUS_IDEMPOTENCY_KEY_REUSED",
    status = 422,
    message = "Idempotency-Key was already used for a different upload",
    summary = "Raised when an ``Idempotency-Key`` is replayed for another upload."
)]
pub struct TusIdempotencyKeyReusedException;

/// 409: a `PATCH` targets an upload that already has every byte.
///
/// Nothing is written and `on_complete` does not run again;
/// `details.offset` is the length.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, crate::AppException)]
#[app_exception(
    code = "TUS_UPLOAD_COMPLETED",
    status = 409,
    message = "Upload is already complete",
    summary = "Raised when a ``PATCH`` targets an upload that already has every byte.",
    details_example = r#"{"offset": 5242880}"#
)]
pub struct TusUploadCompletedException {
    /// The stored offset, equal to the length.
    pub offset: u64,
}

/// 409: another `PATCH` or `DELETE` of the upload is in progress.
///
/// Answered without reading the body, so the server never holds two bodies
/// of one upload at once.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, crate::AppException)]
#[app_exception(
    code = "TUS_UPLOAD_LOCKED",
    status = 409,
    message = "Another request is writing this upload",
    summary = "Raised when another ``PATCH`` or ``DELETE`` of the upload is in progress."
)]
pub struct TusUploadLockedException;

/// 400: a chunk other than the last is below the store's minimum.
///
/// [`S3TusStore`](crate::storage::S3TusStore) keeps one object per chunk;
/// the minimum bounds how many one upload creates.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, crate::AppException)]
#[app_exception(
    code = "TUS_CHUNK_TOO_SMALL",
    status = 400,
    message = "Chunk is smaller than the minimum this store accepts",
    summary = "Raised when a chunk other than the last is below the store's minimum.",
    details_example = r#"{"min_bytes": 65536}"#
)]
pub struct TusChunkTooSmallException {
    /// The store's minimum.
    pub min_bytes: u64,
}

/// 403: a creation would pass the caller's active-upload quota.
#[derive(Debug, Clone, Default, PartialEq, Eq, crate::AppException)]
#[app_exception(
    code = "TUS_QUOTA_EXCEEDED",
    status = 403,
    message = "Too many unfinished uploads for this caller",
    summary = "Raised when a creation would pass the caller's active-upload quota.",
    details_example = r#"{"limit": "uploads", "max": 20}"#
)]
pub struct TusQuotaExceededException {
    /// The limit hit: `"uploads"` or `"bytes"`.
    pub limit: String,
    /// Its value.
    pub max: u64,
}

/// 408: a `PATCH` body stopped arriving for longer than the read timeout.
///
/// The chunk is discarded whole, the offset stays, and the upload's lock is
/// released, so a half-open mobile connection does not hold the upload
/// until TCP gives up.
#[derive(Debug, Clone, Copy, Default, PartialEq, crate::AppException)]
#[app_exception(
    code = "TUS_BODY_READ_TIMEOUT",
    status = 408,
    message = "The chunk body stopped arriving",
    summary = "Raised when a ``PATCH`` body stops arriving for longer than the read timeout.",
    details_example = r#"{"timeout_seconds": 30.0}"#
)]
pub struct TusBodyTimeoutException {
    /// The read timeout, in seconds.
    pub timeout_seconds: f64,
}
