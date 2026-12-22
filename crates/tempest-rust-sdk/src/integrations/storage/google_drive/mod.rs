//! Google Drive: upload files into a shared folder as an
//! [`UploadStorage`](super::UploadStorage) backend.
//!
//! Port of `tempest_fastapi_sdk.integrations.storage.google_drive`, behind
//! the `google-drive` Cargo feature, the Python extra of the same name.
//!
//! - **auth**: [`ServiceAccountTokenProvider`], the JWT bearer grant of a
//!   service account (`RS256`), cached and refreshed under a lock, behind
//!   the [`AccessTokenProvider`] trait.
//! - **client**: [`GoogleDriveClient`], the Drive API v3 calls the backend
//!   needs, with the resumable upload protocol and its retries.
//! - **storage**: [`GoogleDriveUploadStorage`]: the key lives in
//!   `appProperties`, a repeated key replaces the content of the same file,
//!   and `presigned_url` answers
//!   [`PresignedUrlUnsupportedException`](crate::PresignedUrlUnsupportedException).
//!
//! ```no_run
//! use tempest_rust_sdk::integrations::storage::google_drive::{
//!     GoogleDriveUploadStorage, GoogleDriveUploadStorageOptions, GoogleDriveWriteOptions,
//! };
//!
//! # async fn run() -> Result<(), Box<dyn std::error::Error>> {
//! let storage: GoogleDriveUploadStorage =
//!     GoogleDriveUploadStorage::from_service_account(GoogleDriveUploadStorageOptions {
//!         folder_id: "1AbCdEfGhIjKlMnOp".to_owned(),
//!         credentials_path: Some("drive-sa.json".into()),
//!         ..GoogleDriveUploadStorageOptions::default()
//!     })?;
//! let stored = storage
//!     .write_stream(
//!         "contracts/1.txt",
//!         axum::body::Body::from("hello"),
//!         GoogleDriveWriteOptions::default(),
//!     )
//!     .await?;
//! println!("{:?}", stored.url);
//! # Ok(())
//! # }
//! ```

mod auth;
mod client;
mod error;
mod storage;

pub use auth::{
    ASSERTION_LIFETIME_SECONDS, AccessTokenProvider, DRIVE_FILE_SCOPE, DRIVE_SCOPE,
    GOOGLE_TOKEN_URI, JWT_BEARER_GRANT_TYPE, ServiceAccountCredentials,
    ServiceAccountTokenProvider, ServiceAccountTokenProviderOptions, TOKEN_REFRESH_MARGIN_SECONDS,
};
pub use client::{
    DEFAULT_MAX_RETRIES, DEFAULT_UPLOAD_CHUNK_SIZE, DRIVE_API_BASE_URL, DRIVE_UPLOAD_BASE_URL,
    FILE_FIELDS, GoogleDriveClient, GoogleDriveClientOptions, GoogleDriveFile,
    GoogleDriveListOptions, GoogleDriveUploadOptions, RATE_LIMIT_REASONS, RESUME_INCOMPLETE,
    RETRY_AFTER_STATUSES, RETRYABLE_STATUSES, UPLOAD_CHUNK_GRANULARITY,
    UPLOAD_SESSION_NOT_FOUND_REASON, escape_query_value,
};
pub use error::{GoogleDriveConfigError, GoogleDriveError};
pub use storage::{
    APP_PROPERTY_MAX_BYTES, ContentValidator, DEFAULT_HTTP_TIMEOUT_SECONDS, GOOGLE_DRIVE_BACKEND,
    GoogleDriveUploadStorage, GoogleDriveUploadStorageOptions, GoogleDriveWriteOptions,
    TEMPEST_KEY_PROPERTY,
};
