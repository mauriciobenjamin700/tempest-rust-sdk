//! Object storage partitioned by data subject: Python's
//! `privacy/storage.py`.
//!
//! Erasing a data subject has to reach their files too, and listing a
//! bucket to find "everything that belongs to user 42" only works when the
//! key says so. [`SubjectObjectStorage`] puts every object of a subject
//! under one prefix, `<prefix>/<subject_id>/<name>`, so export lists one
//! prefix and erasure deletes it in batch. The prefix ends in `/`: subject
//! `"1"` never matches the objects of subject `"10"`.

use std::fmt::Display;
use std::sync::Arc;

use axum::body::Bytes;
use chrono::TimeDelta;
use indexmap::IndexMap;

use crate::core::BoxFuture;
use crate::python::repr_str;
use crate::storage::{
    LocalObjectStorageClient, ObjectDeleteError, ObjectStat, ObjectStream, PresignedGetOptions,
    PresignedPost, PresignedPostOptions, PresignedPutOptions, PutObjectOptions, StorageError,
    StreamOptions,
};

/// The object-storage calls [`SubjectObjectStorage`] makes: Python's
/// `SubjectStorageClient` protocol.
///
/// [`LocalObjectStorageClient`] and (feature `s3`)
/// [`AsyncS3Client`](crate::storage::AsyncS3Client) implement it, with
/// the signatures of their own methods.
pub trait SubjectStorageClient: Send + Sync {
    /// Upload one object and return its `ETag`.
    fn put_object<'a>(
        &'a self,
        key: &'a str,
        data: Bytes,
        options: PutObjectOptions,
    ) -> BoxFuture<'a, Result<String, StorageError>>;

    /// A temporary download URL.
    ///
    /// # Errors
    ///
    /// The client's [`StorageError`].
    fn presigned_get_url(
        &self,
        key: &str,
        options: PresignedGetOptions,
    ) -> Result<String, StorageError>;

    /// A temporary upload URL.
    ///
    /// # Errors
    ///
    /// The client's [`StorageError`].
    fn presigned_put_url(
        &self,
        key: &str,
        options: &PresignedPutOptions,
    ) -> Result<String, StorageError>;

    /// A form upload capped at `max_bytes`.
    ///
    /// # Errors
    ///
    /// The client's [`StorageError`].
    fn presigned_post_policy(
        &self,
        key: &str,
        max_bytes: u64,
        options: PresignedPostOptions,
    ) -> Result<PresignedPost, StorageError>;

    /// An object's metadata, without downloading it.
    fn stat_object<'a>(
        &'a self,
        key: &'a str,
        bucket: Option<&'a str>,
    ) -> BoxFuture<'a, Result<ObjectStat, StorageError>>;

    /// An object, or one byte range of it, as a chunk stream.
    fn stream_object<'a>(
        &'a self,
        key: &'a str,
        options: StreamOptions,
    ) -> BoxFuture<'a, Result<ObjectStream, StorageError>>;

    /// The object keys under `prefix`.
    fn list_objects<'a>(
        &'a self,
        prefix: &'a str,
        bucket: Option<&'a str>,
        recursive: bool,
    ) -> BoxFuture<'a, Result<Vec<String>, StorageError>>;

    /// Delete one object; absent is not an error.
    fn remove_object<'a>(
        &'a self,
        key: &'a str,
        bucket: Option<&'a str>,
    ) -> BoxFuture<'a, Result<(), StorageError>>;

    /// Delete many objects and report the keys the store refused.
    fn remove_objects<'a>(
        &'a self,
        keys: Vec<String>,
        bucket: Option<&'a str>,
    ) -> BoxFuture<'a, Result<Vec<ObjectDeleteError>, StorageError>>;
}

/// Implement [`SubjectStorageClient`] by calling the client's own methods
/// of the same name.
macro_rules! subject_storage_client {
    ($client:ty) => {
        impl SubjectStorageClient for $client {
            fn put_object<'a>(
                &'a self,
                key: &'a str,
                data: Bytes,
                options: PutObjectOptions,
            ) -> BoxFuture<'a, Result<String, StorageError>> {
                Box::pin(<$client>::put_object(self, key, data, options))
            }

            fn presigned_get_url(
                &self,
                key: &str,
                options: PresignedGetOptions,
            ) -> Result<String, StorageError> {
                <$client>::presigned_get_url(self, key, options)
            }

            fn presigned_put_url(
                &self,
                key: &str,
                options: &PresignedPutOptions,
            ) -> Result<String, StorageError> {
                <$client>::presigned_put_url(self, key, options)
            }

            fn presigned_post_policy(
                &self,
                key: &str,
                max_bytes: u64,
                options: PresignedPostOptions,
            ) -> Result<PresignedPost, StorageError> {
                <$client>::presigned_post_policy(self, key, max_bytes, options)
            }

            fn stat_object<'a>(
                &'a self,
                key: &'a str,
                bucket: Option<&'a str>,
            ) -> BoxFuture<'a, Result<ObjectStat, StorageError>> {
                Box::pin(<$client>::stat_object(self, key, bucket))
            }

            fn stream_object<'a>(
                &'a self,
                key: &'a str,
                options: StreamOptions,
            ) -> BoxFuture<'a, Result<ObjectStream, StorageError>> {
                Box::pin(<$client>::stream_object(self, key, options))
            }

            fn list_objects<'a>(
                &'a self,
                prefix: &'a str,
                bucket: Option<&'a str>,
                recursive: bool,
            ) -> BoxFuture<'a, Result<Vec<String>, StorageError>> {
                Box::pin(<$client>::list_objects(self, prefix, bucket, recursive))
            }

            fn remove_object<'a>(
                &'a self,
                key: &'a str,
                bucket: Option<&'a str>,
            ) -> BoxFuture<'a, Result<(), StorageError>> {
                Box::pin(<$client>::remove_object(self, key, bucket))
            }

            fn remove_objects<'a>(
                &'a self,
                keys: Vec<String>,
                bucket: Option<&'a str>,
            ) -> BoxFuture<'a, Result<Vec<ObjectDeleteError>, StorageError>> {
                Box::pin(<$client>::remove_objects(self, keys, bucket))
            }
        }
    };
}

subject_storage_client!(LocalObjectStorageClient);
#[cfg(feature = "s3")]
subject_storage_client!(crate::storage::AsyncS3Client);
#[cfg(feature = "testing")]
subject_storage_client!(crate::testing::fakes::FakeObjectStorageClient);

/// The store refused to delete some of a subject's objects: Python's
/// `SubjectErasureError`.
///
/// Its `Display` names the count and the first five keys, as Python's
/// `str()`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubjectErasureError {
    /// The subject whose prefix was being erased.
    pub subject_id: String,
    /// One entry per key that was not deleted, with the store's code and
    /// message.
    pub errors: Vec<ObjectDeleteError>,
}

impl Display for SubjectErasureError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let sample: Vec<String> = self
            .errors
            .iter()
            .take(5)
            .map(|error| format!("{} ({})", error.key, error.code))
            .collect();
        write!(
            formatter,
            "{} object(s) of subject {} were not deleted: {}",
            self.errors.len(),
            repr_str(&self.subject_id),
            sample.join(", ")
        )
    }
}

impl std::error::Error for SubjectErasureError {}

/// Validate one path segment of a subject key: Python's `_segment`.
fn segment<'a>(value: &'a str, what: &str) -> Result<&'a str, StorageError> {
    if value.is_empty() || value == "." || value == ".." || value.contains('/') {
        return Err(StorageError::Invalid(format!(
            "{what} must be a non-empty path segment without '/', got {}",
            repr_str(value)
        )));
    }
    Ok(value)
}

/// The optional arguments of [`SubjectObjectStorage::new`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubjectObjectStorageOptions {
    /// Root prefix every subject lives under. Leading and trailing slashes
    /// are stripped; inner slashes are allowed (`"tenants/acme/users"`).
    /// Default `"subjects"`.
    pub prefix: String,
    /// Bucket for every operation; `None` uses the client's default bucket.
    pub bucket: Option<String>,
}

impl Default for SubjectObjectStorageOptions {
    fn default() -> Self {
        Self {
            prefix: "subjects".to_owned(),
            bucket: None,
        }
    }
}

/// The optional arguments of [`SubjectObjectStorage::put`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubjectPutOptions {
    /// MIME type. Default `application/octet-stream`.
    pub content_type: String,
    /// User metadata.
    pub metadata: IndexMap<String, String>,
}

impl Default for SubjectPutOptions {
    fn default() -> Self {
        Self {
            content_type: "application/octet-stream".to_owned(),
            metadata: IndexMap::new(),
        }
    }
}

/// The optional arguments of [`SubjectObjectStorage::presign`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubjectPresignOptions {
    /// URL lifetime; at most 7 days. Default one hour.
    pub expires: TimeDelta,
    /// Name presented to the client.
    pub filename: Option<String>,
    /// `Content-Type` the link answers with, a bare `type/subtype`: the
    /// type the server checked, not the uploader's declaration.
    pub media_type: Option<String>,
    /// `true` forces a download; `false` asks for `inline`, granted only
    /// to inline-safe types.
    pub as_attachment: Option<bool>,
}

impl Default for SubjectPresignOptions {
    fn default() -> Self {
        Self {
            expires: TimeDelta::hours(1),
            filename: None,
            media_type: None,
            as_attachment: None,
        }
    }
}

/// The optional arguments of [`SubjectObjectStorage::presign_put`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SubjectPresignPutOptions {
    /// URL lifetime; at most 7 days. Default 15 minutes, as the clients'
    /// `presigned_put_url`.
    pub expires: TimeDelta,
}

impl Default for SubjectPresignPutOptions {
    fn default() -> Self {
        Self {
            expires: TimeDelta::minutes(15),
        }
    }
}

/// The optional arguments of [`SubjectObjectStorage::read`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SubjectReadOptions {
    /// Read at most this many bytes; `None` reads the whole object.
    pub max_bytes: Option<u64>,
}

/// The optional arguments of [`SubjectObjectStorage::presign_post`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubjectPresignPostOptions {
    /// The only `Content-Type` accepted; `None` leaves it free.
    pub content_type: Option<String>,
    /// Smallest accepted file. Default `0`.
    pub min_bytes: u64,
    /// Lifetime; at most 7 days. Default 15 minutes.
    pub expires: TimeDelta,
}

impl Default for SubjectPresignPostOptions {
    fn default() -> Self {
        Self {
            content_type: None,
            min_bytes: 0,
            expires: TimeDelta::minutes(15),
        }
    }
}

/// Store objects under a per-subject prefix and erase them in batch.
///
/// The subject id is anything [`Display`]: its text is the key segment,
/// as Python's `str()`.
#[derive(Clone)]
pub struct SubjectObjectStorage {
    client: Arc<dyn SubjectStorageClient>,
    prefix: String,
    bucket: Option<String>,
}

impl std::fmt::Debug for SubjectObjectStorage {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("SubjectObjectStorage")
            .field("prefix", &self.prefix)
            .field("bucket", &self.bucket)
            .finish_non_exhaustive()
    }
}

impl SubjectObjectStorage {
    /// Wrap `client`.
    ///
    /// # Errors
    ///
    /// [`StorageError::Invalid`] when the prefix is empty after stripping
    /// slashes or holds an empty, `.` or `..` segment.
    pub fn new(
        client: Arc<dyn SubjectStorageClient>,
        options: SubjectObjectStorageOptions,
    ) -> Result<Self, StorageError> {
        let cleaned: &str = options.prefix.trim_matches('/');
        for part in cleaned.split('/') {
            segment(part, "prefix segment")?;
        }
        Ok(Self {
            client,
            prefix: cleaned.to_owned(),
            bucket: options.bucket,
        })
    }

    /// The root prefix, without surrounding slashes.
    #[must_use]
    pub fn prefix(&self) -> &str {
        &self.prefix
    }

    /// The bucket override; `None` uses the client's default.
    #[must_use]
    pub fn bucket(&self) -> Option<&str> {
        self.bucket.as_deref()
    }

    /// The key prefix holding every object of a subject:
    /// `"<prefix>/<subject_id>/"`, trailing slash included.
    ///
    /// # Errors
    ///
    /// [`StorageError::Invalid`] when the subject id's text is empty,
    /// `.`/`..`, or holds a `/`.
    pub fn subject_prefix(&self, subject_id: impl Display) -> Result<String, StorageError> {
        let subject: String = subject_id.to_string();
        Ok(format!(
            "{}/{}/",
            self.prefix,
            segment(&subject, "subject_id")?
        ))
    }

    /// The full object key of one subject's object:
    /// `"<prefix>/<subject_id>/<name>"`. Inner slashes are allowed in
    /// `name` (`"exports/2026.zip"`).
    ///
    /// # Errors
    ///
    /// [`StorageError::Invalid`] when the subject id is not a valid segment,
    /// or `name` is empty, starts with `/`, or holds an empty, `.` or `..`
    /// segment: anything that could step outside the subject's prefix.
    pub fn key(&self, subject_id: impl Display, name: &str) -> Result<String, StorageError> {
        for part in name.split('/') {
            segment(part, "name segment")?;
        }
        Ok(format!("{}{name}", self.subject_prefix(subject_id)?))
    }

    /// Upload an object under the subject's prefix and return the key.
    ///
    /// # Errors
    ///
    /// [`StorageError::Invalid`] for an invalid subject id or name, and the
    /// client's errors.
    pub async fn put(
        &self,
        subject_id: impl Display,
        name: &str,
        data: impl Into<Bytes>,
        options: SubjectPutOptions,
    ) -> Result<String, StorageError> {
        let key: String = self.key(subject_id, name)?;
        self.client
            .put_object(
                &key,
                data.into(),
                PutObjectOptions {
                    bucket: self.bucket.clone(),
                    content_type: options.content_type,
                    metadata: options.metadata,
                    ..PutObjectOptions::default()
                },
            )
            .await?;
        Ok(key)
    }

    /// A temporary download URL for one subject's object.
    ///
    /// # Errors
    ///
    /// [`StorageError::Invalid`] for an invalid subject id or name, or a
    /// `media_type` that is not a bare `type/subtype`.
    pub fn presign(
        &self,
        subject_id: impl Display,
        name: &str,
        options: SubjectPresignOptions,
    ) -> Result<String, StorageError> {
        self.client.presigned_get_url(
            &self.key(subject_id, name)?,
            PresignedGetOptions {
                bucket: self.bucket.clone(),
                expires: options.expires,
                filename: options.filename,
                media_type: options.media_type,
                as_attachment: options.as_attachment,
            },
        )
    }

    /// A temporary upload URL for one subject's object.
    ///
    /// The URL only reaches `key(subject_id, name)`: the subject prefix is
    /// fixed by the server when it signs, never by the uploader. Nothing
    /// about the payload is signed, so verify the object with
    /// [`stat`](Self::stat) and [`read`](Self::read) before trusting it, or
    /// issue [`presign_post`](Self::presign_post), whose size and type the
    /// store enforces.
    ///
    /// # Errors
    ///
    /// [`StorageError::Invalid`] for an invalid subject id or name,
    /// [`StorageError::Disabled`].
    pub fn presign_put(
        &self,
        subject_id: impl Display,
        name: &str,
        options: SubjectPresignPutOptions,
    ) -> Result<String, StorageError> {
        self.client.presigned_put_url(
            &self.key(subject_id, name)?,
            &PresignedPutOptions {
                bucket: self.bucket.clone(),
                expires: options.expires,
            },
        )
    }

    /// A form upload for one subject's object, capped at `max_bytes` by
    /// the store before the bytes are stored.
    ///
    /// # Errors
    ///
    /// [`StorageError::Invalid`] for an invalid subject id or name, or
    /// invalid limits or `content_type`; [`StorageError::Disabled`].
    pub fn presign_post(
        &self,
        subject_id: impl Display,
        name: &str,
        max_bytes: u64,
        options: SubjectPresignPostOptions,
    ) -> Result<PresignedPost, StorageError> {
        self.client.presigned_post_policy(
            &self.key(subject_id, name)?,
            max_bytes,
            PresignedPostOptions {
                content_type: options.content_type,
                min_bytes: options.min_bytes,
                bucket: self.bucket.clone(),
                expires: options.expires,
            },
        )
    }

    /// One subject's object metadata, as the store reports it.
    ///
    /// # Errors
    ///
    /// [`StorageError::Invalid`] for an invalid subject id or name, and the
    /// client's not-found error when the object is missing.
    pub async fn stat(
        &self,
        subject_id: impl Display,
        name: &str,
    ) -> Result<ObjectStat, StorageError> {
        let key: String = self.key(subject_id, name)?;
        self.client.stat_object(&key, self.bucket.as_deref()).await
    }

    /// Read one subject's object into memory, optionally capped.
    ///
    /// With `max_bytes`, only the first `max_bytes` bytes are requested
    /// from the store (a `Range` read), and reading stops there even if the
    /// store answers with more. To detect "too large", pass `limit + 1`
    /// and compare the length.
    ///
    /// # Errors
    ///
    /// [`StorageError::Invalid`] for an invalid subject id or name, or a
    /// `max_bytes` of `0`; the client's errors.
    pub async fn read(
        &self,
        subject_id: impl Display,
        name: &str,
        options: SubjectReadOptions,
    ) -> Result<Vec<u8>, StorageError> {
        let max_bytes: Option<u64> = options.max_bytes;
        if max_bytes == Some(0) {
            return Err(StorageError::Invalid(
                "max_bytes must be at least 1, got 0".to_owned(),
            ));
        }
        let key: String = self.key(subject_id, name)?;
        let mut stream: ObjectStream = self
            .client
            .stream_object(
                &key,
                StreamOptions {
                    bucket: self.bucket.clone(),
                    length: max_bytes,
                    ..StreamOptions::default()
                },
            )
            .await?;
        let limit: Option<usize> =
            max_bytes.map(|limit| usize::try_from(limit).unwrap_or(usize::MAX));
        let mut buffer: Vec<u8> = Vec::new();
        while let Some(chunk) = stream.next_chunk().await {
            buffer.extend_from_slice(&chunk?);
            if limit.is_some_and(|limit| buffer.len() >= limit) {
                break;
            }
        }
        if let Some(limit) = limit {
            buffer.truncate(limit);
        }
        Ok(buffer)
    }

    /// Every object name of a subject, relative to its prefix, sorted.
    ///
    /// # Errors
    ///
    /// [`StorageError::Invalid`] for an invalid subject id; the client's
    /// errors.
    pub async fn names(&self, subject_id: impl Display) -> Result<Vec<String>, StorageError> {
        let prefix: String = self.subject_prefix(subject_id)?;
        let keys: Vec<String> = self
            .client
            .list_objects(&prefix, self.bucket.as_deref(), true)
            .await?;
        let mut names: Vec<String> = keys
            .into_iter()
            .map(|key| {
                key.strip_prefix(&prefix)
                    .map_or(key.clone(), ToOwned::to_owned)
            })
            .collect();
        names.sort();
        Ok(names)
    }

    /// Delete one object of a subject.
    ///
    /// # Errors
    ///
    /// [`StorageError::Invalid`] for an invalid subject id or name; the
    /// client's errors.
    pub async fn delete(&self, subject_id: impl Display, name: &str) -> Result<(), StorageError> {
        let key: String = self.key(subject_id, name)?;
        self.client
            .remove_object(&key, self.bucket.as_deref())
            .await
    }

    /// Erase every object under the subject's prefix and return how many
    /// were deleted.
    ///
    /// Lists the prefix and removes the keys in batch (one S3
    /// `DeleteObjects` request per 1000 keys). Objects of other subjects are
    /// never listed, so never deleted. Calling it again returns `0`.
    ///
    /// # Errors
    ///
    /// [`StorageError::Invalid`] for an invalid subject id;
    /// [`StorageError::SubjectErasure`] when the store refused some keys
    /// (the others are deleted); the client's errors.
    pub async fn delete_all(&self, subject_id: impl Display) -> Result<u64, StorageError> {
        let subject: String = subject_id.to_string();
        let prefix: String = self.subject_prefix(&subject)?;
        let keys: Vec<String> = self
            .client
            .list_objects(&prefix, self.bucket.as_deref(), true)
            .await?;
        if keys.is_empty() {
            return Ok(0);
        }
        let count: u64 = keys.len() as u64;
        let errors: Vec<ObjectDeleteError> = self
            .client
            .remove_objects(keys, self.bucket.as_deref())
            .await?;
        if !errors.is_empty() {
            return Err(StorageError::SubjectErasure(SubjectErasureError {
                subject_id: subject,
                errors,
            }));
        }
        Ok(count)
    }
}
