//! Value types, limits and pure helpers of the storage browser: Python's
//! `admin/_storage_types.py`.

use std::fmt;

use chrono::{DateTime, Utc};
use indexmap::IndexMap;

use crate::core::BoxFuture;
use crate::python::repr_str;
use crate::storage::{
    DownloadableStore, INLINE_SAFE_MEDIA_TYPES, PutObjectOptions, S3_NOT_FOUND_CODES, StorageError,
};

/// Entries (folders and files) shown per page of a folder listing.
pub const DEFAULT_STORAGE_PAGE_SIZE: usize = 100;

/// Largest file the browser accepts in one upload or replace: 25 MiB, the
/// same figure as
/// [`DEFAULT_LOCAL_MAX_UPLOAD_BYTES`](crate::storage::DEFAULT_LOCAL_MAX_UPLOAD_BYTES).
pub const DEFAULT_STORAGE_MAX_UPLOAD_BYTES: u64 = 25 * 1024 * 1024;

/// Largest text object previewed in the page and editable in place:
/// 256 KiB. A bigger file is still downloadable and replaceable.
pub const DEFAULT_STORAGE_MAX_TEXT_BYTES: u64 = 256 * 1024;

/// Longest key accepted, in UTF-8 bytes: the S3 object-key limit.
pub const STORAGE_KEY_MAX_BYTES: usize = 1024;

/// Concurrent `stat_object` calls made while describing one listing page.
pub const STORAGE_STAT_CONCURRENCY: usize = 8;

/// Types outside `text/*` that are text and preview as source.
///
/// `image/svg+xml` is here on purpose: it is never served `inline` (it can
/// carry `<script>`), so the only safe preview is its escaped source.
pub const TEXT_MEDIA_TYPES: [&str; 12] = [
    "application/csv",
    "application/javascript",
    "application/json",
    "application/ld+json",
    "application/sql",
    "application/toml",
    "application/x-ndjson",
    "application/x-sh",
    "application/x-yaml",
    "application/xml",
    "application/yaml",
    "image/svg+xml",
];

/// How the object page previews a stored object: Python's
/// `StoragePreviewEnum`.
///
/// `Image`, `Video`, `Audio` and `Pdf` are rendered by the browser from the
/// raw route, and only for types in [`INLINE_SAFE_MEDIA_TYPES`]. `Text` is
/// the escaped source in the page. `None` offers the download only.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StoragePreviewEnum {
    /// An `<img>`.
    Image,
    /// A `<video>`.
    Video,
    /// An `<audio>`.
    Audio,
    /// An `<iframe>` of the PDF.
    Pdf,
    /// The decoded text, escaped in the page.
    Text,
    /// No preview: download only.
    None,
}

impl StoragePreviewEnum {
    /// The value the templates compare with.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Image => "image",
            Self::Video => "video",
            Self::Audio => "audio",
            Self::Pdf => "pdf",
            Self::Text => "text",
            Self::None => "none",
        }
    }
}

/// Why a browser operation was refused: Python's `StorageBrowserError`, its
/// `StorageObjectMissingError` subclass, and any other store failure.
#[derive(Debug)]
pub enum StorageBrowserError {
    /// A refusal the operator can fix (Python's `StorageBrowserError`); the
    /// message is shown on the page as is.
    Refused(String),
    /// The object the operation names is not stored (Python's
    /// `StorageObjectMissingError`).
    ObjectMissing(String),
    /// The store failed for another reason; Python lets it propagate, and
    /// the route answers `500`.
    Store(StorageError),
}

impl StorageBrowserError {
    /// Whether this is an operator-facing refusal (Python's `except
    /// StorageBrowserError`): [`Refused`](Self::Refused) or
    /// [`ObjectMissing`](Self::ObjectMissing).
    #[must_use]
    pub const fn is_refusal(&self) -> bool {
        matches!(self, Self::Refused(_) | Self::ObjectMissing(_))
    }
}

impl fmt::Display for StorageBrowserError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Refused(message) | Self::ObjectMissing(message) => formatter.write_str(message),
            Self::Store(error) => error.fmt(formatter),
        }
    }
}

impl std::error::Error for StorageBrowserError {}

impl From<StorageError> for StorageBrowserError {
    fn from(error: StorageError) -> Self {
        Self::Store(error)
    }
}

/// The object-store calls the storage browser makes: Python's
/// `AdminStorageClient` protocol.
///
/// [`LocalObjectStorageClient`](crate::storage::LocalObjectStorageClient)
/// and (feature `s3`) [`AsyncS3Client`](crate::storage::AsyncS3Client)
/// implement it. Its [`DownloadableStore`] half (`stat_object`,
/// `stream_object`) is what the raw route streams from.
pub trait AdminStorageClient: DownloadableStore {
    /// List object keys under `prefix`; `recursive: false` lists one level,
    /// folders ending in `/`.
    fn list_objects<'a>(
        &'a self,
        prefix: &'a str,
        bucket: Option<&'a str>,
        recursive: bool,
    ) -> BoxFuture<'a, Result<Vec<String>, StorageError>>;

    /// Store one object, replacing any previous one; answers its `ETag`.
    fn put_object<'a>(
        &'a self,
        key: &'a str,
        data: Vec<u8>,
        options: PutObjectOptions,
    ) -> BoxFuture<'a, Result<String, StorageError>>;

    /// Delete one object; a missing key is not an error.
    fn remove_object<'a>(
        &'a self,
        key: &'a str,
        bucket: Option<&'a str>,
    ) -> BoxFuture<'a, Result<(), StorageError>>;
}

impl AdminStorageClient for crate::storage::LocalObjectStorageClient {
    fn list_objects<'a>(
        &'a self,
        prefix: &'a str,
        bucket: Option<&'a str>,
        recursive: bool,
    ) -> BoxFuture<'a, Result<Vec<String>, StorageError>> {
        Box::pin(Self::list_objects(self, prefix, bucket, recursive))
    }

    fn put_object<'a>(
        &'a self,
        key: &'a str,
        data: Vec<u8>,
        options: PutObjectOptions,
    ) -> BoxFuture<'a, Result<String, StorageError>> {
        Box::pin(Self::put_object(self, key, data, options))
    }

    fn remove_object<'a>(
        &'a self,
        key: &'a str,
        bucket: Option<&'a str>,
    ) -> BoxFuture<'a, Result<(), StorageError>> {
        Box::pin(Self::remove_object(self, key, bucket))
    }
}

#[cfg(feature = "s3")]
impl AdminStorageClient for crate::storage::AsyncS3Client {
    fn list_objects<'a>(
        &'a self,
        prefix: &'a str,
        bucket: Option<&'a str>,
        recursive: bool,
    ) -> BoxFuture<'a, Result<Vec<String>, StorageError>> {
        Box::pin(Self::list_objects(self, prefix, bucket, recursive))
    }

    fn put_object<'a>(
        &'a self,
        key: &'a str,
        data: Vec<u8>,
        options: PutObjectOptions,
    ) -> BoxFuture<'a, Result<String, StorageError>> {
        Box::pin(Self::put_object(self, key, data, options))
    }

    fn remove_object<'a>(
        &'a self,
        key: &'a str,
        bucket: Option<&'a str>,
    ) -> BoxFuture<'a, Result<(), StorageError>> {
        Box::pin(Self::remove_object(self, key, bucket))
    }
}

/// One row of a folder listing: Python's `StorageEntry`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StorageEntry {
    /// Full key; a folder's ends in `/`.
    pub key: String,
    /// Last segment, as the row shows it.
    pub name: String,
    /// `true` for a prefix with keys under it.
    pub is_folder: bool,
    /// Bytes; `None` for a folder or a file whose stat failed.
    pub size: Option<u64>,
    /// Stored MIME type.
    pub content_type: Option<String>,
    /// Last write, UTC.
    pub last_modified: Option<DateTime<Utc>>,
}

/// One link of the breadcrumb above a listing: Python's `StorageCrumb`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StorageCrumb {
    /// Segment shown; the bucket label for the root.
    pub name: String,
    /// Prefix the link opens; `""` for the root.
    pub prefix: String,
}

/// One page of one folder: Python's `StorageListing`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StorageListing {
    /// The folder, `""` or ending in `/`.
    pub prefix: String,
    /// Folders first, then files, each sorted by name.
    pub entries: Vec<StorageEntry>,
    /// Root to the current folder.
    pub crumbs: Vec<StorageCrumb>,
    /// 1-based page shown.
    pub page: usize,
    /// Pages in the folder; at least 1.
    pub pages: usize,
    /// Entries in the folder, across pages.
    pub total: usize,
}

/// What the object page shows about one stored object: Python's
/// `StorageObjectView`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StorageObjectView {
    /// Object key.
    pub key: String,
    /// Last segment of the key.
    pub name: String,
    /// Prefix holding the object, `""` or ending in `/`.
    pub folder: String,
    /// Bytes.
    pub size: u64,
    /// Stored MIME type, `application/octet-stream` when none was recorded.
    pub content_type: String,
    /// `ETag`; sent back by the text editor to detect a concurrent write.
    pub etag: Option<String>,
    /// Last write, UTC.
    pub last_modified: Option<DateTime<Utc>>,
    /// User metadata.
    pub metadata: IndexMap<String, String>,
    /// How the page previews it.
    pub preview: StoragePreviewEnum,
    /// The decoded content of a `Text` preview within the text limit.
    pub text: Option<String>,
    /// Whether the in-place text editor is offered.
    pub editable: bool,
    /// Root to the holding folder.
    pub crumbs: Vec<StorageCrumb>,
}

/// Validate a key typed or derived in the browser: Python's
/// `check_storage_key`.
///
/// A key with an empty, `.` or `..` segment cannot be shown as a folder
/// path and means something else on the local store, so the browser
/// refuses it although S3 would not.
///
/// # Errors
///
/// [`StorageBrowserError::Refused`] when the key is empty, longer than
/// [`STORAGE_KEY_MAX_BYTES`], starts or ends with `/`, or holds an empty,
/// `.` or `..` segment, a backslash or a control character.
pub fn check_storage_key(key: &str) -> Result<&str, StorageBrowserError> {
    if key.is_empty() {
        return Err(StorageBrowserError::Refused(
            "The name cannot be empty.".to_owned(),
        ));
    }
    if key.len() > STORAGE_KEY_MAX_BYTES {
        return Err(StorageBrowserError::Refused(format!(
            "The name is longer than {STORAGE_KEY_MAX_BYTES} bytes."
        )));
    }
    if key.starts_with('/') || key.ends_with('/') {
        return Err(StorageBrowserError::Refused(format!(
            "{} cannot start or end with '/'.",
            repr_str(key)
        )));
    }
    if key
        .chars()
        .any(|character| character == '\\' || character < ' ' || character == '\x7f')
    {
        return Err(StorageBrowserError::Refused(format!(
            "{} holds a backslash or a control character.",
            repr_str(key)
        )));
    }
    if key.split('/').any(|part| matches!(part, "" | "." | "..")) {
        return Err(StorageBrowserError::Refused(format!(
            "{} holds an empty, '.' or '..' path segment.",
            repr_str(key)
        )));
    }
    Ok(key)
}

/// `prefix` as a folder, `""` or a valid path ending in `/`: Python's
/// `normalize_storage_prefix`.
///
/// # Errors
///
/// [`StorageBrowserError::Refused`] when the folder is not a valid key
/// path.
pub fn normalize_storage_prefix(prefix: &str) -> Result<String, StorageBrowserError> {
    let cleaned: &str = prefix.trim_matches('/');
    if cleaned.is_empty() {
        return Ok(String::new());
    }
    Ok(format!("{}/", check_storage_key(cleaned)?))
}

/// The breadcrumb from the root to `prefix`: Python's `_crumbs`.
pub(crate) fn crumbs(label: &str, prefix: &str) -> Vec<StorageCrumb> {
    let mut crumbs: Vec<StorageCrumb> = vec![StorageCrumb {
        name: label.to_owned(),
        prefix: String::new(),
    }];
    let mut walked: String = String::new();
    for part in prefix.split('/').filter(|part| !part.is_empty()) {
        walked.push_str(part);
        walked.push('/');
        crumbs.push(StorageCrumb {
            name: part.to_owned(),
            prefix: walked.clone(),
        });
    }
    crumbs
}

/// Whether a store error means "no such object": Python's `_is_missing`.
pub(crate) fn is_missing(error: &StorageError) -> bool {
    matches!(
        error,
        StorageError::NotFound(_) | StorageError::ObjectNotFound(_)
    ) || error
        .s3_code()
        .is_some_and(|code| S3_NOT_FOUND_CODES.contains(&code))
}

/// A MIME type without parameters and case: Python's `_base_type`.
fn base_type(content_type: Option<&str>) -> String {
    content_type
        .unwrap_or_default()
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_lowercase()
}

/// The content type an uploaded file is stored with: Python's
/// `guess_storage_content_type`.
///
/// The browser's declared type wins when it is specific; a missing or
/// generic `application/octet-stream` falls back to the extension.
#[must_use]
pub fn guess_storage_content_type(name: &str, declared: Option<&str>) -> String {
    let base: String = base_type(declared);
    if !base.is_empty() && base != "application/octet-stream" {
        return declared
            .filter(|value| !value.is_empty())
            .unwrap_or(&base)
            .to_owned();
    }
    crate::mimetypes::guess_type(name)
        .0
        .unwrap_or_else(|| "application/octet-stream".to_owned())
}

/// How an object is previewed: Python's `storage_preview_for`.
///
/// A rendered preview only for a type the raw route serves `inline`; `Text`
/// for textual types; otherwise `None`. The key's extension is consulted
/// when the stored type is missing or `application/octet-stream`.
#[must_use]
pub fn storage_preview_for(content_type: Option<&str>, key: &str) -> StoragePreviewEnum {
    let mut base: String = base_type(content_type);
    if base.is_empty() || base == "application/octet-stream" {
        base = base_type(crate::mimetypes::guess_type(key).0.as_deref());
    }
    if INLINE_SAFE_MEDIA_TYPES.contains(&base.as_str()) {
        match base.split('/').next().unwrap_or_default() {
            "image" => return StoragePreviewEnum::Image,
            "video" => return StoragePreviewEnum::Video,
            "audio" => return StoragePreviewEnum::Audio,
            _ if base == "application/pdf" => return StoragePreviewEnum::Pdf,
            _ => {}
        }
    }
    if base.starts_with("text/") || TEXT_MEDIA_TYPES.contains(&base.as_str()) {
        return StoragePreviewEnum::Text;
    }
    StoragePreviewEnum::None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_are_checked_as_python_does() {
        assert_eq!(check_storage_key("a/b.txt").ok(), Some("a/b.txt"));
        for (key, message) in [
            ("", "The name cannot be empty."),
            ("/x", "'/x' cannot start or end with '/'."),
            ("a\\b", "'a\\\\b' holds a backslash or a control character."),
            ("a//b", "'a//b' holds an empty, '.' or '..' path segment."),
            ("../x", "'../x' holds an empty, '.' or '..' path segment."),
        ] {
            let error: StorageBrowserError = check_storage_key(key).expect_err(key);
            assert_eq!(error.to_string(), message);
        }
        assert_eq!(
            normalize_storage_prefix("/docs/").ok().as_deref(),
            Some("docs/")
        );
        assert_eq!(normalize_storage_prefix("//").ok().as_deref(), Some(""));
    }

    #[test]
    fn previews_follow_the_type_then_the_extension() {
        assert_eq!(
            storage_preview_for(Some("Image/PNG; x=1"), "a"),
            StoragePreviewEnum::Image
        );
        assert_eq!(
            storage_preview_for(Some("image/svg+xml"), "a.svg"),
            StoragePreviewEnum::Text
        );
        assert_eq!(
            storage_preview_for(Some("application/octet-stream"), "a.json"),
            StoragePreviewEnum::Text
        );
        assert_eq!(storage_preview_for(None, "a.pdf"), StoragePreviewEnum::Pdf);
        assert_eq!(storage_preview_for(None, "a.bin"), StoragePreviewEnum::None);
        assert_eq!(
            guess_storage_content_type("a.json", Some("application/octet-stream")),
            "application/json"
        );
        assert_eq!(
            guess_storage_content_type("a.json", Some("text/plain; charset=utf-8")),
            "text/plain; charset=utf-8"
        );
    }

    #[test]
    fn crumbs_walk_the_prefix() {
        let walked: Vec<(String, String)> = crumbs("files", "a/b/")
            .into_iter()
            .map(|crumb| (crumb.name, crumb.prefix))
            .collect();
        assert_eq!(
            walked,
            [
                ("files".to_owned(), String::new()),
                ("a".to_owned(), "a/".to_owned()),
                ("b".to_owned(), "a/b/".to_owned()),
            ]
        );
    }
}
