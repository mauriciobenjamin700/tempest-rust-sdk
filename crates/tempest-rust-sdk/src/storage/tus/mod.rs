//! Server side of tus 1.0.0 resumable uploads: Python's
//! `tempest_fastapi_sdk.storage.tus`.
//!
//! [`make_tus_router`] mounts the routes `tempest-react-sdk`'s
//! `createResumableUpload` talks to; [`LocalTusStore`] keeps uploads on the
//! server's disk and [`S3TusStore`] in an S3-compatible bucket (through
//! [`AsyncMinioClient`](crate::storage::AsyncMinioClient), feature `minio`,
//! or any [`TusObjectClient`]). Both persist every upload's state, so an
//! interrupted upload resumes across a restart of the process; the files
//! and records are Python's, byte for byte.

mod locks;
mod models;
mod router;
mod s3_store;
mod spool;
mod store;

pub use locks::{TusUploadGuard, TusUploadLocks};
pub use models::{
    TUS_UPLOAD_ID_PATTERN, TUS_VERSION, TusUpload, encode_upload_metadata, http_date,
    parse_upload_metadata, sanitize_upload_filename, valid_upload_id,
};
pub use router::{
    DEFAULT_TUS_BODY_READ_TIMEOUT, DEFAULT_TUS_EXPIRATION, DEFAULT_TUS_MAX_CHUNK_SIZE,
    DEFAULT_TUS_MAX_SIZE, TUS_CHUNK_CONTENT_TYPE, TUS_CHUNK_SPOOL_BYTES, TUS_CORS_ALLOW_HEADERS,
    TUS_CORS_EXPOSE_HEADERS, TUS_MAX_INTEGER_HEADER_DIGITS, TusCompleteCallback, TusCurrentUserId,
    TusRouterOptions, make_tus_router,
};
pub use s3_store::{
    DEFAULT_S3_TUS_MIN_CHUNK_SIZE, S3TusStore, S3TusStoreOptions, TUS_ASSEMBLY_SPOOL_BYTES,
    TusObjectClient,
};
pub use store::{LocalTusStore, TUS_STREAM_CHUNK_SIZE, TusStore};
