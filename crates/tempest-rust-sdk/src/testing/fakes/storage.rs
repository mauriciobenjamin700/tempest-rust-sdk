//! An object store in memory: the port of `testing/fakes/storage.py`.

use std::collections::HashSet;

use axum::body::Bytes;
use chrono::{DateTime, TimeDelta, Utc};
use indexmap::{IndexMap, IndexSet};
use md5::{Digest, Md5};

use super::control::{Shared, Steering, steerable};
use crate::core::BoxFuture;
use crate::schemas::link_headers::urlencode;
use crate::storage::{
    DownloadableStore, LocalObjectNotFoundError, ObjectDeleteError, ObjectStat, ObjectStream,
    PresignedGetOptions, PresignedPost, PresignedPostOptions, PresignedPutOptions,
    PutObjectOptions, StorageError, StreamOptions, check_post_limits, download_overrides,
};

/// Bucket of a call that names none.
pub const DEFAULT_FAKE_BUCKET: &str = "fake-bucket";

#[derive(Clone)]
struct StoredObject {
    data: Bytes,
    content_type: String,
    metadata: IndexMap<String, String>,
    last_modified: DateTime<Utc>,
}

#[derive(Default)]
struct State {
    steering: Steering<StorageError>,
    buckets: IndexMap<String, IndexMap<String, StoredObject>>,
    refused: HashSet<String>,
    deleted: Vec<String>,
}

/// An object store that keeps everything in memory.
///
/// It has the methods of [`LocalObjectStorageClient`] and `AsyncS3Client`
/// that an application calls, and it is a [`SubjectStorageClient`] and a
/// [`DownloadableStore`]. A link it signs points to `https://fake-storage`
/// and is never served.
///
/// [`LocalObjectStorageClient`]: crate::storage::LocalObjectStorageClient
/// [`SubjectStorageClient`]: crate::privacy::SubjectStorageClient
///
/// ```
/// use tempest_rust_sdk::storage::PutObjectOptions;
/// use tempest_rust_sdk::testing::fakes::FakeObjectStorageClient;
///
/// # tokio::runtime::Runtime::new().unwrap().block_on(async {
/// let storage = FakeObjectStorageClient::default();
/// storage.put_object("hello.txt", "hello", PutObjectOptions::default()).await?;
/// assert_eq!(storage.objects()["hello.txt"], "hello");
/// # Ok::<(), tempest_rust_sdk::storage::StorageError>(())
/// # }).unwrap();
/// ```
#[derive(Debug, Clone)]
pub struct FakeObjectStorageClient {
    state: Shared<State>,
    default_bucket: String,
}

steerable!(FakeObjectStorageClient, StorageError);

impl Default for FakeObjectStorageClient {
    fn default() -> Self {
        Self::new(DEFAULT_FAKE_BUCKET)
    }
}

fn etag_of(data: &[u8]) -> String {
    use std::fmt::Write;
    Md5::digest(data)
        .iter()
        .fold(String::new(), |mut hex, byte| {
            let _ = write!(hex, "{byte:02x}");
            hex
        })
}

/// The object `key` of `bucket`.
fn stored<'s>(state: &'s State, bucket: &str, key: &str) -> Result<&'s StoredObject, StorageError> {
    state
        .buckets
        .get(bucket)
        .and_then(|objects| objects.get(key))
        .ok_or_else(|| {
            StorageError::NotFound(LocalObjectNotFoundError {
                bucket: bucket.to_owned(),
                key: key.to_owned(),
            })
        })
}

/// Delete `key` from `bucket`; a key that is not there is not logged.
fn delete(state: &mut State, bucket: &str, key: &str) {
    let removed: Option<StoredObject> = state
        .buckets
        .get_mut(bucket)
        .and_then(|objects| objects.shift_remove(key));
    if removed.is_some() {
        state.deleted.push(key.to_owned());
    }
}

#[expect(
    clippy::unused_async,
    reason = "the signatures of the clients it stands in for"
)]
impl FakeObjectStorageClient {
    /// An empty store whose calls without a bucket go to `default_bucket`.
    #[must_use]
    pub fn new(default_bucket: impl Into<String>) -> Self {
        Self {
            state: Shared::default(),
            default_bucket: default_bucket.into(),
        }
    }

    /// The bucket of a call that names none.
    #[must_use]
    pub fn default_bucket(&self) -> &str {
        &self.default_bucket
    }

    /// The bucket a call lands in.
    fn bucket<'a>(&'a self, bucket: Option<&'a str>) -> &'a str {
        bucket
            .filter(|bucket| !bucket.is_empty())
            .unwrap_or(&self.default_bucket)
    }

    /// The bytes of the default bucket, by key.
    #[must_use]
    pub fn objects(&self) -> IndexMap<String, Bytes> {
        self.bucket_objects(&self.default_bucket)
    }

    /// The bytes of `bucket`, by key.
    #[must_use]
    pub fn bucket_objects(&self, bucket: &str) -> IndexMap<String, Bytes> {
        self.state
            .lock()
            .buckets
            .get(bucket)
            .into_iter()
            .flatten()
            .map(|(key, object)| (key.clone(), object.data.clone()))
            .collect()
    }

    /// Refuse to delete `keys`, in any bucket, from now on.
    pub fn fail_delete(&self, keys: impl IntoIterator<Item = impl Into<String>>) {
        self.state
            .lock()
            .refused
            .extend(keys.into_iter().map(Into::into));
    }

    /// The keys deleted, in order; one that was not there is left out.
    #[must_use]
    pub fn deleted(&self) -> Vec<String> {
        self.state.lock().deleted.clone()
    }

    /// Store `data` and return its `ETag`, the MD5 in hexadecimal.
    ///
    /// # Errors
    ///
    /// The queued [`StorageError`].
    pub async fn put_object(
        &self,
        key: &str,
        data: impl Into<Bytes>,
        options: PutObjectOptions,
    ) -> Result<String, StorageError> {
        let mut state = self.state.lock();
        state.steering.record("put_object")?;
        let data: Bytes = data.into();
        let etag: String = etag_of(&data);
        let bucket: &str = self.bucket(options.bucket.as_deref());
        state.buckets.entry(bucket.to_owned()).or_default().insert(
            key.to_owned(),
            StoredObject {
                data,
                content_type: options.content_type,
                metadata: options.metadata,
                last_modified: Utc::now(),
            },
        );
        Ok(etag)
    }

    /// A download link:
    /// `https://fake-storage/<bucket>/<key>?expires=<seconds>`, plus the
    /// `response-*` overrides.
    ///
    /// # Errors
    ///
    /// [`StorageError::Invalid`] when `media_type` is not a bare
    /// `type/subtype`, or the queued error.
    pub fn presigned_get_url(
        &self,
        key: &str,
        options: PresignedGetOptions,
    ) -> Result<String, StorageError> {
        self.state.lock().steering.record("presigned_get_url")?;
        let PresignedGetOptions {
            bucket,
            expires,
            filename,
            media_type,
            as_attachment,
        } = options;
        let overrides: IndexMap<String, String> = download_overrides(
            key,
            filename.as_deref(),
            media_type.as_deref(),
            as_attachment,
        )?;
        let mut query: Vec<(String, String)> =
            vec![("expires".to_owned(), expires.num_seconds().to_string())];
        query.extend(overrides);
        Ok(format!(
            "https://fake-storage/{}/{key}?{}",
            self.bucket(bucket.as_deref()),
            urlencode(&query)
        ))
    }

    /// An upload link.
    ///
    /// # Errors
    ///
    /// The queued [`StorageError`].
    pub fn presigned_put_url(
        &self,
        key: &str,
        options: &PresignedPutOptions,
    ) -> Result<String, StorageError> {
        self.state.lock().steering.record("presigned_put_url")?;
        Ok(format!(
            "https://fake-storage/{}/{key}?method=PUT&expires={}",
            self.bucket(options.bucket.as_deref()),
            options.expires.num_seconds()
        ))
    }

    /// A form upload, with its limits in the fields `x-fake-*`.
    ///
    /// # Errors
    ///
    /// [`StorageError::Invalid`] when `max_bytes` is zero or `min_bytes`
    /// exceeds it, or the queued error.
    pub fn presigned_post_policy(
        &self,
        key: &str,
        max_bytes: u64,
        options: PresignedPostOptions,
    ) -> Result<PresignedPost, StorageError> {
        self.state.lock().steering.record("presigned_post_policy")?;
        check_post_limits(options.min_bytes, max_bytes)?;
        let expires: TimeDelta = options.expires;
        let mut fields: IndexMap<String, String> = IndexMap::from_iter([
            ("key".to_owned(), key.to_owned()),
            (
                "x-fake-content-length-range".to_owned(),
                format!("{},{max_bytes}", options.min_bytes),
            ),
            (
                "x-fake-expires".to_owned(),
                expires.num_seconds().to_string(),
            ),
        ]);
        if let Some(content_type) = options.content_type {
            fields.insert("Content-Type".to_owned(), content_type);
        }
        Ok(PresignedPost {
            url: format!(
                "https://fake-storage/{}",
                self.bucket(options.bucket.as_deref())
            ),
            max_bytes,
            fields,
        })
    }

    /// The metadata of an object.
    ///
    /// # Errors
    ///
    /// [`StorageError::NotFound`] when there is no such object, or the
    /// queued error.
    pub async fn stat_object(
        &self,
        key: &str,
        bucket: Option<&str>,
    ) -> Result<ObjectStat, StorageError> {
        let mut state = self.state.lock();
        state.steering.record("stat_object")?;
        let bucket: &str = self.bucket(bucket);
        let object: &StoredObject = stored(&state, bucket, key)?;
        Ok(ObjectStat {
            bucket: bucket.to_owned(),
            key: key.to_owned(),
            size: object.data.len() as u64,
            etag: Some(etag_of(&object.data)),
            content_type: Some(object.content_type.clone()),
            last_modified: Some(object.last_modified),
            metadata: object.metadata.clone(),
        })
    }

    /// An object, or one range of it, in chunks.
    ///
    /// # Errors
    ///
    /// [`StorageError::Invalid`] when `length` or `chunk_size` is zero,
    /// [`StorageError::NotFound`] when there is no such object, or the
    /// queued error.
    pub async fn stream_object(
        &self,
        key: &str,
        options: StreamOptions,
    ) -> Result<ObjectStream, StorageError> {
        let mut state = self.state.lock();
        state.steering.record("stream_object")?;
        let invalid = |message: &str| Err(StorageError::Invalid(message.to_owned()));
        if options.length == Some(0) {
            return invalid("length must be at least 1; pass None to read to the end");
        }
        if options.chunk_size == 0 {
            return invalid("chunk_size must be at least 1");
        }
        let data: Bytes = stored(&state, self.bucket(options.bucket.as_deref()), key)?
            .data
            .clone();
        let clamp =
            |position: u64| usize::try_from(position).map_or(data.len(), |at| at.min(data.len()));
        let end: usize = options.length.map_or(data.len(), |length| {
            clamp(options.offset.saturating_add(length))
        });
        let part: Bytes = data.slice(clamp(options.offset)..end);
        let chunk_size: usize = options.chunk_size;
        let starts = (0..part.len()).step_by(chunk_size);
        Ok(ObjectStream::spawn(starts.map(move |start| {
            let end: usize = start.saturating_add(chunk_size).min(part.len());
            Ok(part[start..end].to_vec())
        })))
    }

    /// The keys that start with `prefix`, sorted. `recursive` makes no
    /// difference: the fake has no folders.
    ///
    /// # Errors
    ///
    /// The queued [`StorageError`].
    pub async fn list_objects(
        &self,
        prefix: &str,
        bucket: Option<&str>,
        _recursive: bool,
    ) -> Result<Vec<String>, StorageError> {
        let mut state = self.state.lock();
        state.steering.record("list_objects")?;
        let mut keys: Vec<String> = state
            .buckets
            .get(self.bucket(bucket))
            .into_iter()
            .flat_map(IndexMap::keys)
            .filter(|key| key.starts_with(prefix))
            .cloned()
            .collect();
        keys.sort();
        Ok(keys)
    }

    /// Delete one object; absent is not an error.
    ///
    /// # Errors
    ///
    /// [`StorageError::Io`] of kind `PermissionDenied` for a key given to
    /// [`fail_delete`](Self::fail_delete), or the queued error.
    pub async fn remove_object(&self, key: &str, bucket: Option<&str>) -> Result<(), StorageError> {
        let mut state = self.state.lock();
        state.steering.record("remove_object")?;
        if state.refused.contains(key) {
            return Err(StorageError::Io(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                format!("AccessDenied: {key}"),
            )));
        }
        delete(&mut state, self.bucket(bucket), key);
        Ok(())
    }

    /// Delete many objects and report the keys that stay, those given to
    /// [`fail_delete`](Self::fail_delete).
    ///
    /// # Errors
    ///
    /// The queued [`StorageError`].
    pub async fn remove_objects(
        &self,
        keys: impl IntoIterator<Item = impl Into<String>>,
        bucket: Option<&str>,
    ) -> Result<Vec<ObjectDeleteError>, StorageError> {
        let keys: IndexSet<String> = keys.into_iter().map(Into::into).collect();
        let mut state = self.state.lock();
        state.steering.record("remove_objects")?;
        let mut errors: Vec<ObjectDeleteError> = Vec::new();
        for key in keys {
            if state.refused.contains(&key) {
                errors.push(ObjectDeleteError {
                    key,
                    code: "AccessDenied".to_owned(),
                    message: "refused by FakeObjectStorageClient".to_owned(),
                });
            } else {
                delete(&mut state, self.bucket(bucket), &key);
            }
        }
        Ok(errors)
    }
}

impl DownloadableStore for FakeObjectStorageClient {
    fn stat_object<'a>(
        &'a self,
        key: &'a str,
        bucket: Option<&'a str>,
    ) -> BoxFuture<'a, Result<ObjectStat, StorageError>> {
        Box::pin(Self::stat_object(self, key, bucket))
    }

    fn stream_object<'a>(
        &'a self,
        key: &'a str,
        options: StreamOptions,
    ) -> BoxFuture<'a, Result<ObjectStream, StorageError>> {
        Box::pin(Self::stream_object(self, key, options))
    }
}
