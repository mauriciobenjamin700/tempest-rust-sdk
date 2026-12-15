//! The storage browser's data source, one bucket of an object store:
//! Python's `tempest_fastapi_sdk.admin.storage`.
//!
//! [`StorageBrowserService`] lists a "folder", describes one object,
//! decides how it is previewed and carries out the writes (upload,
//! replace, rename, in-place text edit and delete) with the limits checked
//! here rather than in the template. Folders are not objects: they are the
//! `/`-separated prefixes of the keys, so an empty folder does not exist on
//! S3 and a folder appears as soon as one key is written under it.
//!
//! The browser never serves a stored file as a page of the admin's origin:
//! previews go through [`object_download_response`](crate::storage::object_download_response),
//! which grants `inline` only to
//! [`INLINE_SAFE_MEDIA_TYPES`](crate::storage::INLINE_SAFE_MEDIA_TYPES),
//! and HTML, SVG or JSON are previewed as escaped source.

mod types;

use std::fmt;
use std::sync::Arc;

use indexmap::IndexMap;

use crate::python::repr_str;
use crate::storage::{ObjectStat, PutObjectOptions, StreamOptions};

pub use types::{
    AdminStorageClient, DEFAULT_STORAGE_MAX_TEXT_BYTES, DEFAULT_STORAGE_MAX_UPLOAD_BYTES,
    DEFAULT_STORAGE_PAGE_SIZE, STORAGE_KEY_MAX_BYTES, STORAGE_STAT_CONCURRENCY,
    StorageBrowserError, StorageCrumb, StorageEntry, StorageListing, StorageObjectView,
    StoragePreviewEnum, TEXT_MEDIA_TYPES, check_storage_key, guess_storage_content_type,
    normalize_storage_prefix, storage_preview_for,
};
use types::{crumbs, is_missing};

/// The options of [`StorageBrowserService::new`]: Python's keyword
/// arguments.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StorageBrowserOptions {
    /// Bucket browsed; `None` is the client's default.
    pub bucket: Option<String>,
    /// Name of the root in the breadcrumb; default the bucket, or
    /// `"storage"`.
    pub label: Option<String>,
    /// `true` keeps listing, preview and download and refuses every write.
    pub read_only: bool,
    /// Entries per listing page. Default [`DEFAULT_STORAGE_PAGE_SIZE`].
    pub page_size: usize,
    /// Largest upload or replace. Default
    /// [`DEFAULT_STORAGE_MAX_UPLOAD_BYTES`].
    pub max_upload_bytes: u64,
    /// Largest text object previewed and edited in place. Default
    /// [`DEFAULT_STORAGE_MAX_TEXT_BYTES`].
    pub max_text_bytes: u64,
}

impl Default for StorageBrowserOptions {
    fn default() -> Self {
        Self {
            bucket: None,
            label: None,
            read_only: false,
            page_size: DEFAULT_STORAGE_PAGE_SIZE,
            max_upload_bytes: DEFAULT_STORAGE_MAX_UPLOAD_BYTES,
            max_text_bytes: DEFAULT_STORAGE_MAX_TEXT_BYTES,
        }
    }
}

/// List, preview and edit the objects of one bucket from the admin:
/// Python's `StorageBrowserService`, mounted by
/// [`AdminRouterOptions::storage`](crate::admin::AdminRouterOptions::storage).
///
/// ```
/// use std::sync::Arc;
///
/// use tempest_rust_sdk::admin::{StorageBrowserOptions, StorageBrowserService};
/// use tempest_rust_sdk::storage::{LocalObjectStorageClient, LocalStorageOptions};
///
/// let directory = std::env::temp_dir().join("tempest-doc-storage-browser");
/// let store = LocalObjectStorageClient::new(
///     &directory,
///     "https://api.example.com",
///     "a-signing-secret-of-at-least-32-bytes!!",
///     LocalStorageOptions::default(),
/// )?;
/// let browser = StorageBrowserService::new(Arc::new(store), StorageBrowserOptions::default())?;
/// assert_eq!(browser.label(), "storage");
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
#[derive(Clone)]
pub struct StorageBrowserService {
    client: Arc<dyn AdminStorageClient>,
    bucket: Option<String>,
    label: String,
    read_only: bool,
    page_size: usize,
    max_upload_bytes: u64,
    max_text_bytes: u64,
}

impl fmt::Debug for StorageBrowserService {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("StorageBrowserService")
            .field("bucket", &self.bucket)
            .field("label", &self.label)
            .field("read_only", &self.read_only)
            .field("page_size", &self.page_size)
            .field("max_upload_bytes", &self.max_upload_bytes)
            .field("max_text_bytes", &self.max_text_bytes)
            .finish_non_exhaustive()
    }
}

/// `key` split into its holding folder (`""` or ending in `/`) and its last
/// segment.
fn split_key(key: &str) -> (String, &str) {
    match key.rsplit_once('/') {
        Some((folder, name)) if !folder.is_empty() => (format!("{folder}/"), name),
        Some((_, name)) => (String::new(), name),
        None => (String::new(), key),
    }
}

impl StorageBrowserService {
    /// Keep the store and the limits the screen enforces.
    ///
    /// # Errors
    ///
    /// [`StorageBrowserError::Refused`] when `page_size`,
    /// `max_upload_bytes` or `max_text_bytes` is 0 (Python's `ValueError`).
    pub fn new(
        client: Arc<dyn AdminStorageClient>,
        options: StorageBrowserOptions,
    ) -> Result<Self, StorageBrowserError> {
        for (name, value) in [
            ("page_size", options.page_size as u64),
            ("max_upload_bytes", options.max_upload_bytes),
            ("max_text_bytes", options.max_text_bytes),
        ] {
            if value < 1 {
                return Err(StorageBrowserError::Refused(format!(
                    "{name} must be at least 1"
                )));
            }
        }
        let label: String = options
            .label
            .clone()
            .filter(|label| !label.is_empty())
            .or_else(|| options.bucket.clone().filter(|bucket| !bucket.is_empty()))
            .unwrap_or_else(|| "storage".to_owned());
        Ok(Self {
            client,
            bucket: options.bucket,
            label,
            read_only: options.read_only,
            page_size: options.page_size,
            max_upload_bytes: options.max_upload_bytes,
            max_text_bytes: options.max_text_bytes,
        })
    }

    /// The store.
    #[must_use]
    pub fn client(&self) -> &Arc<dyn AdminStorageClient> {
        &self.client
    }

    /// The bucket browsed; `None` is the client's default.
    #[must_use]
    pub fn bucket(&self) -> Option<&str> {
        self.bucket.as_deref()
    }

    /// The name of the root in the breadcrumb.
    #[must_use]
    pub fn label(&self) -> &str {
        &self.label
    }

    /// Whether every write is hidden and refused.
    #[must_use]
    pub const fn read_only(&self) -> bool {
        self.read_only
    }

    /// Entries per listing page.
    #[must_use]
    pub const fn page_size(&self) -> usize {
        self.page_size
    }

    /// Largest upload or replace accepted.
    #[must_use]
    pub const fn max_upload_bytes(&self) -> u64 {
        self.max_upload_bytes
    }

    /// Largest text previewed and edited in place.
    #[must_use]
    pub const fn max_text_bytes(&self) -> u64 {
        self.max_text_bytes
    }

    fn check_writable(&self) -> Result<(), StorageBrowserError> {
        if self.read_only {
            return Err(StorageBrowserError::Refused(
                "This storage browser is read-only.".to_owned(),
            ));
        }
        Ok(())
    }

    /// Stat `key`, "missing" translated into
    /// [`StorageBrowserError::ObjectMissing`].
    async fn stat(&self, key: &str) -> Result<ObjectStat, StorageBrowserError> {
        self.client
            .stat_object(key, self.bucket.as_deref())
            .await
            .map_err(|error| {
                if is_missing(&error) {
                    StorageBrowserError::ObjectMissing(format!("{} is not stored.", repr_str(key)))
                } else {
                    StorageBrowserError::Store(error)
                }
            })
    }

    /// Whether `key` is stored.
    ///
    /// # Errors
    ///
    /// [`StorageBrowserError::Store`] when the store fails for another
    /// reason than a missing object.
    pub async fn exists(&self, key: &str) -> Result<bool, StorageBrowserError> {
        match self.stat(key).await {
            Ok(_) => Ok(true),
            Err(StorageBrowserError::ObjectMissing(_)) => Ok(false),
            Err(error) => Err(error),
        }
    }

    /// One file row; a failed stat leaves the columns blank, so the page
    /// agrees with the store's own listing.
    async fn describe_entry(
        client: Arc<dyn AdminStorageClient>,
        bucket: Option<String>,
        key: String,
        name: String,
    ) -> StorageEntry {
        match client.stat_object(&key, bucket.as_deref()).await {
            Ok(stat) => StorageEntry {
                key,
                name,
                is_folder: false,
                size: Some(stat.size),
                content_type: stat.content_type,
                last_modified: stat.last_modified,
            },
            Err(_) => StorageEntry {
                key,
                name,
                is_folder: false,
                size: None,
                content_type: None,
                last_modified: None,
            },
        }
    }

    /// Stat the files of a page, [`STORAGE_STAT_CONCURRENCY`] at a time,
    /// keeping their order.
    async fn describe_files(&self, files: Vec<(String, String)>) -> Vec<StorageEntry> {
        let mut entries: Vec<StorageEntry> = Vec::with_capacity(files.len());
        for batch in files.chunks(STORAGE_STAT_CONCURRENCY) {
            let handles: Vec<tokio::task::JoinHandle<StorageEntry>> = batch
                .iter()
                .cloned()
                .map(|(key, name)| {
                    tokio::spawn(Self::describe_entry(
                        Arc::clone(&self.client),
                        self.bucket.clone(),
                        key,
                        name,
                    ))
                })
                .collect();
            for (handle, (key, name)) in handles.into_iter().zip(batch.iter().cloned()) {
                entries.push(handle.await.unwrap_or(StorageEntry {
                    key,
                    name,
                    is_folder: false,
                    size: None,
                    content_type: None,
                    last_modified: None,
                }));
            }
        }
        entries
    }

    /// List one folder, folders first, one page at a time: Python's
    /// `browse`.
    ///
    /// A one-level listing and a recursive one are both folded into the
    /// folder's direct children; `page` is clamped into range. An empty or
    /// unknown folder is an empty listing.
    ///
    /// # Errors
    ///
    /// [`StorageBrowserError::Refused`] when `prefix` is not a valid folder,
    /// [`StorageBrowserError::Store`] when the listing fails.
    pub async fn browse(
        &self,
        prefix: &str,
        page: i64,
    ) -> Result<StorageListing, StorageBrowserError> {
        let folder: String = normalize_storage_prefix(prefix)?;
        let keys: Vec<String> = self
            .client
            .list_objects(&folder, self.bucket.as_deref(), false)
            .await?;
        let mut folders: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
        let mut files: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
        for key in &keys {
            let Some(rest) = key
                .strip_prefix(folder.as_str())
                .filter(|rest| !rest.is_empty())
            else {
                continue;
            };
            match rest.split_once('/') {
                Some((head, _)) => folders.insert(head.to_owned()),
                None => files.insert(rest.to_owned()),
            };
        }
        let ordered: Vec<(String, bool)> = folders
            .into_iter()
            .map(|name| (name, true))
            .chain(files.into_iter().map(|name| (name, false)))
            .collect();
        let total: usize = ordered.len();
        let pages: usize = total.div_ceil(self.page_size).max(1);
        let current: usize = usize::try_from(page.max(1))
            .unwrap_or(usize::MAX)
            .min(pages);
        let window: Vec<(String, bool)> = ordered
            .into_iter()
            .skip((current - 1) * self.page_size)
            .take(self.page_size)
            .collect();
        let mut entries: Vec<StorageEntry> = window
            .iter()
            .filter(|(_, is_folder)| *is_folder)
            .map(|(name, _)| StorageEntry {
                key: format!("{folder}{name}/"),
                name: name.clone(),
                is_folder: true,
                size: None,
                content_type: None,
                last_modified: None,
            })
            .collect();
        let files: Vec<(String, String)> = window
            .into_iter()
            .filter(|(_, is_folder)| !*is_folder)
            .map(|(name, _)| (format!("{folder}{name}"), name))
            .collect();
        entries.extend(self.describe_files(files).await);
        Ok(StorageListing {
            crumbs: crumbs(&self.label, &folder),
            prefix: folder,
            entries,
            page: current,
            pages,
            total,
        })
    }

    /// Describe one object for its page, text content included: Python's
    /// `describe`.
    ///
    /// A text object within the text limit is decoded; one that is not
    /// UTF-8 is downgraded to [`StoragePreviewEnum::None`].
    ///
    /// # Errors
    ///
    /// [`StorageBrowserError::Refused`] for an invalid key,
    /// [`StorageBrowserError::ObjectMissing`] when it is not stored.
    pub async fn describe(&self, key: &str) -> Result<StorageObjectView, StorageBrowserError> {
        check_storage_key(key)?;
        let stat: ObjectStat = self.stat(key).await?;
        let (folder, name) = split_key(key);
        let content_type: String = stat
            .content_type
            .clone()
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| "application/octet-stream".to_owned());
        let mut preview: StoragePreviewEnum =
            storage_preview_for(stat.content_type.as_deref(), key);
        let mut text: Option<String> = None;
        if preview == StoragePreviewEnum::Text && stat.size <= self.max_text_bytes {
            let raw: Vec<u8> = if stat.size == 0 {
                Vec::new()
            } else {
                let options: StreamOptions = StreamOptions {
                    bucket: self.bucket.clone(),
                    length: Some(stat.size),
                    ..StreamOptions::default()
                };
                self.client
                    .stream_object(key, options)
                    .await?
                    .read_all()
                    .await?
            };
            match String::from_utf8(raw) {
                Ok(decoded) => text = Some(decoded),
                Err(_) => preview = StoragePreviewEnum::None,
            }
        }
        Ok(StorageObjectView {
            key: key.to_owned(),
            name: name.to_owned(),
            crumbs: crumbs(&self.label, &folder),
            folder,
            size: stat.size,
            content_type,
            etag: stat.etag,
            last_modified: stat.last_modified,
            metadata: stat.metadata,
            preview,
            editable: text.is_some() && !self.read_only,
            text,
        })
    }

    /// Refuse content over [`max_upload_bytes`](Self::max_upload_bytes).
    fn check_upload_size(&self, data: &[u8]) -> Result<(), StorageBrowserError> {
        if data.len() as u64 > self.max_upload_bytes {
            return Err(StorageBrowserError::Refused(format!(
                "The file is larger than {} bytes.",
                self.max_upload_bytes
            )));
        }
        Ok(())
    }

    fn put_options(
        &self,
        content_type: String,
        metadata: IndexMap<String, String>,
    ) -> PutObjectOptions {
        PutObjectOptions {
            bucket: self.bucket.clone(),
            content_type,
            metadata,
            ..PutObjectOptions::default()
        }
    }

    /// Store a new file under `folder`: Python's `upload`. `name` may be a
    /// relative path (`"a/b.txt"`) that creates the folders it names.
    ///
    /// The panel reads the multipart body whole, so `data` is the bytes at
    /// once instead of Python's chunk reader.
    ///
    /// # Errors
    ///
    /// [`StorageBrowserError::Refused`] when the browser is read-only, the
    /// key is invalid, the key is taken and `overwrite` is off, or the file
    /// is over the upload limit.
    pub async fn upload(
        &self,
        folder: &str,
        name: &str,
        data: Vec<u8>,
        content_type: Option<&str>,
        overwrite: bool,
    ) -> Result<String, StorageBrowserError> {
        self.check_writable()?;
        let joined: String = format!(
            "{}{}",
            normalize_storage_prefix(folder)?,
            name.trim_matches('/')
        );
        let key: String = check_storage_key(&joined)?.to_owned();
        if !overwrite && self.exists(&key).await? {
            return Err(StorageBrowserError::Refused(format!(
                "{} already exists. Tick 'overwrite' to replace it.",
                repr_str(&key)
            )));
        }
        self.check_upload_size(&data)?;
        let options: PutObjectOptions = self.put_options(
            guess_storage_content_type(name, content_type),
            IndexMap::new(),
        );
        self.client.put_object(&key, data, options).await?;
        Ok(key)
    }

    /// Overwrite an existing object's content, keeping its key and
    /// metadata: Python's `replace`. A generic declared type is guessed
    /// from `filename`, then the key.
    ///
    /// # Errors
    ///
    /// [`StorageBrowserError::Refused`] when the browser is read-only, the
    /// key is invalid or the file is over the upload limit;
    /// [`StorageBrowserError::ObjectMissing`] when it is not stored.
    pub async fn replace(
        &self,
        key: &str,
        data: Vec<u8>,
        content_type: Option<&str>,
        filename: Option<&str>,
    ) -> Result<(), StorageBrowserError> {
        self.check_writable()?;
        check_storage_key(key)?;
        let stat: ObjectStat = self.stat(key).await?;
        self.check_upload_size(&data)?;
        let name: &str = filename.filter(|name| !name.is_empty()).unwrap_or(key);
        let options: PutObjectOptions = self.put_options(
            guess_storage_content_type(name, content_type),
            stat.metadata,
        );
        self.client.put_object(key, data, options).await?;
        Ok(())
    }

    /// Write edited text back, refusing when someone wrote in between:
    /// Python's `save_text`.
    ///
    /// Browsers submit a `<textarea>` with `\r\n` line ends; they are
    /// written back as `\n` when the original held no `\r\n`.
    /// `expected_etag: None` skips the concurrency check.
    ///
    /// # Errors
    ///
    /// [`StorageBrowserError::Refused`] when the browser is read-only, the
    /// key is invalid, the object is not editable text, the content is over
    /// the text limit or its `ETag` changed;
    /// [`StorageBrowserError::ObjectMissing`] when it is not stored.
    pub async fn save_text(
        &self,
        key: &str,
        text: &str,
        expected_etag: Option<&str>,
    ) -> Result<(), StorageBrowserError> {
        self.check_writable()?;
        let view: StorageObjectView = self.describe(key).await?;
        let Some(original) = view.text.as_deref().filter(|_| view.editable) else {
            return Err(StorageBrowserError::Refused(format!(
                "{} cannot be edited as text.",
                repr_str(key)
            )));
        };
        if expected_etag.is_some() && view.etag.as_deref() != expected_etag {
            return Err(StorageBrowserError::Refused(format!(
                "{} changed since you opened it. Reload and edit again.",
                repr_str(key)
            )));
        }
        let text: String = if original.contains("\r\n") {
            text.to_owned()
        } else {
            text.replace("\r\n", "\n")
        };
        if text.len() as u64 > self.max_text_bytes {
            return Err(StorageBrowserError::Refused(format!(
                "The text is larger than {} bytes.",
                self.max_text_bytes
            )));
        }
        let options: PutObjectOptions = self.put_options(view.content_type, view.metadata);
        self.client
            .put_object(key, text.into_bytes(), options)
            .await?;
        Ok(())
    }

    /// Move an object to another key, folder included: Python's `rename`.
    ///
    /// Object stores have no rename: this copies the bytes, type and
    /// metadata to `new_key`, then deletes `key`, so it costs one download
    /// and one upload of the object. A leading `/` of `new_key` is ignored.
    ///
    /// # Errors
    ///
    /// [`StorageBrowserError::Refused`] when the browser is read-only, a key
    /// is invalid, the keys are equal, or `new_key` is taken;
    /// [`StorageBrowserError::ObjectMissing`] when it is not stored.
    pub async fn rename(&self, key: &str, new_key: &str) -> Result<String, StorageBrowserError> {
        self.check_writable()?;
        check_storage_key(key)?;
        let target: String =
            check_storage_key(crate::python::strip(new_key).trim_start_matches('/'))?.to_owned();
        if target == key {
            return Err(StorageBrowserError::Refused(
                "The new name is the current one.".to_owned(),
            ));
        }
        if self.exists(&target).await? {
            return Err(StorageBrowserError::Refused(format!(
                "{} already exists.",
                repr_str(&target)
            )));
        }
        let stat: ObjectStat = self.stat(key).await?;
        let options: StreamOptions = StreamOptions {
            bucket: self.bucket.clone(),
            ..StreamOptions::default()
        };
        let data: Vec<u8> = self
            .client
            .stream_object(key, options)
            .await?
            .read_all()
            .await?;
        let content_type: String = stat
            .content_type
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| "application/octet-stream".to_owned());
        let options: PutObjectOptions = self.put_options(content_type, stat.metadata);
        self.client.put_object(&target, data, options).await?;
        self.client
            .remove_object(key, self.bucket.as_deref())
            .await?;
        Ok(target)
    }

    /// Delete one object: Python's `delete`.
    ///
    /// # Errors
    ///
    /// [`StorageBrowserError::Refused`] when the browser is read-only or
    /// the key is invalid; [`StorageBrowserError::ObjectMissing`] when it is
    /// not stored, so a double submit does not claim a second delete.
    pub async fn delete(&self, key: &str) -> Result<(), StorageBrowserError> {
        self.check_writable()?;
        check_storage_key(key)?;
        self.stat(key).await?;
        self.client
            .remove_object(key, self.bucket.as_deref())
            .await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::{LocalObjectStorageClient, LocalStorageOptions};

    fn browser(options: StorageBrowserOptions) -> StorageBrowserService {
        let directory = std::env::temp_dir().join(format!(
            "tempest-storage-browser-{}",
            uuid::Uuid::new_v4().simple()
        ));
        let store: LocalObjectStorageClient = LocalObjectStorageClient::new(
            &directory,
            "http://testserver",
            "a-signing-secret-of-at-least-32-bytes!!",
            LocalStorageOptions::default(),
        )
        .expect("store");
        StorageBrowserService::new(Arc::new(store), options).expect("browser")
    }

    #[tokio::test]
    async fn the_local_store_round_trips_through_the_browser() {
        let browser: StorageBrowserService = browser(StorageBrowserOptions {
            page_size: 2,
            ..StorageBrowserOptions::default()
        });
        for name in ["a.txt", "b/c.txt", "d.txt"] {
            browser
                .upload("", name, b"hi".to_vec(), Some("text/plain"), false)
                .await
                .expect("upload");
        }
        let listing: StorageListing = browser.browse("", 1).await.expect("browse");
        let names: Vec<&str> = listing
            .entries
            .iter()
            .map(|entry| entry.name.as_str())
            .collect();
        assert_eq!(
            (names, listing.pages, listing.total),
            (vec!["b", "a.txt"], 2, 3)
        );
        let view: StorageObjectView = browser.describe("b/c.txt").await.expect("describe");
        assert_eq!(
            (view.text.as_deref(), view.folder.as_str(), view.editable),
            (Some("hi"), "b/", true)
        );
        assert_eq!(
            browser.rename("a.txt", "/e/f.txt").await.expect("rename"),
            "e/f.txt"
        );
        assert!(!browser.exists("a.txt").await.expect("exists"));
        browser.delete("e/f.txt").await.expect("delete");
        let missing: StorageBrowserError = browser.delete("e/f.txt").await.expect_err("gone");
        assert_eq!(missing.to_string(), "'e/f.txt' is not stored.");
    }

    #[test]
    fn zero_limits_are_refused() {
        let store = Arc::new(
            LocalObjectStorageClient::new(
                std::env::temp_dir().join("tempest-storage-browser-limits"),
                "http://testserver",
                "a-signing-secret-of-at-least-32-bytes!!",
                LocalStorageOptions::default(),
            )
            .expect("store"),
        );
        let refused: StorageBrowserError = StorageBrowserService::new(
            store,
            StorageBrowserOptions {
                page_size: 0,
                ..StorageBrowserOptions::default()
            },
        )
        .expect_err("refused");
        assert_eq!(refused.to_string(), "page_size must be at least 1");
    }
}
