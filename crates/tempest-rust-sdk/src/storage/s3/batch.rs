//! The batch calls of the S3 client: many objects under a concurrency
//! ceiling, fail-fast, results in input order.

use std::future::Future;
use std::sync::Arc;

use axum::body::Bytes;
use chrono::TimeDelta;
use indexmap::IndexMap;
use tokio::sync::Semaphore;
use tokio::task::JoinSet;

use super::AsyncMinioClient;
use crate::storage::error::StorageError;
use crate::storage::local::{PresignedGetOptions, PutObjectOptions};

/// One object of an [`AsyncMinioClient::put_objects`] batch: Python's
/// `PutObjectItem`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PutObjectItem {
    /// Destination key.
    pub key: String,
    /// Payload.
    pub data: Bytes,
    /// MIME type. Default `application/octet-stream`.
    pub content_type: String,
    /// User metadata, plain names.
    pub metadata: IndexMap<String, String>,
    /// Multipart chunk size, at least 5 MiB. Default 10 MiB.
    pub part_size: u64,
}

impl PutObjectItem {
    /// An item with the default content type, no metadata and 10 MiB parts.
    #[must_use]
    pub fn new(key: impl Into<String>, data: impl Into<Bytes>) -> Self {
        let defaults: PutObjectOptions = PutObjectOptions::default();
        Self {
            key: key.into(),
            data: data.into(),
            content_type: defaults.content_type,
            metadata: defaults.metadata,
            part_size: defaults.part_size,
        }
    }
}

/// Options of [`AsyncMinioClient::put_objects`] and
/// [`AsyncMinioClient::get_objects_bytes`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BatchOptions {
    /// Bucket of every object; `None` for the default.
    pub bucket: Option<String>,
    /// Most operations in flight at once; at least 1. Default 16.
    pub max_concurrency: usize,
}

impl Default for BatchOptions {
    fn default() -> Self {
        Self {
            bucket: None,
            max_concurrency: 16,
        }
    }
}

/// Options of [`AsyncMinioClient::presigned_get_urls`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PresignedGetUrlsOptions {
    /// Bucket of every key; `None` for the default.
    pub bucket: Option<String>,
    /// Lifetime of every URL; at most seven days. Default one hour.
    pub expires: TimeDelta,
    /// Most signings at once; at least 1. Default 16.
    pub max_concurrency: usize,
}

impl Default for PresignedGetUrlsOptions {
    fn default() -> Self {
        Self {
            bucket: None,
            expires: TimeDelta::hours(1),
            max_concurrency: 16,
        }
    }
}

fn check_concurrency(max_concurrency: usize) -> Result<(), StorageError> {
    if max_concurrency < 1 {
        return Err(StorageError::Invalid(
            "max_concurrency must be at least 1".to_owned(),
        ));
    }
    Ok(())
}

fn unique(keys: impl IntoIterator<Item = impl Into<String>>) -> Vec<String> {
    let mut seen: Vec<String> = Vec::new();
    for key in keys {
        let key: String = key.into();
        if !seen.contains(&key) {
            seen.push(key);
        }
    }
    seen
}

/// Python's `_gather_bounded`: run `operations` with at most
/// `max_concurrency` in flight; the first error aborts the rest.
async fn gather_bounded<T, F>(
    operations: Vec<F>,
    max_concurrency: usize,
) -> Result<Vec<T>, StorageError>
where
    T: Send + 'static,
    F: Future<Output = Result<T, StorageError>> + Send + 'static,
{
    let semaphore: Arc<Semaphore> = Arc::new(Semaphore::new(max_concurrency));
    let mut tasks: JoinSet<(usize, Result<T, StorageError>)> = JoinSet::new();
    let total: usize = operations.len();
    for (index, operation) in operations.into_iter().enumerate() {
        let semaphore: Arc<Semaphore> = Arc::clone(&semaphore);
        tasks.spawn(async move {
            let Ok(_permit) = semaphore.acquire_owned().await else {
                return (
                    index,
                    Err(StorageError::Invalid("semaphore closed".to_owned())),
                );
            };
            (index, operation.await)
        });
    }
    let mut results: Vec<Option<T>> = (0..total).map(|_| None).collect();
    while let Some(joined) = tasks.join_next().await {
        let (index, result) =
            joined.map_err(|error| StorageError::Io(std::io::Error::other(error)))?;
        match result {
            Ok(value) => results[index] = Some(value),
            Err(error) => {
                tasks.abort_all();
                return Err(error);
            }
        }
    }
    Ok(results.into_iter().flatten().collect())
}

impl AsyncMinioClient {
    /// Presigned download URLs for many keys (duplicates collapse), in key
    /// order.
    ///
    /// # Errors
    ///
    /// [`StorageError::Invalid`] when `max_concurrency` is zero, and the
    /// first error of [`presigned_get_url`](Self::presigned_get_url).
    pub fn presigned_get_urls<I, K>(
        &self,
        keys: I,
        options: &PresignedGetUrlsOptions,
    ) -> Result<IndexMap<String, String>, StorageError>
    where
        I: IntoIterator<Item = K>,
        K: Into<String>,
    {
        let keys: Vec<String> = unique(keys);
        check_concurrency(options.max_concurrency)?;
        keys.into_iter()
            .map(|key| {
                let url: String = self.presigned_get_url(
                    &key,
                    PresignedGetOptions {
                        bucket: options.bucket.clone(),
                        expires: options.expires,
                        ..PresignedGetOptions::default()
                    },
                )?;
                Ok((key, url))
            })
            .collect()
    }

    /// Upload many objects concurrently, fail-fast. The result maps each
    /// key to its `ETag`; a repeated key keeps the last item's.
    ///
    /// # Errors
    ///
    /// [`StorageError::Invalid`] when `max_concurrency` is zero, and the
    /// first error of [`put_object`](Self::put_object).
    pub async fn put_objects(
        &self,
        items: Vec<PutObjectItem>,
        options: BatchOptions,
    ) -> Result<IndexMap<String, String>, StorageError> {
        check_concurrency(options.max_concurrency)?;
        let keys: Vec<String> = items.iter().map(|item| item.key.clone()).collect();
        let operations: Vec<_> = items
            .into_iter()
            .map(|item| {
                let client: Self = self.clone();
                let bucket: Option<String> = options.bucket.clone();
                async move {
                    client
                        .put_object(
                            &item.key,
                            item.data,
                            PutObjectOptions {
                                bucket,
                                content_type: item.content_type,
                                metadata: item.metadata,
                                part_size: item.part_size,
                            },
                        )
                        .await
                }
            })
            .collect();
        let etags: Vec<String> = gather_bounded(operations, options.max_concurrency).await?;
        Ok(keys.into_iter().zip(etags).collect())
    }

    /// Download many objects concurrently (duplicates collapse), fail-fast,
    /// in key order.
    ///
    /// # Errors
    ///
    /// [`StorageError::Invalid`] when `max_concurrency` is zero, and the
    /// first error of [`get_object_bytes`](Self::get_object_bytes).
    pub async fn get_objects_bytes<I, K>(
        &self,
        keys: I,
        options: BatchOptions,
    ) -> Result<IndexMap<String, Vec<u8>>, StorageError>
    where
        I: IntoIterator<Item = K>,
        K: Into<String>,
    {
        let keys: Vec<String> = unique(keys);
        check_concurrency(options.max_concurrency)?;
        let operations: Vec<_> = keys
            .iter()
            .map(|key| {
                let (client, key, bucket): (Self, String, Option<String>) =
                    (self.clone(), key.clone(), options.bucket.clone());
                async move { client.get_object_bytes(&key, bucket.as_deref()).await }
            })
            .collect();
        let blobs: Vec<Vec<u8>> = gather_bounded(operations, options.max_concurrency).await?;
        Ok(keys.into_iter().zip(blobs).collect())
    }
}
