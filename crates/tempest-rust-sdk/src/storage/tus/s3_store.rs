//! Keep tus uploads in an S3-compatible bucket (MinIO, AWS S3, R2):
//! Python's `storage/tus/s3_store.py`.
//!
//! S3 has no append, and a multipart part must be at least 5 MiB except the
//! last, while a tus client chooses its own chunk size. So each accepted
//! `PATCH` becomes one small object keyed by the offset it starts at, and
//! the finished file is assembled once, when the last byte arrives:
//!
//! ```text
//! <prefix><id>/info.json                 the record
//! <prefix><id>/chunks/<offset, 20 digits> one object per PATCH
//! <prefix><id>/data                      the finished file
//! <prefix>_idempotency/<digest>          the upload id a creation key produced
//! ```
//!
//! Everything lives in the bucket, so a restart or another replica sees the
//! same uploads. The cost: every byte is written twice (chunk, then file)
//! and read back once, and the request that sends the last chunk waits for
//! the assembly, spooled through a temporary file past
//! [`TUS_ASSEMBLY_SPOOL_BYTES`].

use std::collections::BTreeMap;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};

use axum::body::Bytes;
use http_body::Frame;
use tokio::io::{AsyncRead, ReadBuf};

use super::locks::TusUploadLocks;
use super::models::{TusUpload, valid_upload_id};
use super::spool::{Spool, SpoolReader};
use super::store::{TusStore, invalid_digest, invalid_id, valid_digest};
use crate::core::BoxFuture;
use crate::storage::download::StreamOptions;
use crate::storage::error::StorageError;
use crate::storage::local::{LocalObjectStorageClient, WriteStreamOptions};
use crate::storage::stream::ObjectStream;

/// Bytes [`S3TusStore`]'s assembly keeps in memory before spooling to disk
/// (8 MiB).
pub const TUS_ASSEMBLY_SPOOL_BYTES: usize = 8 * 1024 * 1024;

/// Default smallest non-final chunk [`S3TusStore`] accepts: 64 KiB.
///
/// `tempest-react-sdk` sends 5 MiB by default and 256 KiB in its field-app
/// recipe, both above it; a 1 GiB upload is then at most 16 384 chunk
/// objects.
pub const DEFAULT_S3_TUS_MIN_CHUNK_SIZE: u64 = 64 * 1024;

/// Zero-padded width of a chunk key, so lexical order is offset order.
const OFFSET_DIGITS: usize = 20;

/// S3 error codes that mean the object is absent.
const MISSING_CODES: [&str; 2] = ["NoSuchKey", "NoSuchObject"];

const READ_BLOCK: usize = 64 * 1024;

/// The object-storage calls [`S3TusStore`] makes: Python's
/// `TusObjectClient` protocol.
///
/// [`AsyncMinioClient`](crate::storage::AsyncMinioClient) (feature `minio`)
/// and [`LocalObjectStorageClient`] implement it. A missing object must
/// fail with [`StorageError::NotFound`] or an [`StorageError::S3`] whose
/// code is `NoSuchKey`.
pub trait TusObjectClient: Send + Sync {
    /// Store `length` bytes of `data` as one object.
    fn put_object<'a>(
        &'a self,
        key: &'a str,
        data: &'a mut (dyn AsyncRead + Unpin + Send),
        length: u64,
        bucket: Option<&'a str>,
        content_type: &'a str,
    ) -> BoxFuture<'a, Result<(), StorageError>>;

    /// Read one object in `chunk_size` chunks.
    fn stream_object<'a>(
        &'a self,
        key: &'a str,
        bucket: Option<&'a str>,
        chunk_size: usize,
    ) -> BoxFuture<'a, Result<ObjectStream, StorageError>>;

    /// Every key under `prefix`, recursively.
    fn list_objects<'a>(
        &'a self,
        prefix: &'a str,
        bucket: Option<&'a str>,
    ) -> BoxFuture<'a, Result<Vec<String>, StorageError>>;

    /// Delete one object; absent is not an error.
    fn remove_object<'a>(
        &'a self,
        key: &'a str,
        bucket: Option<&'a str>,
    ) -> BoxFuture<'a, Result<(), StorageError>>;
}

/// An [`AsyncRead`] of known length as a request body, for the local
/// store's `write_stream`.
struct ReaderBody<'a> {
    reader: &'a mut (dyn AsyncRead + Unpin + Send),
    remaining: u64,
}

impl http_body::Body for ReaderBody<'_> {
    type Data = Bytes;
    type Error = std::io::Error;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Self::Data>, Self::Error>>> {
        if self.remaining == 0 {
            return Poll::Ready(None);
        }
        let wanted: usize =
            usize::try_from(self.remaining).map_or(READ_BLOCK, |left| left.min(READ_BLOCK));
        let mut block: Vec<u8> = vec![0; wanted];
        let mut buffer: ReadBuf<'_> = ReadBuf::new(&mut block);
        match Pin::new(&mut *self.reader).poll_read(context, &mut buffer) {
            Poll::Pending => Poll::Pending,
            Poll::Ready(Err(error)) => Poll::Ready(Some(Err(error))),
            Poll::Ready(Ok(())) => {
                let read: usize = buffer.filled().len();
                if read == 0 {
                    return Poll::Ready(Some(Err(std::io::ErrorKind::UnexpectedEof.into())));
                }
                self.remaining -= read as u64;
                block.truncate(read);
                Poll::Ready(Some(Ok(Frame::data(Bytes::from(block)))))
            }
        }
    }
}

impl TusObjectClient for LocalObjectStorageClient {
    fn put_object<'a>(
        &'a self,
        key: &'a str,
        data: &'a mut (dyn AsyncRead + Unpin + Send),
        length: u64,
        bucket: Option<&'a str>,
        content_type: &'a str,
    ) -> BoxFuture<'a, Result<(), StorageError>> {
        Box::pin(async move {
            self.write_stream(
                key,
                ReaderBody {
                    reader: data,
                    remaining: length,
                },
                WriteStreamOptions {
                    bucket: bucket.map(ToOwned::to_owned),
                    content_type: content_type.to_owned(),
                    ..WriteStreamOptions::default()
                },
            )
            .await
            .map(|_| ())
        })
    }

    fn stream_object<'a>(
        &'a self,
        key: &'a str,
        bucket: Option<&'a str>,
        chunk_size: usize,
    ) -> BoxFuture<'a, Result<ObjectStream, StorageError>> {
        Box::pin(LocalObjectStorageClient::stream_object(
            self,
            key,
            StreamOptions {
                bucket: bucket.map(ToOwned::to_owned),
                chunk_size,
                ..StreamOptions::default()
            },
        ))
    }

    fn list_objects<'a>(
        &'a self,
        prefix: &'a str,
        bucket: Option<&'a str>,
    ) -> BoxFuture<'a, Result<Vec<String>, StorageError>> {
        Box::pin(LocalObjectStorageClient::list_objects(
            self, prefix, bucket, true,
        ))
    }

    fn remove_object<'a>(
        &'a self,
        key: &'a str,
        bucket: Option<&'a str>,
    ) -> BoxFuture<'a, Result<(), StorageError>> {
        Box::pin(LocalObjectStorageClient::remove_object(self, key, bucket))
    }
}

#[cfg(feature = "minio")]
impl TusObjectClient for crate::storage::AsyncMinioClient {
    fn put_object<'a>(
        &'a self,
        key: &'a str,
        mut data: &'a mut (dyn AsyncRead + Unpin + Send),
        length: u64,
        bucket: Option<&'a str>,
        content_type: &'a str,
    ) -> BoxFuture<'a, Result<(), StorageError>> {
        Box::pin(async move {
            self.put_object_stream(
                key,
                &mut data,
                Some(length),
                crate::storage::PutObjectOptions {
                    bucket: bucket.map(ToOwned::to_owned),
                    content_type: content_type.to_owned(),
                    ..crate::storage::PutObjectOptions::default()
                },
            )
            .await
            .map(|_| ())
        })
    }

    fn stream_object<'a>(
        &'a self,
        key: &'a str,
        bucket: Option<&'a str>,
        chunk_size: usize,
    ) -> BoxFuture<'a, Result<ObjectStream, StorageError>> {
        Box::pin(crate::storage::AsyncMinioClient::stream_object(
            self,
            key,
            StreamOptions {
                bucket: bucket.map(ToOwned::to_owned),
                chunk_size,
                ..StreamOptions::default()
            },
        ))
    }

    fn list_objects<'a>(
        &'a self,
        prefix: &'a str,
        bucket: Option<&'a str>,
    ) -> BoxFuture<'a, Result<Vec<String>, StorageError>> {
        Box::pin(crate::storage::AsyncMinioClient::list_objects(
            self, prefix, bucket, true,
        ))
    }

    fn remove_object<'a>(
        &'a self,
        key: &'a str,
        bucket: Option<&'a str>,
    ) -> BoxFuture<'a, Result<(), StorageError>> {
        Box::pin(crate::storage::AsyncMinioClient::remove_object(
            self, key, bucket,
        ))
    }
}

/// Whether an object-storage error means "no such object".
fn is_missing(error: &StorageError) -> bool {
    match error {
        StorageError::NotFound(_) => true,
        StorageError::S3(error) => error
            .code
            .as_deref()
            .is_some_and(|code| MISSING_CODES.contains(&code)),
        _ => false,
    }
}

/// The optional arguments of [`S3TusStore::new`]: Python's keyword
/// arguments with their defaults.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct S3TusStoreOptions {
    /// Bucket override; `None` uses the client's default bucket.
    pub bucket: Option<String>,
    /// Key prefix every object of the store lives under. Default `"tus/"`;
    /// a trailing `/` is added when missing.
    pub prefix: String,
    /// Smallest `PATCH` body accepted, except the one that ends the upload:
    /// every chunk is an object, and this bounds how many one upload
    /// creates (`length / min_chunk_size`). `0` accepts any size. Default
    /// [`DEFAULT_S3_TUS_MIN_CHUNK_SIZE`].
    pub min_chunk_size: u64,
}

impl Default for S3TusStoreOptions {
    fn default() -> Self {
        Self {
            bucket: None,
            prefix: "tus/".to_owned(),
            min_chunk_size: DEFAULT_S3_TUS_MIN_CHUNK_SIZE,
        }
    }
}

/// Keep tus uploads in an S3-compatible bucket: Python's `S3TusStore`.
/// See the module documentation for the layout and why chunks are separate
/// objects.
pub struct S3TusStore {
    client: Arc<dyn TusObjectClient>,
    bucket: Option<String>,
    prefix: String,
    min_chunk_size: u64,
    locks: TusUploadLocks,
}

impl std::fmt::Debug for S3TusStore {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("S3TusStore")
            .field("bucket", &self.bucket)
            .field("prefix", &self.prefix)
            .field("min_chunk_size", &self.min_chunk_size)
            .finish_non_exhaustive()
    }
}

impl S3TusStore {
    /// A store over `client`.
    #[must_use]
    pub fn new(client: Arc<dyn TusObjectClient>, options: S3TusStoreOptions) -> Self {
        let prefix: String = if options.prefix.is_empty() || options.prefix.ends_with('/') {
            options.prefix
        } else {
            format!("{}/", options.prefix)
        };
        Self {
            client,
            bucket: options.bucket,
            prefix,
            min_chunk_size: options.min_chunk_size,
            locks: TusUploadLocks::default(),
        }
    }

    /// The key prefix, with its trailing `/`.
    #[must_use]
    pub fn prefix(&self) -> &str {
        &self.prefix
    }

    /// The bucket override.
    #[must_use]
    pub fn bucket(&self) -> Option<&str> {
        self.bucket.as_deref()
    }

    fn info_key(&self, upload_id: &str) -> String {
        format!("{}{upload_id}/info.json", self.prefix)
    }

    fn chunk_prefix(&self, upload_id: &str) -> String {
        format!("{}{upload_id}/chunks/", self.prefix)
    }

    fn idempotency_key(&self, digest: &str) -> String {
        format!("{}_idempotency/{digest}", self.prefix)
    }

    /// Key of a finished upload's file, `<prefix><id>/data`, for the
    /// service to copy or serve.
    ///
    /// # Errors
    ///
    /// [`StorageError::Invalid`] when `upload_id` is not a valid id.
    pub fn object_key(&self, upload_id: &str) -> Result<String, StorageError> {
        if !valid_upload_id(upload_id) {
            return Err(invalid_id());
        }
        Ok(format!("{}{upload_id}/data", self.prefix))
    }

    async fn read(&self, key: &str) -> Result<Option<Vec<u8>>, StorageError> {
        let stream: ObjectStream = match self
            .client
            .stream_object(key, self.bucket.as_deref(), READ_BLOCK)
            .await
        {
            Ok(stream) => stream,
            Err(error) if is_missing(&error) => return Ok(None),
            Err(error) => return Err(error),
        };
        stream.read_all().await.map(Some)
    }

    async fn put_small(
        &self,
        key: &str,
        data: &[u8],
        content_type: &str,
    ) -> Result<(), StorageError> {
        let mut reader: &[u8] = data;
        self.client
            .put_object(
                key,
                &mut reader,
                data.len() as u64,
                self.bucket.as_deref(),
                content_type,
            )
            .await
    }

    async fn remove_all(&self, prefix: &str) -> Result<(), StorageError> {
        for key in self
            .client
            .list_objects(prefix, self.bucket.as_deref())
            .await?
        {
            self.client
                .remove_object(&key, self.bucket.as_deref())
                .await?;
        }
        Ok(())
    }

    async fn assemble(&self, upload: &TusUpload) -> Result<SpoolReader, StorageError> {
        let chunk_prefix: String = self.chunk_prefix(&upload.id);
        let by_offset: BTreeMap<u64, String> = self
            .client
            .list_objects(&chunk_prefix, self.bucket.as_deref())
            .await?
            .into_iter()
            .filter_map(|key| {
                let suffix: &str = key.strip_prefix(&chunk_prefix)?;
                let offset: u64 = suffix
                    .bytes()
                    .all(|byte| byte.is_ascii_digit())
                    .then(|| suffix.parse().ok())??;
                Some((offset, key))
            })
            .collect();
        let mut spool: Spool = Spool::new(TUS_ASSEMBLY_SPOOL_BYTES);
        while spool.size() < upload.length {
            let position: u64 = spool.size();
            let key: &String = by_offset.get(&position).ok_or_else(|| {
                StorageError::Io(std::io::Error::other(format!(
                    "tus upload {} is missing bytes at {position}",
                    upload.id
                )))
            })?;
            let mut stream: ObjectStream = self
                .client
                .stream_object(key, self.bucket.as_deref(), READ_BLOCK)
                .await?;
            while let Some(block) = stream.next_chunk().await {
                spool.write(&block?).await?;
            }
            if spool.size() == position {
                return Err(StorageError::Io(std::io::Error::other(format!(
                    "tus upload {} is missing bytes at {position}",
                    upload.id
                ))));
            }
        }
        if spool.size() != upload.length {
            return Err(StorageError::Io(std::io::Error::other(format!(
                "tus upload {} chunks overrun its length",
                upload.id
            ))));
        }
        Ok(spool.into_reader().await?)
    }
}

impl TusStore for S3TusStore {
    fn locks(&self) -> &TusUploadLocks {
        &self.locks
    }

    fn min_chunk_size(&self) -> u64 {
        self.min_chunk_size
    }

    fn create<'a>(&'a self, upload: &'a TusUpload) -> BoxFuture<'a, Result<(), StorageError>> {
        self.save(upload)
    }

    fn load<'a>(
        &'a self,
        upload_id: &'a str,
    ) -> BoxFuture<'a, Result<Option<TusUpload>, StorageError>> {
        Box::pin(async move {
            if !valid_upload_id(upload_id) {
                return Ok(None);
            }
            self.read(&self.info_key(upload_id))
                .await?
                .map(|raw| {
                    String::from_utf8(raw)
                        .map_err(|_| {
                            StorageError::Invalid("malformed tus upload record".to_owned())
                        })
                        .and_then(|text| TusUpload::from_json(&text))
                })
                .transpose()
        })
    }

    fn save<'a>(&'a self, upload: &'a TusUpload) -> BoxFuture<'a, Result<(), StorageError>> {
        Box::pin(async move {
            if !valid_upload_id(&upload.id) {
                return Err(invalid_id());
            }
            self.put_small(
                &self.info_key(&upload.id),
                upload.to_json().as_bytes(),
                "application/json",
            )
            .await
        })
    }

    fn write<'a>(
        &'a self,
        upload: &'a TusUpload,
        data: &'a mut (dyn AsyncRead + Unpin + Send),
        size: u64,
    ) -> BoxFuture<'a, Result<(), StorageError>> {
        Box::pin(async move {
            if size == 0 {
                return Ok(());
            }
            let key: String = format!(
                "{}{:0width$}",
                self.chunk_prefix(&upload.id),
                upload.offset,
                width = OFFSET_DIGITS
            );
            self.client
                .put_object(
                    &key,
                    data,
                    size,
                    self.bucket.as_deref(),
                    "application/octet-stream",
                )
                .await
        })
    }

    fn finalize<'a>(&'a self, upload: &'a TusUpload) -> BoxFuture<'a, Result<(), StorageError>> {
        Box::pin(async move {
            let mut reader: SpoolReader = self.assemble(upload).await?;
            self.client
                .put_object(
                    &self.object_key(&upload.id)?,
                    &mut reader,
                    upload.length,
                    self.bucket.as_deref(),
                    "application/octet-stream",
                )
                .await
        })
    }

    fn discard_parts<'a>(
        &'a self,
        upload: &'a TusUpload,
    ) -> BoxFuture<'a, Result<(), StorageError>> {
        Box::pin(async move { self.remove_all(&self.chunk_prefix(&upload.id)).await })
    }

    fn stream<'a>(
        &'a self,
        upload_id: &'a str,
        chunk_size: usize,
    ) -> BoxFuture<'a, Result<ObjectStream, StorageError>> {
        Box::pin(async move {
            let key: String = self.object_key(upload_id)?;
            self.client
                .stream_object(&key, self.bucket.as_deref(), chunk_size)
                .await
        })
    }

    fn delete<'a>(&'a self, upload_id: &'a str) -> BoxFuture<'a, Result<(), StorageError>> {
        Box::pin(async move {
            if !valid_upload_id(upload_id) {
                return Ok(());
            }
            if let Some(digest) = self
                .load(upload_id)
                .await?
                .and_then(|upload| upload.idempotency_digest)
            {
                let key: String = self.idempotency_key(&digest);
                if self.read(&key).await?.as_deref() == Some(upload_id.as_bytes()) {
                    self.client
                        .remove_object(&key, self.bucket.as_deref())
                        .await?;
                }
            }
            self.remove_all(&format!("{}{upload_id}/", self.prefix))
                .await
        })
    }

    fn list_ids(&self) -> BoxFuture<'_, Result<Vec<String>, StorageError>> {
        Box::pin(async move {
            let mut ids: Vec<String> = self
                .client
                .list_objects(&self.prefix, self.bucket.as_deref())
                .await?
                .into_iter()
                .filter_map(|key| {
                    let relative: &str = key.get(self.prefix.len()..)?;
                    let (upload_id, rest): (&str, &str) = relative.split_once('/')?;
                    (rest == "info.json" && valid_upload_id(upload_id))
                        .then(|| upload_id.to_owned())
                })
                .collect();
            ids.sort();
            ids.dedup();
            Ok(ids)
        })
    }

    fn find_idempotent<'a>(
        &'a self,
        digest: &'a str,
    ) -> BoxFuture<'a, Result<Option<String>, StorageError>> {
        Box::pin(async move {
            if !valid_digest(digest) {
                return Ok(None);
            }
            Ok(self
                .read(&self.idempotency_key(digest))
                .await?
                .map(|raw| crate::python::strip(&String::from_utf8_lossy(&raw)).to_owned())
                .filter(|text| !text.is_empty()))
        })
    }

    fn remember_idempotent<'a>(
        &'a self,
        digest: &'a str,
        upload_id: &'a str,
    ) -> BoxFuture<'a, Result<(), StorageError>> {
        Box::pin(async move {
            if !valid_digest(digest) || !valid_upload_id(upload_id) {
                return Err(invalid_digest());
            }
            self.put_small(
                &self.idempotency_key(digest),
                upload_id.as_bytes(),
                "text/plain",
            )
            .await
        })
    }
}
