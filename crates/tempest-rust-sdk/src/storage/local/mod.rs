//! Object storage on the local filesystem, with signed links to the app's
//! routes: Python's `storage/local_client.py`.
//!
//! A bucket is a subdirectory; a key is a path below it:
//!
//! ```text
//! objects/<bucket>/<key>              the bytes
//! meta/<bucket>/<key>.meta.json       content type, metadata, ETag
//! tmp/                                in-flight writes
//! ```
//!
//! The layout, the metadata file and the encrypted format are the Python
//! ones, so both SDKs serve the same directory.

mod links;
mod ops;
mod paths;
mod rewrite;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use chrono::{DateTime, TimeDelta, Utc};
use indexmap::IndexMap;

#[cfg(feature = "s3")]
pub(crate) use links::is_bare_media_type;
pub use links::{
    LOCAL_GET_LINK_PARAMS, LOCAL_POST_LINK_PARAMS, POST_FILE_FIELD, PresignedGetOptions,
    PresignedPost, PresignedPostOptions, PresignedPutOptions, bound_purpose, check_post_limits,
};
pub(crate) use ops::hex;
pub use ops::{ObjectDeleteError, PutObjectOptions, WriteStreamOptions};

use super::crypto::{LocalObjectCipher, check_encryption_keys};
use super::error::StorageError;
use crate::exceptions::IntegrationDisabledException;
use crate::python::repr_str;

/// Signing purpose of download links; a `PUT` link never verifies for it.
pub const LOCAL_STORAGE_GET_PURPOSE: &str = "tempest-local-storage-get";

/// Signing purpose of upload links; a `GET` link never verifies for it.
pub const LOCAL_STORAGE_PUT_PURPOSE: &str = "tempest-local-storage-put";

/// Signing purpose of size-capped form uploads.
pub const LOCAL_STORAGE_POST_PURPOSE: &str = "tempest-local-storage-post";

/// Chunk size of reads and stream copies (64 KiB).
pub const LOCAL_STORAGE_CHUNK_SIZE: usize = 64 * 1024;

/// Longest link lifetime accepted: seven days, the S3 limit.
pub const LOCAL_PRESIGN_MAX_EXPIRES: TimeDelta = TimeDelta::days(7);

/// Suffix of the metadata file beside each object; a key segment ending in
/// it is refused.
pub const LOCAL_META_SUFFIX: &str = ".meta.json";

/// Path the signed routes live under by default.
pub const DEFAULT_LOCAL_STORAGE_ROUTE_PREFIX: &str = "/storage";

/// Largest body the signed `PUT` accepts by default (25 MiB).
pub const DEFAULT_LOCAL_MAX_UPLOAD_BYTES: u64 = 25 * 1024 * 1024;

const OBJECTS_DIR: &str = "objects";
const META_DIR: &str = "meta";
const TMP_DIR: &str = "tmp";

/// The wall clock links are signed and verified with; tests pass a fixed
/// one.
pub type WallClock = Arc<dyn Fn() -> DateTime<Utc> + Send + Sync>;

/// The optional arguments of [`LocalObjectStorageClient::new`]: Python's
/// keyword arguments with their defaults.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalStorageOptions {
    /// Bucket used when a call passes none. Default `"uploads"`.
    pub default_bucket: String,
    /// Path the signed routes are mounted at, as the app sees it (include
    /// any parent prefix). Must start with `/`. Default `"/storage"`.
    pub route_prefix: String,
    /// Largest body the signed `PUT` accepts. Default 25 MiB.
    pub max_upload_bytes: u64,
    /// `false` builds the client of an integration switched off by
    /// `STORAGE_ENABLED=false`: no directory is created and every operation
    /// fails with `503 INTEGRATION_DISABLED`. Default `true`.
    pub enabled: bool,
    /// Key id to 32-byte AES-256 key. Set, every object is written
    /// encrypted with the first key and read with the key its header names.
    /// Empty (default) stores plaintext.
    pub encryption_keys: IndexMap<String, Vec<u8>>,
    /// With keys, serve an object without the encrypted header as
    /// plaintext, until `encrypt_existing` converted it. Default `false`.
    pub allow_plaintext_read: bool,
}

impl Default for LocalStorageOptions {
    fn default() -> Self {
        Self {
            default_bucket: "uploads".to_owned(),
            route_prefix: DEFAULT_LOCAL_STORAGE_ROUTE_PREFIX.to_owned(),
            max_upload_bytes: DEFAULT_LOCAL_MAX_UPLOAD_BYTES,
            enabled: true,
            encryption_keys: IndexMap::new(),
            allow_plaintext_read: false,
        }
    }
}

pub(crate) struct Inner {
    pub(crate) base_dir: PathBuf,
    pub(crate) public_url: String,
    pub(crate) route_prefix: String,
    pub(crate) default_bucket: String,
    pub(crate) max_upload_bytes: u64,
    pub(crate) enabled: bool,
    pub(crate) allow_plaintext_read: bool,
    pub(crate) secret: String,
    pub(crate) cipher: Option<LocalObjectCipher>,
    pub(crate) clock: WallClock,
}

/// Object storage in a local directory, with signed links to the app:
/// Python's `LocalObjectStorageClient`.
///
/// Cheap to clone: clones share the store.
///
/// ```
/// use tempest_rust_sdk::storage::{LocalObjectStorageClient, LocalStorageOptions};
///
/// # async fn run() -> Result<(), Box<dyn std::error::Error>> {
/// let directory = std::env::temp_dir().join("tempest-doc-storage");
/// let client = LocalObjectStorageClient::new(
///     &directory,
///     "https://api.example.com",
///     "s3cret",
///     LocalStorageOptions::default(),
/// )?;
/// let etag: String = client.put_object("a.txt", b"hi".to_vec(), Default::default()).await?;
/// assert_eq!(etag, "49f68a5c8493ec2c0bf489821c21fc3b");
/// # Ok(())
/// # }
/// # tokio::runtime::Builder::new_multi_thread().enable_all().build().unwrap().block_on(run()).unwrap();
/// ```
#[derive(Clone)]
pub struct LocalObjectStorageClient {
    pub(crate) inner: Arc<Inner>,
}

impl std::fmt::Debug for LocalObjectStorageClient {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("LocalObjectStorageClient")
            .field("base_dir", &self.inner.base_dir)
            .field("public_url", &self.inner.public_url)
            .field("route_prefix", &self.inner.route_prefix)
            .field("default_bucket", &self.inner.default_bucket)
            .field("encrypted", &self.encrypted())
            .finish_non_exhaustive()
    }
}

impl LocalObjectStorageClient {
    /// Create the store's directories and keep the signing material.
    ///
    /// `public_url` is the scheme and host the browser reaches the app at
    /// (a trailing slash is stripped); `signing_secret` signs the links
    /// (reusing the JWT secret is safe: the key is domain-separated).
    ///
    /// # Errors
    ///
    /// [`StorageError::Invalid`] with the Python message when `public_url`
    /// has no `http(s)://` scheme, `route_prefix` does not start with `/`,
    /// `max_upload_bytes` is zero, the default bucket is invalid, a key of
    /// `encryption_keys` is malformed, or `signing_secret` is empty (only
    /// when enabled); [`StorageError::Io`] when a directory cannot be made.
    pub fn new(
        base_dir: impl AsRef<Path>,
        public_url: &str,
        signing_secret: &str,
        options: LocalStorageOptions,
    ) -> Result<Self, StorageError> {
        let cleaned_url: &str = public_url.trim_end_matches('/');
        if !cleaned_url.starts_with("http://") && !cleaned_url.starts_with("https://") {
            return Err(StorageError::Invalid(format!(
                "public_url must start with http:// or https://, got {}",
                repr_str(public_url)
            )));
        }
        let cleaned_prefix: &str = options.route_prefix.trim_end_matches('/');
        if !options.route_prefix.starts_with('/') {
            return Err(StorageError::Invalid(format!(
                "route_prefix must start with '/', got {}",
                repr_str(&options.route_prefix)
            )));
        }
        if cleaned_prefix.is_empty() {
            return Err(StorageError::Invalid(format!(
                "route_prefix cannot be the root path, got {}: mount the signed routes \
                 under a sub-path such as '/storage'",
                repr_str(&options.route_prefix)
            )));
        }
        if options.max_upload_bytes < 1 {
            return Err(StorageError::Invalid(
                "max_upload_bytes must be at least 1".to_owned(),
            ));
        }
        paths::check_bucket(&options.default_bucket)?;
        check_encryption_keys(&options.encryption_keys).map_err(StorageError::Invalid)?;
        let mut inner: Inner = Inner {
            base_dir: paths::resolve(&std::path::absolute(base_dir.as_ref())?),
            public_url: cleaned_url.to_owned(),
            route_prefix: cleaned_prefix.to_owned(),
            default_bucket: options.default_bucket,
            max_upload_bytes: options.max_upload_bytes,
            enabled: options.enabled,
            allow_plaintext_read: options.allow_plaintext_read,
            secret: signing_secret.to_owned(),
            cipher: None,
            clock: Arc::new(Utc::now),
        };
        if inner.enabled {
            if signing_secret.is_empty() {
                return Err(StorageError::Invalid(
                    "signing_secret must be a non-empty string".to_owned(),
                ));
            }
            if !options.encryption_keys.is_empty() {
                inner.cipher = Some(
                    LocalObjectCipher::new(&options.encryption_keys)
                        .map_err(StorageError::Invalid)?,
                );
            }
            for name in [OBJECTS_DIR, META_DIR, TMP_DIR] {
                std::fs::create_dir_all(inner.base_dir.join(name))?;
            }
            inner.base_dir = paths::resolve(&inner.base_dir);
        }
        Ok(Self {
            inner: Arc::new(inner),
        })
    }

    /// The client built from `StorageSettings::local_storage_kwargs()`:
    /// Python's `LocalObjectStorageClient(**settings.local_storage_kwargs())`.
    ///
    /// # Errors
    ///
    /// As [`new`](Self::new); a negative `max_upload_bytes` is refused as
    /// zero is.
    #[cfg(feature = "settings")]
    pub fn from_kwargs(kwargs: crate::settings::LocalStorageKwargs) -> Result<Self, StorageError> {
        Self::new(
            &kwargs.base_dir,
            &kwargs.public_url,
            &kwargs.signing_secret,
            LocalStorageOptions {
                default_bucket: kwargs.default_bucket,
                route_prefix: kwargs.route_prefix,
                max_upload_bytes: u64::try_from(kwargs.max_upload_bytes).unwrap_or(0),
                enabled: kwargs.enabled.unwrap_or(true),
                encryption_keys: kwargs.encryption_keys.unwrap_or_default(),
                allow_plaintext_read: kwargs.allow_plaintext_read.unwrap_or(false),
            },
        )
    }

    /// The same store, signing and verifying links with `clock` instead of
    /// the system time. For tests that pin the expiry of a link.
    #[must_use]
    pub fn with_clock(self, clock: WallClock) -> Self {
        let inner: Inner = Inner {
            base_dir: self.inner.base_dir.clone(),
            public_url: self.inner.public_url.clone(),
            route_prefix: self.inner.route_prefix.clone(),
            default_bucket: self.inner.default_bucket.clone(),
            max_upload_bytes: self.inner.max_upload_bytes,
            enabled: self.inner.enabled,
            allow_plaintext_read: self.inner.allow_plaintext_read,
            secret: self.inner.secret.clone(),
            cipher: self.inner.cipher.clone(),
            clock,
        };
        Self {
            inner: Arc::new(inner),
        }
    }

    /// Resolved root of the store.
    #[must_use]
    pub fn base_dir(&self) -> &Path {
        &self.inner.base_dir
    }

    /// Scheme and host the links start with, no trailing slash.
    #[must_use]
    pub fn public_url(&self) -> &str {
        &self.inner.public_url
    }

    /// Path the signed routes live under.
    #[must_use]
    pub fn route_prefix(&self) -> &str {
        &self.inner.route_prefix
    }

    /// Bucket used when a call passes none.
    #[must_use]
    pub fn default_bucket(&self) -> &str {
        &self.inner.default_bucket
    }

    /// Largest body the signed `PUT` accepts.
    #[must_use]
    pub fn max_upload_bytes(&self) -> u64 {
        self.inner.max_upload_bytes
    }

    /// `false` when built for a switched-off integration.
    #[must_use]
    pub fn enabled(&self) -> bool {
        self.inner.enabled
    }

    /// Whether an object without the encrypted header is served as
    /// plaintext while encryption is on.
    #[must_use]
    pub fn allow_plaintext_read(&self) -> bool {
        self.inner.allow_plaintext_read
    }

    /// Whether objects are written encrypted at rest.
    #[must_use]
    pub fn encrypted(&self) -> bool {
        self.inner.cipher.is_some()
    }

    /// Id of the key new objects are sealed with; `None` without
    /// encryption.
    #[must_use]
    pub fn write_key_id(&self) -> Option<&str> {
        self.inner
            .cipher
            .as_ref()
            .map(LocalObjectCipher::write_key_id)
    }

    /// Validate an object key: Python's `check_key`.
    ///
    /// # Errors
    ///
    /// `invalid object key '<key>'` when the key is empty, starts with
    /// `/`, or holds an empty, `.`, `..` or metadata-suffixed segment, a
    /// backslash or a NUL: anything that could leave the bucket.
    pub fn check_key(key: &str) -> Result<&str, StorageError> {
        paths::check_key(key)
    }

    /// Where the bytes of `key` live on disk (the file may not exist).
    ///
    /// # Errors
    ///
    /// [`StorageError::Invalid`] when the bucket or key is invalid, or
    /// resolves out of the store (a symlink included).
    pub fn object_path(&self, key: &str, bucket: Option<&str>) -> Result<PathBuf, StorageError> {
        self.inner.object_path(key, bucket)
    }

    pub(crate) fn check_enabled(&self) -> Result<(), StorageError> {
        if self.inner.enabled {
            Ok(())
        } else {
            Err(StorageError::Disabled(IntegrationDisabledException::new(
                "storage",
            )))
        }
    }
}

impl Inner {
    /// `bucket or default_bucket`, validated.
    pub(crate) fn bucket<'a>(&'a self, bucket: Option<&'a str>) -> Result<&'a str, StorageError> {
        let target: &str = bucket
            .filter(|bucket| !bucket.is_empty())
            .unwrap_or(&self.default_bucket);
        paths::check_bucket(target)
    }

    pub(crate) fn object_name(
        &self,
        key: &str,
        bucket: Option<&str>,
    ) -> Result<String, StorageError> {
        Ok(format!("{}/{key}", self.bucket(bucket)?))
    }

    pub(crate) fn object_path(
        &self,
        key: &str,
        bucket: Option<&str>,
    ) -> Result<PathBuf, StorageError> {
        let target: &str = self.bucket(bucket)?;
        let key: &str = paths::check_key(key)?;
        paths::inside(&self.base_dir.join(OBJECTS_DIR), &format!("{target}/{key}"))
    }

    pub(crate) fn meta_path(
        &self,
        key: &str,
        bucket: Option<&str>,
    ) -> Result<PathBuf, StorageError> {
        let target: &str = self.bucket(bucket)?;
        let key: &str = paths::check_key(key)?;
        paths::inside(
            &self.base_dir.join(META_DIR),
            &format!("{target}/{key}{LOCAL_META_SUFFIX}"),
        )
    }
}
