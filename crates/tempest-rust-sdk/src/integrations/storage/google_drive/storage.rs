//! Google Drive as an upload storage backend.
//!
//! Drive addresses files by id, not by path, and two files in one folder may
//! share a name. So the key is stored in the file's `appProperties` under
//! [`TEMPEST_KEY_PROPERTY`], and every lookup searches that property inside
//! the configured folder. The file's `name`, the last segment of the key, is
//! only for people browsing the folder.
//!
//! Writing a key that exists replaces the content of that file (same id,
//! same link). Two writes racing on a brand-new key can still both create a
//! file, since Drive has no conditional create:
//! [`exists`](GoogleDriveUploadStorage::exists) then answers `true`,
//! [`delete`](GoogleDriveUploadStorage::delete) removes every match, and the
//! next write replaces the first match.

use std::fmt;
use std::num::NonZeroU32;
use std::path::PathBuf;
use std::sync::Arc;

use axum::body::{Body, Bytes};
use chrono::TimeDelta;
use indexmap::IndexMap;
use serde_json::{Map, Value, json};

use super::auth::{
    DRIVE_SCOPE, ServiceAccountCredentials, ServiceAccountTokenProvider,
    ServiceAccountTokenProviderOptions,
};
use super::client::{
    DEFAULT_UPLOAD_CHUNK_SIZE, GoogleDriveClient, GoogleDriveClientOptions, GoogleDriveFile,
    GoogleDriveListOptions, GoogleDriveUploadOptions, UPLOAD_SESSION_NOT_FOUND_REASON,
    escape_query_value,
};
use super::error::{GoogleDriveConfigError, GoogleDriveError};
use crate::core::{BoxError, BoxFuture};
use crate::exceptions::{
    Details, FileTooLargeException, GoogleDriveException, GoogleDriveFolderNotFoundException,
    InvalidFileTypeException, PresignedUrlUnsupportedException, ValidationException,
};
use crate::http_client::{HttpClient, HttpClientOptions};
use crate::python::repr_str;
use crate::retry::RetryPolicy;
use crate::upload_storage::{UploadResult, UploadStorage};

/// The `appProperties` key that holds the storage key.
pub const TEMPEST_KEY_PROPERTY: &str = "tempest_key";

/// Drive's documented ceiling for one property, name plus value, in UTF-8.
/// Enforced here so a long key fails before any byte is sent.
pub const APP_PROPERTY_MAX_BYTES: usize = 124;

/// Backend name carried by [`PresignedUrlUnsupportedException`].
pub const GOOGLE_DRIVE_BACKEND: &str = "google_drive";

/// Timeout of the HTTP client built by
/// [`GoogleDriveUploadStorage::from_service_account`].
pub const DEFAULT_HTTP_TIMEOUT_SECONDS: f64 = 60.0;

/// A check run on the first chunk of an upload: Python's
/// `ContentValidator`.
pub type ContentValidator = Arc<dyn Fn(&[u8]) -> bool + Send + Sync>;

/// The options of [`GoogleDriveUploadStorage::from_service_account`].
///
/// With the `settings` feature, `google_drive_kwargs().into()` fills them
/// from the environment. `Debug` leaves the inline key out.
#[derive(Clone)]
pub struct GoogleDriveUploadStorageOptions {
    /// Folder every file is written into and searched in. It must be shared
    /// with the service account.
    pub folder_id: String,
    /// Service-account key file.
    pub credentials_path: Option<PathBuf>,
    /// The key inline; wins over the file.
    pub credentials_json: Option<String>,
    /// Shared Drive holding the folder; narrows searches to it.
    pub drive_id: Option<String>,
    /// Client for the token endpoint and the API; its retry policy and
    /// breaker are bypassed. `None` builds one with
    /// [`DEFAULT_HTTP_TIMEOUT_SECONDS`].
    pub http_client: Option<HttpClient>,
    /// OAuth scopes. Full Drive by default.
    pub scopes: Vec<String>,
    /// Resumable piece size, a multiple of 256 KiB.
    pub chunk_size: usize,
}

impl Default for GoogleDriveUploadStorageOptions {
    fn default() -> Self {
        Self {
            folder_id: String::new(),
            credentials_path: None,
            credentials_json: None,
            drive_id: None,
            http_client: None,
            scopes: vec![DRIVE_SCOPE.to_owned()],
            chunk_size: DEFAULT_UPLOAD_CHUNK_SIZE,
        }
    }
}

impl fmt::Debug for GoogleDriveUploadStorageOptions {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("GoogleDriveUploadStorageOptions")
            .field("folder_id", &self.folder_id)
            .field("credentials_path", &self.credentials_path)
            .field("drive_id", &self.drive_id)
            .field("scopes", &self.scopes)
            .field("chunk_size", &self.chunk_size)
            .finish_non_exhaustive()
    }
}

#[cfg(feature = "settings")]
impl From<crate::settings::GoogleDriveStorageKwargs> for GoogleDriveUploadStorageOptions {
    fn from(kwargs: crate::settings::GoogleDriveStorageKwargs) -> Self {
        Self {
            folder_id: kwargs.folder_id,
            credentials_path: kwargs.credentials_path.map(PathBuf::from),
            credentials_json: kwargs.credentials_json,
            drive_id: kwargs.drive_id,
            ..Self::default()
        }
    }
}

/// The keyword arguments of [`GoogleDriveUploadStorage::write_stream`].
#[derive(Clone)]
pub struct GoogleDriveWriteOptions {
    /// MIME type stored on the file. `application/octet-stream` by default.
    pub content_type: String,
    /// Extra `appProperties`.
    pub metadata: IndexMap<String, String>,
    /// Abort once the stream exceeds it.
    pub max_size_bytes: Option<u64>,
    /// Run on the first chunk, before the upload session is opened.
    pub validator: Option<ContentValidator>,
}

impl Default for GoogleDriveWriteOptions {
    fn default() -> Self {
        Self {
            content_type: "application/octet-stream".to_owned(),
            metadata: IndexMap::new(),
            max_size_bytes: None,
            validator: None,
        }
    }
}

impl fmt::Debug for GoogleDriveWriteOptions {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("GoogleDriveWriteOptions")
            .field("content_type", &self.content_type)
            .field("metadata", &self.metadata)
            .field("max_size_bytes", &self.max_size_bytes)
            .field("validator", &self.validator.is_some())
            .finish()
    }
}

/// Upload storage on a Google Drive folder.
///
/// The inherent methods stream and take Python's keyword arguments; the
/// [`UploadStorage`] implementation is what the admin's `upload_fields`
/// plugs in.
#[derive(Debug, Clone)]
pub struct GoogleDriveUploadStorage {
    client: GoogleDriveClient,
    folder_id: String,
    drive_id: Option<String>,
}

fn folder_id_required() -> GoogleDriveConfigError {
    GoogleDriveConfigError::invalid(
        "GoogleDriveUploadStorage needs a folder_id (GOOGLE_DRIVE_FOLDER_ID).",
    )
}

impl GoogleDriveUploadStorage {
    /// A backend writing into `folder_id` through `client`. `drive_id`
    /// narrows searches to a Shared Drive; `None` searches every drive the
    /// account sees.
    ///
    /// # Errors
    ///
    /// [`GoogleDriveConfigError::Invalid`] when `folder_id` is empty.
    pub fn new(
        client: GoogleDriveClient,
        folder_id: impl Into<String>,
        drive_id: Option<String>,
    ) -> Result<Self, GoogleDriveConfigError> {
        let folder_id: String = folder_id.into();
        if folder_id.is_empty() {
            return Err(folder_id_required());
        }
        Ok(Self {
            client,
            folder_id,
            drive_id,
        })
    }

    /// Build the backend from a service-account key. The HTTP client is
    /// closed with the last clone of the backend.
    ///
    /// # Errors
    ///
    /// [`GoogleDriveConfigError`] when no credentials are given, they are
    /// not a service-account key, `folder_id` or `scopes` is empty,
    /// `chunk_size` is not a multiple of 256 KiB, or the key file cannot be
    /// read.
    pub fn from_service_account(
        options: GoogleDriveUploadStorageOptions,
    ) -> Result<Self, GoogleDriveConfigError> {
        let credentials: ServiceAccountCredentials = ServiceAccountCredentials::load(
            options.credentials_path.as_deref(),
            options.credentials_json.as_deref(),
        )?;
        if options.folder_id.is_empty() {
            return Err(folder_id_required());
        }
        let http: HttpClient = match options.http_client {
            Some(client) => client,
            None => HttpClient::new(HttpClientOptions {
                timeout: DEFAULT_HTTP_TIMEOUT_SECONDS,
                retry_policy: RetryPolicy {
                    max_attempts: NonZeroU32::MIN,
                    ..RetryPolicy::default()
                },
                failure_threshold: 0,
                propagate_request_id: false,
                ..HttpClientOptions::default()
            })
            .map_err(|error| GoogleDriveConfigError::Invalid(error.0))?,
        };
        let principal_email: Option<String> = Some(credentials.client_email.clone());
        let provider: ServiceAccountTokenProvider = ServiceAccountTokenProvider::new(
            credentials,
            http.clone(),
            ServiceAccountTokenProviderOptions {
                scopes: options.scopes,
                ..ServiceAccountTokenProviderOptions::default()
            },
        )?;
        let client: GoogleDriveClient = GoogleDriveClient::new(
            Arc::new(provider),
            http,
            GoogleDriveClientOptions {
                principal_email,
                chunk_size: options.chunk_size,
                ..GoogleDriveClientOptions::default()
            },
        )?;
        Self::new(client, options.folder_id, options.drive_id)
    }

    /// The Drive client.
    #[must_use]
    pub const fn client(&self) -> &GoogleDriveClient {
        &self.client
    }

    /// The folder files are written into.
    #[must_use]
    pub fn folder_id(&self) -> &str {
        &self.folder_id
    }

    /// The Shared Drive searches are narrowed to.
    #[must_use]
    pub fn drive_id(&self) -> Option<&str> {
        self.drive_id.as_deref()
    }

    /// The `q` expression that finds `key` in the folder.
    fn query(&self, key: &str) -> String {
        format!(
            "'{}' in parents and appProperties has {{ key='{}' and value='{}' }} and trashed = false",
            escape_query_value(&self.folder_id),
            escape_query_value(TEMPEST_KEY_PROPERTY),
            escape_query_value(key)
        )
    }

    /// Turn a folder `404` into the actionable error. The `404` of an
    /// expired session is about the session, and is left alone.
    fn folder_missing(&self, error: GoogleDriveException) -> GoogleDriveError {
        if error.upstream_status == Some(404)
            && error.reason.as_deref() != Some(UPLOAD_SESSION_NOT_FOUND_REASON)
        {
            return GoogleDriveError::FolderNotFound(GoogleDriveFolderNotFoundException {
                folder_id: self.folder_id.clone(),
                principal_email: self.client.principal_email().map(str::to_owned),
            });
        }
        error.into()
    }

    /// Every non-trashed file in the folder stored under `key`: normally
    /// zero or one.
    ///
    /// # Errors
    ///
    /// [`GoogleDriveError::FolderNotFound`] when Drive answers `404`,
    /// [`GoogleDriveError::Drive`] on any other error answer.
    pub async fn find(&self, key: &str) -> Result<Vec<GoogleDriveFile>, GoogleDriveError> {
        self.client
            .list_files(
                &self.query(key),
                GoogleDriveListOptions {
                    drive_id: self.drive_id.clone(),
                    ..GoogleDriveListOptions::default()
                },
            )
            .await
            .map_err(|error| self.folder_missing(error))
    }

    /// The caller's metadata and the key as `appProperties`.
    fn app_properties(
        key: &str,
        metadata: IndexMap<String, String>,
    ) -> Result<Map<String, Value>, GoogleDriveError> {
        if metadata.contains_key(TEMPEST_KEY_PROPERTY) {
            return Err(GoogleDriveError::ReservedMetadata(format!(
                "metadata must not set the reserved {}.",
                repr_str(TEMPEST_KEY_PROPERTY)
            )));
        }
        let mut properties: Map<String, Value> = Map::new();
        for (name, value) in metadata
            .into_iter()
            .chain([(TEMPEST_KEY_PROPERTY.to_owned(), key.to_owned())])
        {
            let used: usize = name.len() + value.len();
            if used > APP_PROPERTY_MAX_BYTES {
                let mut details: Details = Details::new();
                details.insert("property".to_owned(), name.as_str().into());
                details.insert("bytes".to_owned(), used.into());
                details.insert("limit_bytes".to_owned(), APP_PROPERTY_MAX_BYTES.into());
                return Err(GoogleDriveError::Validation(ValidationException {
                    message: Some(format!(
                        "Google Drive property {} takes {used} bytes (name plus value, UTF-8); Drive allows at most {APP_PROPERTY_MAX_BYTES}. Use a shorter key or metadata value.",
                        repr_str(&name)
                    )),
                    details,
                    ..ValidationException::default()
                }));
            }
            properties.insert(name, value.into());
        }
        Ok(properties)
    }

    /// Upload `chunks` to the folder under `key`.
    ///
    /// When a file with `key` already exists its content is replaced;
    /// otherwise a file named after the key's last segment is created. The
    /// result carries the size Drive reports (the bytes sent when it reports
    /// none) and, as `url`, the file's `webViewLink`: a permanent link that
    /// opens only for someone with access to the file, not a download URL.
    ///
    /// `max_size_bytes` stops the stream before the last piece goes out, so
    /// the session is abandoned and should leave no file. `chunks` is
    /// dropped when the call ends, however it ends.
    ///
    /// # Errors
    ///
    /// [`GoogleDriveError`]: `ReservedMetadata` and `Validation` before any
    /// request, `InvalidFileType` before the session opens, `FileTooLarge`,
    /// `Source`, `FolderNotFound` (a `404` on the search or on opening the
    /// session), or `Drive`.
    pub async fn write_stream<B>(
        &self,
        key: &str,
        chunks: B,
        options: GoogleDriveWriteOptions,
    ) -> Result<UploadResult, GoogleDriveError>
    where
        B: http_body::Body<Data = Bytes> + Send,
        B::Error: Into<BoxError>,
    {
        let GoogleDriveWriteOptions {
            content_type,
            metadata,
            max_size_bytes,
            validator,
        } = options;
        let properties: Map<String, Value> = Self::app_properties(key, metadata)?;
        let file_id: Option<String> = self
            .find(key)
            .await?
            .into_iter()
            .next()
            .map(|existing| existing.id);
        let segment: &str = key
            .trim_end_matches('/')
            .rsplit('/')
            .next()
            .unwrap_or_default();
        let name: &str = if segment.is_empty() { key } else { segment };
        let mut body: Map<String, Value> = Map::new();
        body.insert("name".to_owned(), name.into());
        body.insert("mimeType".to_owned(), content_type.as_str().into());
        body.insert("appProperties".to_owned(), Value::Object(properties));
        let created: bool = file_id.is_none();
        if created {
            body.insert("parents".to_owned(), json!([self.folder_id]));
        }
        let mut sent: u64 = 0;
        let mut validator: Option<ContentValidator> = validator;
        let guard = |chunk: &Bytes| {
            if validator.take().is_some_and(|validator| !validator(chunk)) {
                let mut details: Details = Details::new();
                details.insert("reason".to_owned(), "validator rejected first chunk".into());
                return Err(GoogleDriveError::InvalidFileType(
                    InvalidFileTypeException {
                        details,
                        ..InvalidFileTypeException::default()
                    },
                ));
            }
            sent += chunk.len() as u64;
            if let Some(limit) = max_size_bytes.filter(|limit| sent > *limit) {
                let mut details: Details = Details::new();
                details.insert("max_size_bytes".to_owned(), limit.into());
                return Err(GoogleDriveError::FileTooLarge(FileTooLargeException {
                    details,
                    ..FileTooLargeException::default()
                }));
            }
            Ok(())
        };
        let mut uploaded: GoogleDriveFile = self
            .client
            .upload_inspected(
                chunks,
                GoogleDriveUploadOptions {
                    metadata: body,
                    content_type,
                    file_id,
                },
                guard,
            )
            .await
            .map_err(|error| match error {
                GoogleDriveError::Drive(error) if created => self.folder_missing(error),
                other => other,
            })?;
        if uploaded.web_view_link.is_none() {
            uploaded = self.client.get_file(&uploaded.id).await?;
        }
        Ok(UploadResult {
            key: key.to_owned(),
            size: uploaded.size.unwrap_or(sent),
            path: None,
            url: uploaded.web_view_link,
        })
    }

    /// Permanently delete every file stored under `key`; `true` when at
    /// least one was removed.
    ///
    /// # Errors
    ///
    /// [`GoogleDriveError`] on a Drive error.
    pub async fn delete(&self, key: &str) -> Result<bool, GoogleDriveError> {
        let mut removed: bool = false;
        for found in self.find(key).await? {
            removed |= self.client.delete_file(&found.id).await?;
        }
        Ok(removed)
    }

    /// Whether at least one non-trashed file is stored under `key`.
    ///
    /// # Errors
    ///
    /// [`GoogleDriveError`] on a Drive error.
    pub async fn exists(&self, key: &str) -> Result<bool, GoogleDriveError> {
        Ok(!self.find(key).await?.is_empty())
    }

    /// The Drive link of the file under `key`, `None` when no file matches.
    ///
    /// Permanent, and it opens only for someone with Drive access to the
    /// file: useful in an admin screen, not as a public download URL.
    ///
    /// # Errors
    ///
    /// [`GoogleDriveError`] on a Drive error.
    pub async fn web_view_link(&self, key: &str) -> Result<Option<String>, GoogleDriveError> {
        Ok(self
            .find(key)
            .await?
            .into_iter()
            .next()
            .and_then(|found| found.web_view_link))
    }

    /// Refuse: Google Drive has no presigned URLs.
    ///
    /// Stream the file through an authenticated route of your own, or read
    /// [`web_view_link`](Self::web_view_link) when a Drive link is what you
    /// want. Through the [`UploadStorage`] trait the answer is `Ok(None)`,
    /// which sends the admin's download route to that link.
    ///
    /// # Errors
    ///
    /// [`PresignedUrlUnsupportedException`], always (`501`).
    pub fn presigned_url(
        &self,
        _key: &str,
        _expires: TimeDelta,
    ) -> Result<String, PresignedUrlUnsupportedException> {
        Err(PresignedUrlUnsupportedException {
            backend: GOOGLE_DRIVE_BACKEND.to_owned(),
            message: Some(
                "The Google Drive backend cannot mint presigned URLs: Drive has none. Serve the file through your own authenticated route, or use GoogleDriveUploadStorage.web_view_link for the Drive link.".to_owned(),
            ),
        })
    }
}

impl UploadStorage for GoogleDriveUploadStorage {
    fn write_stream<'a>(
        &'a self,
        key: &'a str,
        data: Vec<u8>,
        content_type: &'a str,
    ) -> BoxFuture<'a, Result<UploadResult, BoxError>> {
        Box::pin(async move {
            Ok(Self::write_stream(
                self,
                key,
                Body::from(data),
                GoogleDriveWriteOptions {
                    content_type: content_type.to_owned(),
                    ..GoogleDriveWriteOptions::default()
                },
            )
            .await?)
        })
    }

    fn delete<'a>(&'a self, key: &'a str) -> BoxFuture<'a, Result<bool, BoxError>> {
        Box::pin(async move { Ok(Self::delete(self, key).await?) })
    }

    fn exists<'a>(&'a self, key: &'a str) -> BoxFuture<'a, Result<bool, BoxError>> {
        Box::pin(async move { Ok(Self::exists(self, key).await?) })
    }

    fn presigned_url<'a>(
        &'a self,
        _key: &'a str,
        _expires: TimeDelta,
    ) -> BoxFuture<'a, Result<Option<String>, BoxError>> {
        Box::pin(async { Ok(None) })
    }

    fn web_view_link<'a>(
        &'a self,
        key: &'a str,
    ) -> BoxFuture<'a, Result<Option<String>, BoxError>> {
        Box::pin(async move { Ok(Self::web_view_link(self, key).await?) })
    }
}
