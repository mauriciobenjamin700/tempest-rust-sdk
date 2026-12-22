//! Object storage on the local disk, with encryption at rest and signed
//! links to the app's own routes, and (feature `s3`) on an
//! S3-compatible store, plus the tus resumable-upload server: Python's
//! `tempest_fastapi_sdk.storage`.

mod crypto;
mod download;
mod error;
mod local;
mod router;
#[cfg(feature = "s3")]
mod s3;
mod stream;
mod tus;

pub use crate::api::http_cache::{
    ByteRange, RangeNotSatisfiableError, etag_matches, format_http_date, if_range_allows,
    is_not_modified, parse_http_date, resolve_byte_range, to_http_datetime,
};
pub use crypto::{
    BlockEncryptor, EncryptedHeader, EncryptedObjectReader, LOCAL_ENCRYPTION_BLOCK_SIZE,
    LOCAL_ENCRYPTION_FORMAT_VERSION, LOCAL_ENCRYPTION_KEY_BYTES, LOCAL_ENCRYPTION_MAGIC,
    LOCAL_ENCRYPTION_MAX_KEY_ID_BYTES, LOCAL_ENCRYPTION_NONCE_PREFIX_BYTES,
    LOCAL_ENCRYPTION_TAG_BYTES, LocalObjectCipher, NoncePrefix, RangeBlocks, block_layout,
    check_encryption_keys,
};
pub use download::{
    DEFAULT_STATIC_SECURITY_HEADERS, DownloadOptions, DownloadableStore, INLINE_SAFE_MEDIA_TYPES,
    ObjectStat, StreamOptions, build_content_disposition, download_overrides, guess_media_type,
    object_download_response,
};
pub use error::{
    LocalObjectNotFoundError, S3_NOT_FOUND_CODES, S3_UNAVAILABLE_CODES, S3Cause, S3Error,
    StorageBackendError, StorageError, UNAVAILABLE_HTTP_STATUSES,
};
pub use local::{
    DEFAULT_LOCAL_MAX_UPLOAD_BYTES, DEFAULT_LOCAL_STORAGE_ROUTE_PREFIX, LOCAL_GET_LINK_PARAMS,
    LOCAL_META_SUFFIX, LOCAL_POST_LINK_PARAMS, LOCAL_PRESIGN_MAX_EXPIRES, LOCAL_STORAGE_CHUNK_SIZE,
    LOCAL_STORAGE_GET_PURPOSE, LOCAL_STORAGE_POST_PURPOSE, LOCAL_STORAGE_PUT_PURPOSE,
    LocalObjectStorageClient, LocalStorageOptions, ObjectDeleteError, POST_FILE_FIELD,
    PresignedGetOptions, PresignedPost, PresignedPostOptions, PresignedPutOptions,
    PutObjectOptions, WallClock, WriteStreamOptions, bound_purpose, check_post_limits,
};
pub use router::{
    LocalStorageRouterOptions, POST_FORM_MAX_FIELDS, POST_FORM_OVERHEAD_BYTES,
    make_local_storage_router,
};
#[cfg(feature = "s3")]
pub use s3::{
    AccelRedirectOptions, AsyncS3Client, BatchOptions, BucketRoutedS3Client, CopyObjectOptions,
    PresignedGetUrlsOptions, PutObjectItem, S3Credential, S3Options,
};
pub use stream::ObjectStream;
pub use tus::{
    DEFAULT_S3_TUS_MIN_CHUNK_SIZE, DEFAULT_TUS_BODY_READ_TIMEOUT, DEFAULT_TUS_EXPIRATION,
    DEFAULT_TUS_MAX_CHUNK_SIZE, DEFAULT_TUS_MAX_SIZE, LocalTusStore, S3TusStore, S3TusStoreOptions,
    TUS_ASSEMBLY_SPOOL_BYTES, TUS_CHUNK_CONTENT_TYPE, TUS_CHUNK_SPOOL_BYTES,
    TUS_CORS_ALLOW_HEADERS, TUS_CORS_EXPOSE_HEADERS, TUS_MAX_INTEGER_HEADER_DIGITS,
    TUS_STREAM_CHUNK_SIZE, TUS_UPLOAD_ID_PATTERN, TUS_VERSION, TusCompleteCallback,
    TusCurrentUserId, TusObjectClient, TusRouterOptions, TusStore, TusUpload, TusUploadGuard,
    TusUploadLocks, encode_upload_metadata, http_date, make_tus_router, parse_upload_metadata,
    sanitize_upload_filename, valid_upload_id,
};
