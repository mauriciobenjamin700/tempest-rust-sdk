//! The S3-compatible client (MinIO, AWS S3, R2, ...): Python's
//! `storage/minio_client.py`, `storage/bucket_router.py` and the
//! `presign` helpers, over `reqwest` with Signature Version 4 written here
//! the way `minio` 7.2.20 writes it.
//!
//! Presigned URLs and `POST` policies are signed locally, so they come out
//! byte for byte equal to the Python ones for the same instant.

mod batch;
mod multipart;
mod ops;
mod presign;
mod sigv4;
mod transport;
mod url;
mod xml;

use std::sync::Arc;

use chrono::Utc;
use indexmap::IndexMap;

pub use batch::{BatchOptions, PresignedGetUrlsOptions, PutObjectItem};
pub use ops::CopyObjectOptions;
pub use presign::{AccelRedirectOptions, download_overrides};
pub use sigv4::S3Credential;
use transport::Route;
use url::BaseUrl;

use crate::exceptions::IntegrationDisabledException;
use crate::python::repr_str;
use crate::storage::error::StorageError;
use crate::storage::local::WallClock;

/// The optional arguments of [`AsyncMinioClient::new`]: Python's keyword
/// arguments with their defaults, plus `bucket_credentials` of
/// `BucketRoutedMinIOClient`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MinioOptions {
    /// Bucket of a call that names none. Default `"uploads"`.
    pub default_bucket: String,
    /// HTTPS to `endpoint`. Default `false`.
    pub secure: bool,
    /// The region requests are signed for. Default `"us-east-1"`.
    pub region: String,
    /// STS session token of the primary credential.
    pub session_token: Option<String>,
    /// Split-endpoint mode: presigned URLs are signed against this host
    /// (a `scheme://` prefix and any path are stripped; `https://` implies
    /// `public_secure`). `None` signs them against `endpoint`.
    pub public_endpoint: Option<String>,
    /// HTTPS for `public_endpoint`; `None` falls back on the scheme, then
    /// on `secure`.
    pub public_secure: Option<bool>,
    /// `true` makes [`AsyncMinioClient::serve_object`] answer with
    /// `X-Accel-Redirect`; `false` (default) streams through the app.
    pub accel_redirect: bool,
    /// The internal nginx location of `X-Accel-Redirect`. Must start with
    /// `/`. Default `"/_bucket/"`.
    pub accel_prefix: String,
    /// `false` builds the client of an integration switched off by
    /// `STORAGE_ENABLED=false`: nothing is validated and every operation
    /// fails with `503 INTEGRATION_DISABLED`. Default `true`.
    pub enabled: bool,
    /// Bucket name to the credential that reaches it: Python's
    /// `BucketRoutedMinIOClient`. Each listed bucket is signed with its own
    /// key; any other bucket with the primary one. Default empty.
    pub bucket_credentials: IndexMap<String, S3Credential>,
}

impl Default for MinioOptions {
    fn default() -> Self {
        Self {
            default_bucket: "uploads".to_owned(),
            secure: false,
            region: "us-east-1".to_owned(),
            session_token: None,
            public_endpoint: None,
            public_secure: None,
            accel_redirect: false,
            accel_prefix: "/_bucket/".to_owned(),
            enabled: true,
            bucket_credentials: IndexMap::new(),
        }
    }
}

/// The server-side client and the presign client of one credential.
#[derive(Debug, Clone)]
pub(crate) struct Credentialed {
    pub(crate) server: Route,
    pub(crate) presign: Route,
}

pub(crate) struct Inner {
    pub(crate) http: reqwest::Client,
    pub(crate) endpoint: String,
    pub(crate) default_bucket: String,
    pub(crate) region: String,
    pub(crate) secure: bool,
    pub(crate) public_endpoint: Option<String>,
    pub(crate) public_secure: bool,
    pub(crate) accel_redirect: bool,
    pub(crate) accel_prefix: String,
    pub(crate) primary: Option<Credentialed>,
    pub(crate) routes: IndexMap<String, Credentialed>,
    pub(crate) clock: WallClock,
}

/// An S3-compatible object store: Python's `AsyncMinIOClient`, and its
/// `BucketRoutedMinIOClient` subclass when built with
/// [`MinioOptions::bucket_credentials`].
///
/// It answers the calls of
/// [`LocalObjectStorageClient`](crate::storage::LocalObjectStorageClient)
/// with the same option structs, so a service swaps one for the other.
/// Cheap to clone: clones share the connection pool.
///
/// ```
/// use tempest_rust_sdk::storage::{AsyncMinioClient, MinioOptions, PresignedPutOptions};
///
/// let storage = AsyncMinioClient::new(
///     "localhost:9000",
///     "minioadmin",
///     "minioadmin",
///     MinioOptions::default(),
/// )?;
/// let url: String = storage.presigned_put_url("avatar.png", &PresignedPutOptions::default())?;
/// assert!(url.starts_with("http://localhost:9000/uploads/avatar.png?X-Amz-Algorithm="));
/// # Ok::<(), tempest_rust_sdk::storage::StorageError>(())
/// ```
#[derive(Clone)]
pub struct AsyncMinioClient {
    pub(crate) inner: Arc<Inner>,
}

/// The name of Python's subclass: an [`AsyncMinioClient`] built with
/// [`MinioOptions::bucket_credentials`].
pub type BucketRoutedMinioClient = AsyncMinioClient;

impl std::fmt::Debug for AsyncMinioClient {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("AsyncMinioClient")
            .field("endpoint", &self.inner.endpoint)
            .field("default_bucket", &self.inner.default_bucket)
            .field("region", &self.inner.region)
            .field("secure", &self.inner.secure)
            .field("public_endpoint", &self.inner.public_endpoint)
            .field("routed_buckets", &self.routed_buckets())
            .finish_non_exhaustive()
    }
}

/// Python's `_check_accel_prefix`.
pub(crate) fn check_accel_prefix(prefix: &str) -> Result<&str, StorageError> {
    if prefix.starts_with('/') {
        return Ok(prefix);
    }
    Err(StorageError::Invalid(format!(
        "accel prefix must start with '/', got {} (nginx matches X-Accel-Redirect against its own locations)",
        repr_str(prefix)
    )))
}

/// Python's `_split_public_endpoint`: the bare `host[:port]` and the
/// resolved HTTPS flag (override, then scheme, then `default_secure`).
fn split_public_endpoint(
    endpoint: &str,
    default_secure: bool,
    over: Option<bool>,
) -> (String, bool) {
    let mut value: &str = crate::python::strip(endpoint);
    let mut scheme_secure: Option<bool> = None;
    if let Some((scheme, rest)) = value.split_once("://") {
        scheme_secure = Some(scheme.to_lowercase() == "https");
        value = rest;
    }
    let host: String = value
        .split_once('/')
        .map_or(value, |(host, _)| host)
        .trim_end_matches('/')
        .to_owned();
    (host, over.or(scheme_secure).unwrap_or(default_secure))
}

/// `Minio(endpoint, access_key, secret_key, session_token, secure, region)`:
/// an empty access key signs nothing, as `minio` with no credentials.
fn route(
    endpoint: &str,
    secure: bool,
    region: &str,
    credential: &S3Credential,
) -> Result<Route, StorageError> {
    Ok(Route {
        base: BaseUrl::new(endpoint, secure, Some(region))?,
        credential: (!credential.access_key.is_empty()).then(|| credential.clone()),
    })
}

impl AsyncMinioClient {
    /// Build the client: the primary credential, and one per bucket of
    /// [`MinioOptions::bucket_credentials`].
    ///
    /// # Errors
    ///
    /// [`StorageError::Invalid`] with the Python message when
    /// `accel_prefix` does not start with `/`, a bucket of
    /// `bucket_credentials` is empty, or (enabled) `endpoint`, `region` or
    /// `public_endpoint` is invalid; [`StorageError::Io`] when the HTTP
    /// client cannot be built.
    pub fn new(
        endpoint: &str,
        access_key: &str,
        secret_key: &str,
        options: MinioOptions,
    ) -> Result<Self, StorageError> {
        check_accel_prefix(&options.accel_prefix)?;
        if options.bucket_credentials.keys().any(String::is_empty) {
            return Err(StorageError::Invalid(
                "bucket_credentials has an empty bucket name".to_owned(),
            ));
        }
        let mut inner: Inner = Inner {
            http: reqwest::Client::builder()
                .build()
                .map_err(|error| StorageError::Io(std::io::Error::other(error)))?,
            endpoint: endpoint.to_owned(),
            default_bucket: options.default_bucket,
            region: options.region,
            secure: options.secure,
            public_endpoint: None,
            public_secure: options.secure,
            accel_redirect: options.accel_redirect,
            accel_prefix: options.accel_prefix,
            primary: None,
            routes: IndexMap::new(),
            clock: Arc::new(Utc::now),
        };
        if !options.enabled {
            return Ok(Self {
                inner: Arc::new(inner),
            });
        }
        let primary: S3Credential = S3Credential {
            access_key: access_key.to_owned(),
            secret_key: secret_key.to_owned(),
            session_token: options.session_token,
        };
        let public: Option<(String, bool)> = options
            .public_endpoint
            .as_deref()
            .filter(|endpoint| !endpoint.is_empty())
            .map(|endpoint| split_public_endpoint(endpoint, options.secure, options.public_secure));
        let credentialed = |credential: &S3Credential| -> Result<Credentialed, StorageError> {
            let server: Route = route(endpoint, options.secure, &inner.region, credential)?;
            let presign: Route = match &public {
                Some((host, secure)) => route(host, *secure, &inner.region, credential)?,
                None => server.clone(),
            };
            Ok(Credentialed { server, presign })
        };
        let primary: Credentialed = credentialed(&primary)?;
        let mut routes: IndexMap<String, Credentialed> = IndexMap::new();
        for (bucket, credential) in &options.bucket_credentials {
            let credential: S3Credential = S3Credential {
                session_token: None,
                ..credential.clone()
            };
            routes.insert(bucket.clone(), credentialed(&credential)?);
        }
        if let Some((host, secure)) = public {
            inner.public_endpoint = Some(host);
            inner.public_secure = secure;
        }
        inner.primary = Some(primary);
        inner.routes = routes;
        Ok(Self {
            inner: Arc::new(inner),
        })
    }

    /// The client built from `StorageSettings::storage_kwargs()`: Python's
    /// `AsyncMinIOClient(**settings.storage_kwargs())`.
    ///
    /// # Errors
    ///
    /// As [`new`](Self::new).
    #[cfg(feature = "settings")]
    pub fn from_kwargs(kwargs: crate::settings::StorageKwargs) -> Result<Self, StorageError> {
        Self::new(
            &kwargs.endpoint,
            &kwargs.access_key,
            &kwargs.secret_key,
            MinioOptions {
                default_bucket: kwargs.default_bucket,
                secure: kwargs.secure,
                region: kwargs.region,
                session_token: None,
                public_endpoint: kwargs.public_endpoint,
                public_secure: kwargs.public_secure,
                accel_redirect: kwargs.accel_redirect,
                accel_prefix: kwargs.accel_prefix,
                enabled: kwargs.enabled.unwrap_or(true),
                bucket_credentials: IndexMap::new(),
            },
        )
    }

    /// The same client, dating signatures with `clock` instead of the
    /// system time. For tests that pin a presigned URL; the store refuses
    /// a request dated more than 15 minutes off.
    #[must_use]
    pub fn with_clock(self, clock: WallClock) -> Self {
        let inner: Inner = Inner {
            http: self.inner.http.clone(),
            endpoint: self.inner.endpoint.clone(),
            default_bucket: self.inner.default_bucket.clone(),
            region: self.inner.region.clone(),
            secure: self.inner.secure,
            public_endpoint: self.inner.public_endpoint.clone(),
            public_secure: self.inner.public_secure,
            accel_redirect: self.inner.accel_redirect,
            accel_prefix: self.inner.accel_prefix.clone(),
            primary: self.inner.primary.clone(),
            routes: self.inner.routes.clone(),
            clock,
        };
        Self {
            inner: Arc::new(inner),
        }
    }

    /// `host[:port]` of every server-side call.
    #[must_use]
    pub fn endpoint(&self) -> &str {
        &self.inner.endpoint
    }

    /// Bucket of a call that names none.
    #[must_use]
    pub fn default_bucket(&self) -> &str {
        &self.inner.default_bucket
    }

    /// The configured region.
    #[must_use]
    pub fn region(&self) -> &str {
        &self.inner.region
    }

    /// HTTPS to [`endpoint`](Self::endpoint).
    #[must_use]
    pub fn secure(&self) -> bool {
        self.inner.secure
    }

    /// The bare public host presigned URLs are signed against, when set.
    #[must_use]
    pub fn public_endpoint(&self) -> Option<&str> {
        self.inner.public_endpoint.as_deref()
    }

    /// HTTPS for the public host (`secure` without one).
    #[must_use]
    pub fn public_secure(&self) -> bool {
        self.inner.public_secure
    }

    /// Whether [`serve_object`](Self::serve_object) hands the transfer to
    /// nginx.
    #[must_use]
    pub fn accel_redirect(&self) -> bool {
        self.inner.accel_redirect
    }

    /// The internal nginx location of `X-Accel-Redirect`.
    #[must_use]
    pub fn accel_prefix(&self) -> &str {
        &self.inner.accel_prefix
    }

    /// `false` when built for a switched-off integration.
    #[must_use]
    pub fn enabled(&self) -> bool {
        self.inner.primary.is_some()
    }

    /// The buckets with a credential of their own, sorted; empty when
    /// disabled. Python's `routed_buckets`.
    #[must_use]
    pub fn routed_buckets(&self) -> Vec<String> {
        let mut buckets: Vec<String> = self.inner.routes.keys().cloned().collect();
        buckets.sort();
        buckets
    }

    /// `bucket or default_bucket`.
    pub(crate) fn bucket<'a>(&'a self, bucket: Option<&'a str>) -> &'a str {
        bucket
            .filter(|bucket| !bucket.is_empty())
            .unwrap_or(&self.inner.default_bucket)
    }

    fn primary(&self) -> Result<&Credentialed, StorageError> {
        self.inner
            .primary
            .as_ref()
            .ok_or_else(|| StorageError::Disabled(IntegrationDisabledException::new("storage")))
    }

    /// The credential of `bucket` and its route key (`None` for the
    /// primary one): Python's `_client_for` / `_presign_client_for`.
    pub(crate) fn credentialed_for(
        &self,
        bucket: &str,
    ) -> Result<(Option<&str>, &Credentialed), StorageError> {
        let primary: &Credentialed = self.primary()?;
        Ok(self
            .inner
            .routes
            .get_key_value(bucket)
            .map_or((None, primary), |(name, route)| {
                (Some(name.as_str()), route)
            }))
    }

    /// The server-side route of `bucket`.
    pub(crate) fn server(&self, bucket: &str) -> Result<&Route, StorageError> {
        Ok(&self.credentialed_for(bucket)?.1.server)
    }

    /// The primary server-side route, for calls without a bucket.
    pub(crate) fn primary_server(&self) -> Result<&Route, StorageError> {
        Ok(&self.primary()?.server)
    }
}
