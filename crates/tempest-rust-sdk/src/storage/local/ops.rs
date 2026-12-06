//! The reads and writes of the local store. Every blocking call runs in
//! `spawn_blocking`, as Python's `asyncio.to_thread`.

use std::fmt::Write as _;
use std::fs::File;
use std::io::{BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use axum::body::Bytes;
use chrono::{DateTime, Utc};
use indexmap::IndexMap;
use md5::{Digest, Md5};
use serde_json::{Map, Value};
use tokio::sync::mpsc;

use super::{Inner, LocalObjectStorageClient, META_DIR, OBJECTS_DIR, TMP_DIR, paths};
use crate::core::{BoxError, BoxFuture};
use crate::python::dumps_ascii;
use crate::storage::crypto::{BlockEncryptor, EncryptedHeader, block_layout};
use crate::storage::download::{
    DownloadOptions, DownloadableStore, ObjectStat, StreamOptions, object_download_response,
};
use crate::storage::error::{LocalObjectNotFoundError, StorageError};
use crate::storage::stream::{ObjectStream, rechunk};

/// One key that `remove_objects` could not delete: Python's
/// `ObjectDeleteError`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ObjectDeleteError {
    /// The key that stays.
    pub key: String,
    /// `AccessDenied` for a permission error, `InternalError` otherwise.
    pub code: String,
    /// What failed.
    pub message: String,
}

/// Options of [`LocalObjectStorageClient::put_object`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PutObjectOptions {
    /// Target bucket; `None` for the default.
    pub bucket: Option<String>,
    /// MIME type, reported back by `stat_object` and served by the
    /// download route. Default `application/octet-stream`.
    pub content_type: String,
    /// User metadata, reported back by `stat_object`.
    pub metadata: IndexMap<String, String>,
    /// Multipart chunk size of the S3 client, at least 5 MiB; a payload
    /// larger than it is uploaded in parts. The local store ignores it.
    /// Default 10 MiB.
    pub part_size: u64,
}

impl Default for PutObjectOptions {
    fn default() -> Self {
        Self {
            bucket: None,
            content_type: "application/octet-stream".to_owned(),
            metadata: IndexMap::new(),
            part_size: 10 * 1024 * 1024,
        }
    }
}

/// Options of [`LocalObjectStorageClient::write_stream`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WriteStreamOptions {
    /// Target bucket; `None` for the default.
    pub bucket: Option<String>,
    /// MIME type. Default `application/octet-stream`.
    pub content_type: String,
    /// User metadata.
    pub metadata: IndexMap<String, String>,
    /// Largest payload accepted, counting plaintext bytes; `None` for no
    /// cap.
    pub max_bytes: Option<u64>,
}

impl Default for WriteStreamOptions {
    fn default() -> Self {
        Self {
            bucket: None,
            content_type: "application/octet-stream".to_owned(),
            metadata: IndexMap::new(),
            max_bytes: None,
        }
    }
}

/// What is stored beside an object's bytes.
pub(super) struct ObjectMeta {
    pub(super) content_type: String,
    pub(super) metadata: IndexMap<String, String>,
    pub(super) etag: String,
}

/// Write a payload to its temporary file, sealing it when encrypted. The
/// `ETag` is the MD5 of what lands on disk.
pub(super) struct ObjectWriter {
    out: BufWriter<File>,
    encryptor: Option<BlockEncryptor>,
    digest: Md5,
}

impl ObjectWriter {
    pub(super) fn new(file: File, encryptor: Option<BlockEncryptor>) -> Result<Self, StorageError> {
        let mut writer: Self = Self {
            out: BufWriter::new(file),
            encryptor,
            digest: Md5::new(),
        };
        if let Some(header) = writer
            .encryptor
            .as_ref()
            .map(|encryptor| encryptor.header().raw.clone())
        {
            writer.emit(&header)?;
        }
        Ok(writer)
    }

    fn emit(&mut self, data: &[u8]) -> Result<(), StorageError> {
        if !data.is_empty() {
            self.digest.update(data);
            self.out.write_all(data)?;
        }
        Ok(())
    }

    pub(super) fn write(&mut self, chunk: &[u8]) -> Result<(), StorageError> {
        match self.encryptor.as_mut() {
            None => self.emit(chunk),
            Some(encryptor) => {
                let sealed: Vec<u8> = encryptor.update(chunk)?;
                self.emit(&sealed)
            }
        }
    }

    pub(super) fn finish(mut self) -> Result<String, StorageError> {
        if let Some(mut encryptor) = self.encryptor.take() {
            let sealed: Vec<u8> = encryptor.finalize()?;
            self.emit(&sealed)?;
        }
        self.out.flush()?;
        let digest = self.digest.finalize();
        Ok(hex(&digest))
    }
}

/// A fresh file in `tmp/`, removed on drop unless committed.
pub(super) struct TempFile {
    path: PathBuf,
}

impl TempFile {
    pub(super) fn create(base_dir: &Path) -> Result<(File, Self), StorageError> {
        loop {
            let mut suffix: [u8; 8] = [0; 8];
            getrandom::fill(&mut suffix).map_err(|error| StorageError::Io(error.into()))?;
            let name: String = hex(&suffix);
            let path: PathBuf = base_dir.join(TMP_DIR).join(format!("tmp{name}"));
            match File::options().write(true).create_new(true).open(&path) {
                Ok(file) => return Ok((file, Self { path })),
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(error) => return Err(error.into()),
            }
        }
    }
}

impl Drop for TempFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// Lowercase hex of `bytes`.
pub(crate) fn hex(bytes: &[u8]) -> String {
    bytes
        .iter()
        .fold(String::with_capacity(bytes.len() * 2), |mut text, byte| {
            let _ = write!(text, "{byte:02x}");
            text
        })
}

async fn blocking<T, F>(work: F) -> Result<T, StorageError>
where
    T: Send + 'static,
    F: FnOnce() -> Result<T, StorageError> + Send + 'static,
{
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|error| StorageError::Io(std::io::Error::other(error)))?
}

fn not_found(inner: &Inner, key: &str, bucket: Option<&str>) -> StorageError {
    StorageError::NotFound(LocalObjectNotFoundError {
        bucket: inner.bucket(bucket).unwrap_or_default().to_owned(),
        key: key.to_owned(),
    })
}

pub(super) fn open_object(
    inner: &Inner,
    key: &str,
    bucket: Option<&str>,
) -> Result<File, StorageError> {
    let path: PathBuf = inner.object_path(key, bucket)?;
    match File::open(&path) {
        Ok(file) if file.metadata()?.is_dir() => Err(not_found(inner, key, bucket)),
        Ok(file) => Ok(file),
        Err(error)
            if matches!(
                error.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
            ) =>
        {
            Err(not_found(inner, key, bucket))
        }
        Err(error) => Err(error.into()),
    }
}

impl Inner {
    pub(super) fn writer(
        &self,
        file: File,
        key: &str,
        bucket: Option<&str>,
    ) -> Result<ObjectWriter, StorageError> {
        let encryptor: Option<BlockEncryptor> = match &self.cipher {
            Some(cipher) => Some(cipher.encryptor(&self.object_name(key, bucket)?)?),
            None => None,
        };
        ObjectWriter::new(file, encryptor)
    }

    /// Move a finished temporary file into place and write its metadata,
    /// both atomically.
    pub(super) fn commit(
        &self,
        temp: &TempFile,
        key: &str,
        bucket: Option<&str>,
        meta: &ObjectMeta,
    ) -> Result<(), StorageError> {
        let target: PathBuf = self.object_path(key, bucket)?;
        let meta_target: PathBuf = self.meta_path(key, bucket)?;
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent)?;
        }
        if let Some(parent) = meta_target.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let (mut meta_file, meta_temp): (File, TempFile) = TempFile::create(&self.base_dir)?;
        let metadata: Map<String, Value> = meta
            .metadata
            .iter()
            .map(|(name, value)| (name.clone(), Value::from(value.as_str())))
            .collect();
        let document: Value = Value::Object(Map::from_iter([
            (
                "content_type".to_owned(),
                Value::from(meta.content_type.as_str()),
            ),
            ("metadata".to_owned(), Value::Object(metadata)),
            ("etag".to_owned(), Value::from(meta.etag.as_str())),
        ]));
        meta_file.write_all(dumps_ascii(&document, false).as_bytes())?;
        drop(meta_file);
        std::fs::rename(&temp.path, &target)?;
        std::fs::rename(&meta_temp.path, &meta_target)?;
        Ok(())
    }

    pub(super) fn read_meta(&self, key: &str, bucket: Option<&str>) -> Option<ObjectMeta> {
        let text: String = std::fs::read_to_string(self.meta_path(key, bucket).ok()?).ok()?;
        let Value::Object(raw) = serde_json::from_str::<Value>(&text).ok()? else {
            return None;
        };
        let text_of = |value: Option<&Value>| -> Option<String> {
            match value? {
                Value::Null | Value::Bool(false) => None,
                Value::String(text) if text.is_empty() => None,
                Value::String(text) => Some(text.clone()),
                other => Some(crate::python::str_value(other)),
            }
        };
        let metadata: IndexMap<String, String> = match raw.get("metadata") {
            Some(Value::Object(entries)) => entries
                .iter()
                .map(|(name, value)| (name.clone(), crate::python::str_value(value)))
                .collect(),
            _ => IndexMap::new(),
        };
        Some(ObjectMeta {
            content_type: text_of(raw.get("content_type"))
                .unwrap_or_else(|| "application/octet-stream".to_owned()),
            metadata,
            etag: text_of(raw.get("etag")).unwrap_or_default(),
        })
    }

    fn put_sync(
        &self,
        key: &str,
        data: &[u8],
        bucket: Option<&str>,
        content_type: String,
        metadata: IndexMap<String, String>,
    ) -> Result<String, StorageError> {
        self.object_path(key, bucket)?;
        let (file, temp): (File, TempFile) = TempFile::create(&self.base_dir)?;
        let mut writer: ObjectWriter = self.writer(file, key, bucket)?;
        writer.write(data)?;
        let etag: String = writer.finish()?;
        self.commit(
            &temp,
            key,
            bucket,
            &ObjectMeta {
                content_type,
                metadata,
                etag: etag.clone(),
            },
        )?;
        Ok(etag)
    }

    fn stat_sync(&self, key: &str, bucket: Option<&str>) -> Result<ObjectStat, StorageError> {
        let target: String = self.bucket(bucket)?.to_owned();
        let path: PathBuf = self.object_path(key, bucket)?;
        if !path.is_file() {
            return Err(not_found(self, key, bucket));
        }
        let info: std::fs::Metadata = std::fs::metadata(&path)?;
        let mut size: u64 = info.len();
        if self.cipher.is_some() {
            let mut handle: File = File::open(&path)?;
            if let Some(header) = EncryptedHeader::read(&mut handle)? {
                size = block_layout(info.len() - header.raw.len() as u64)?.1;
            }
        }
        let meta: Option<ObjectMeta> = self.read_meta(key, bucket);
        let last_modified: Option<DateTime<Utc>> = info.modified().ok().map(|modified| {
            let instant: DateTime<Utc> = modified.into();
            DateTime::from_timestamp_micros(instant.timestamp_micros()).unwrap_or(instant)
        });
        Ok(ObjectStat {
            bucket: target,
            key: key.to_owned(),
            size,
            etag: meta
                .as_ref()
                .map(|meta| meta.etag.clone())
                .filter(|etag| !etag.is_empty()),
            content_type: meta.as_ref().map(|meta| meta.content_type.clone()),
            last_modified,
            metadata: meta.map(|meta| meta.metadata).unwrap_or_default(),
        })
    }

    pub(super) fn list_sync(
        &self,
        prefix: &str,
        bucket: Option<&str>,
        recursive: bool,
    ) -> Result<Vec<String>, StorageError> {
        let root: PathBuf = self.base_dir.join(OBJECTS_DIR).join(self.bucket(bucket)?);
        if !root.is_dir() {
            return Ok(Vec::new());
        }
        let mut found: Vec<String> = Vec::new();
        if recursive {
            let mut pending: Vec<PathBuf> = vec![root.clone()];
            while let Some(directory) = pending.pop() {
                for entry in std::fs::read_dir(&directory)? {
                    let path: PathBuf = entry?.path();
                    if std::fs::symlink_metadata(&path).is_ok_and(|info| info.is_dir()) {
                        pending.push(path.clone());
                    }
                    if path.is_file()
                        && let Some(key) = relative_key(&root, &path)
                        && key.starts_with(prefix)
                    {
                        found.push(key);
                    }
                }
            }
            found.sort();
            return Ok(found);
        }
        let directory: &str = prefix
            .rsplit_once('/')
            .map_or("", |(directory, _)| directory);
        if !directory.is_empty()
            && (directory.starts_with('/') || !directory.split('/').all(paths::segment_ok))
        {
            return Ok(Vec::new());
        }
        let resolved_root: PathBuf = paths::resolve(&root);
        let level: PathBuf = if directory.is_empty() {
            resolved_root.clone()
        } else {
            paths::resolve(&resolved_root.join(directory))
        };
        if level != resolved_root && !level.starts_with(&resolved_root) {
            return Ok(Vec::new());
        }
        if !level.is_dir() {
            return Ok(Vec::new());
        }
        for entry in std::fs::read_dir(&level)? {
            let path: PathBuf = entry?.path();
            let Some(mut key) = relative_key(&resolved_root, &path) else {
                continue;
            };
            if path.is_dir() {
                key.push('/');
            }
            if key.starts_with(prefix) {
                found.push(key);
            }
        }
        found.sort();
        Ok(found)
    }

    fn remove_sync(&self, key: &str, bucket: Option<&str>) -> Result<(), StorageError> {
        let target: String = self.bucket(bucket)?.to_owned();
        let path: PathBuf = self.object_path(key, bucket)?;
        let meta: PathBuf = self.meta_path(key, bucket)?;
        remove_missing_ok(&path)?;
        remove_missing_ok(&meta)?;
        prune(
            &path,
            &paths::resolve(&self.base_dir.join(OBJECTS_DIR).join(&target)),
        );
        prune(
            &meta,
            &paths::resolve(&self.base_dir.join(META_DIR).join(&target)),
        );
        Ok(())
    }
}

fn relative_key(root: &Path, path: &Path) -> Option<String> {
    let relative: &Path = path.strip_prefix(root).ok()?;
    let parts: Vec<&str> = relative
        .components()
        .map(|part| part.as_os_str().to_str())
        .collect::<Option<Vec<&str>>>()?;
    Some(parts.join("/"))
}

fn remove_missing_ok(path: &Path) -> Result<(), StorageError> {
    match std::fs::remove_file(path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        other => Ok(other?),
    }
}

/// Remove the empty parent directories of `path` up to `stop`.
fn prune(path: &Path, stop: &Path) {
    let mut parent: Option<&Path> = path.parent();
    while let Some(directory) = parent {
        if directory == stop || !directory.starts_with(stop) {
            return;
        }
        if std::fs::remove_dir(directory).is_err() {
            return;
        }
        parent = directory.parent();
    }
}

/// The plaintext chunks of `[offset, offset + length)` of an open file.
pub(super) fn plain_chunks(
    mut handle: File,
    length: Option<u64>,
    chunk_size: usize,
) -> impl Iterator<Item = Result<Vec<u8>, StorageError>> + Send {
    let mut remaining: Option<u64> = length;
    let mut done: bool = false;
    std::iter::from_fn(move || {
        if done || remaining == Some(0) {
            return None;
        }
        let size: usize = remaining.map_or(chunk_size, |left| {
            usize::try_from(left).unwrap_or(usize::MAX).min(chunk_size)
        });
        let mut chunk: Vec<u8> = Vec::with_capacity(size);
        match (&mut handle).take(size as u64).read_to_end(&mut chunk) {
            Ok(0) => None,
            Ok(read) => {
                remaining = remaining.map(|left| left - read as u64);
                Some(Ok(chunk))
            }
            Err(error) => {
                done = true;
                Some(Err(error.into()))
            }
        }
    })
}

/// Open `key` at `offset`, authenticating the first block of an encrypted
/// object before anything is served.
fn open_stream(
    inner: &Inner,
    key: &str,
    options: &StreamOptions,
) -> Result<ObjectStream, StorageError> {
    let bucket: Option<&str> = options.bucket.as_deref();
    let mut handle: File = open_object(inner, key, bucket)?;
    let Some(cipher) = &inner.cipher else {
        handle.seek(SeekFrom::Start(options.offset))?;
        return Ok(ObjectStream::spawn(plain_chunks(
            handle,
            options.length,
            options.chunk_size,
        )));
    };
    let Some(header) = EncryptedHeader::read(&mut handle)? else {
        if !inner.allow_plaintext_read {
            return Err(StorageError::integrity("plaintext"));
        }
        handle.seek(SeekFrom::Start(options.offset))?;
        return Ok(ObjectStream::spawn(plain_chunks(
            handle,
            options.length,
            options.chunk_size,
        )));
    };
    let file_size: u64 = handle.metadata()?.len();
    let mut blocks = cipher
        .reader(handle, header, file_size, &inner.object_name(key, bucket)?)?
        .iter_range(options.offset, options.length);
    let first: Option<Vec<u8>> = blocks.next().transpose()?;
    Ok(ObjectStream::spawn(rechunk(
        first.map(Ok).into_iter().chain(blocks),
        options.chunk_size,
    )))
}

impl LocalObjectStorageClient {
    /// Store one object, replacing any previous one atomically, and return
    /// its `ETag`: the MD5 of the payload (of the encrypted file, with keys).
    ///
    /// # Errors
    ///
    /// [`StorageError::Invalid`] for an invalid bucket or key,
    /// [`StorageError::Io`] when the write fails,
    /// [`StorageError::Disabled`].
    pub async fn put_object(
        &self,
        key: &str,
        data: impl Into<Bytes>,
        options: PutObjectOptions,
    ) -> Result<String, StorageError> {
        self.check_enabled()?;
        let (inner, key, data): (Arc<Inner>, String, Bytes) =
            (Arc::clone(&self.inner), key.to_owned(), data.into());
        blocking(move || {
            inner.put_sync(
                &key,
                &data,
                options.bucket.as_deref(),
                options.content_type,
                options.metadata,
            )
        })
        .await
    }

    /// Store an object from a streamed body, capped at `max_bytes`. The
    /// body lands in a temporary file and moves into place only when it
    /// ended within the cap; past the cap nothing is left behind.
    ///
    /// # Errors
    ///
    /// [`StorageError::TooLarge`] past `max_bytes` (`413`), the errors of
    /// [`put_object`](Self::put_object), and [`StorageError::Io`] when the
    /// body fails.
    pub async fn write_stream<B>(
        &self,
        key: &str,
        body: B,
        options: WriteStreamOptions,
    ) -> Result<String, StorageError>
    where
        B: http_body::Body<Data = Bytes> + Send,
        B::Error: Into<BoxError>,
    {
        self.check_enabled()?;
        self.inner.object_path(key, options.bucket.as_deref())?;
        let (sender, mut receiver) = mpsc::channel::<Option<Bytes>>(2);
        let (inner, owned_key, bucket, content_type, metadata) = (
            Arc::clone(&self.inner),
            key.to_owned(),
            options.bucket.clone(),
            options.content_type,
            options.metadata,
        );
        let writer =
            tokio::task::spawn_blocking(move || -> Result<Option<String>, StorageError> {
                let (file, temp): (File, TempFile) = TempFile::create(&inner.base_dir)?;
                let mut writer: ObjectWriter = inner.writer(file, &owned_key, bucket.as_deref())?;
                while let Some(message) = receiver.blocking_recv() {
                    let Some(chunk) = message else {
                        let etag: String = writer.finish()?;
                        inner.commit(
                            &temp,
                            &owned_key,
                            bucket.as_deref(),
                            &ObjectMeta {
                                content_type,
                                metadata,
                                etag: etag.clone(),
                            },
                        )?;
                        return Ok(Some(etag));
                    };
                    writer.write(&chunk)?;
                }
                Ok(None)
            });
        let mut body = std::pin::pin!(body);
        let mut total: u64 = 0;
        let outcome: Result<(), StorageError> = loop {
            match std::future::poll_fn(|context| body.as_mut().poll_frame(context)).await {
                None => break Ok(()),
                Some(Err(error)) => {
                    break Err(StorageError::Io(std::io::Error::other(error.into())));
                }
                Some(Ok(frame)) => {
                    let Ok(chunk) = frame.into_data() else {
                        continue;
                    };
                    total += chunk.len() as u64;
                    if options.max_bytes.is_some_and(|max_bytes| total > max_bytes) {
                        break Err(StorageError::too_large(
                            options.max_bytes.unwrap_or_default(),
                        ));
                    }
                    if sender.send(Some(chunk)).await.is_err() {
                        break Ok(());
                    }
                }
            }
        };
        if outcome.is_ok() {
            let _ = sender.send(None).await;
        }
        drop(sender);
        let written: Option<String> = writer
            .await
            .map_err(|error| StorageError::Io(std::io::Error::other(error)))??;
        outcome?;
        written.ok_or_else(|| StorageError::Io(std::io::Error::other("the write stopped early")))
    }

    /// Describe a stored object without reading it. With keys, `size` is
    /// the plaintext size, computed from the header and the file length.
    ///
    /// # Errors
    ///
    /// [`StorageError::NotFound`], [`StorageError::Integrity`] `"format"`
    /// for a malformed encrypted file, [`StorageError::Invalid`],
    /// [`StorageError::Disabled`].
    pub async fn stat_object(
        &self,
        key: &str,
        bucket: Option<&str>,
    ) -> Result<ObjectStat, StorageError> {
        self.check_enabled()?;
        let (inner, key, bucket): (Arc<Inner>, String, Option<String>) = (
            Arc::clone(&self.inner),
            key.to_owned(),
            bucket.map(ToOwned::to_owned),
        );
        blocking(move || inner.stat_sync(&key, bucket.as_deref())).await
    }

    /// Open a stored object, or one byte range of it, as a chunk stream.
    ///
    /// The file is opened (and, with keys, the first block of the range
    /// authenticated) before this returns, so a missing or damaged object
    /// fails here. A `length` past the end yields what exists.
    ///
    /// # Errors
    ///
    /// [`StorageError::Invalid`] when `length` or `chunk_size` is zero or the
    /// key is invalid, [`StorageError::NotFound`],
    /// [`StorageError::Integrity`], [`StorageError::Disabled`].
    pub async fn stream_object(
        &self,
        key: &str,
        options: StreamOptions,
    ) -> Result<ObjectStream, StorageError> {
        self.check_enabled()?;
        if options.length == Some(0) {
            return Err(StorageError::Invalid(
                "length must be at least 1; pass None to read to the end".to_owned(),
            ));
        }
        if options.chunk_size < 1 {
            return Err(StorageError::Invalid(
                "chunk_size must be at least 1".to_owned(),
            ));
        }
        let (inner, key): (Arc<Inner>, String) = (Arc::clone(&self.inner), key.to_owned());
        blocking(move || open_stream(&inner, &key, &options)).await
    }

    /// List object keys under `prefix`, sorted. `recursive: false` lists one
    /// level, each "subdirectory" as a key ending in `/`, as S3 answers. An
    /// unknown bucket is `[]`.
    ///
    /// # Errors
    ///
    /// [`StorageError::Invalid`] for an invalid bucket,
    /// [`StorageError::Disabled`].
    pub async fn list_objects(
        &self,
        prefix: &str,
        bucket: Option<&str>,
        recursive: bool,
    ) -> Result<Vec<String>, StorageError> {
        self.check_enabled()?;
        let (inner, prefix, bucket): (Arc<Inner>, String, Option<String>) = (
            Arc::clone(&self.inner),
            prefix.to_owned(),
            bucket.map(ToOwned::to_owned),
        );
        blocking(move || inner.list_sync(&prefix, bucket.as_deref(), recursive)).await
    }

    /// Delete one object; a missing key is not an error, as on S3.
    ///
    /// # Errors
    ///
    /// [`StorageError::Invalid`], [`StorageError::Io`],
    /// [`StorageError::Disabled`].
    pub async fn remove_object(&self, key: &str, bucket: Option<&str>) -> Result<(), StorageError> {
        self.check_enabled()?;
        let (inner, key, bucket): (Arc<Inner>, String, Option<String>) = (
            Arc::clone(&self.inner),
            key.to_owned(),
            bucket.map(ToOwned::to_owned),
        );
        blocking(move || inner.remove_sync(&key, bucket.as_deref())).await
    }

    /// Delete many objects (duplicates collapse) and report the ones that
    /// stay: `AccessDenied` for a permission error, `InternalError` for any
    /// other failure, an invalid key included.
    ///
    /// # Errors
    ///
    /// [`StorageError::Disabled`].
    pub async fn remove_objects<I, K>(
        &self,
        keys: I,
        bucket: Option<&str>,
    ) -> Result<Vec<ObjectDeleteError>, StorageError>
    where
        I: IntoIterator<Item = K>,
        K: Into<String>,
    {
        self.check_enabled()?;
        let mut unique: Vec<String> = Vec::new();
        for key in keys {
            let key: String = key.into();
            if !unique.contains(&key) {
                unique.push(key);
            }
        }
        let (inner, bucket): (Arc<Inner>, Option<String>) =
            (Arc::clone(&self.inner), bucket.map(ToOwned::to_owned));
        blocking(move || {
            Ok(unique
                .into_iter()
                .filter_map(|key| {
                    let error: StorageError = inner.remove_sync(&key, bucket.as_deref()).err()?;
                    let code: &str = match &error {
                        StorageError::Io(io)
                            if io.kind() == std::io::ErrorKind::PermissionDenied =>
                        {
                            "AccessDenied"
                        }
                        _ => "InternalError",
                    };
                    Some(ObjectDeleteError {
                        key,
                        code: code.to_owned(),
                        message: error.to_string(),
                    })
                })
                .collect())
        })
        .await
    }

    /// List the buckets that hold a directory on disk, sorted.
    ///
    /// # Errors
    ///
    /// [`StorageError::Io`], [`StorageError::Disabled`].
    pub async fn list_buckets(&self) -> Result<Vec<String>, StorageError> {
        self.check_enabled()?;
        let inner: Arc<Inner> = Arc::clone(&self.inner);
        blocking(move || {
            let mut buckets: Vec<String> = Vec::new();
            for entry in std::fs::read_dir(inner.base_dir.join(OBJECTS_DIR))? {
                let path: PathBuf = entry?.path();
                if let Some(name) = path.file_name().and_then(|name| name.to_str())
                    && path.is_dir()
                    && !name.starts_with('.')
                {
                    buckets.push(name.to_owned());
                }
            }
            buckets.sort();
            Ok(buckets)
        })
        .await
    }

    /// Stream an object as a download response, `Range` and validators
    /// included: [`object_download_response`] on this store. With keys,
    /// lengths and ranges count plaintext bytes.
    ///
    /// # Errors
    ///
    /// As [`object_download_response`].
    pub async fn download_response(
        &self,
        key: &str,
        options: DownloadOptions,
    ) -> Result<axum::response::Response, StorageError> {
        object_download_response(self, key, options).await
    }

    pub(super) async fn rewrite_all(
        &self,
        prefix: &str,
        bucket: Option<&str>,
        rotate: bool,
    ) -> Result<u64, StorageError> {
        self.check_enabled()?;
        let (inner, prefix, bucket): (Arc<Inner>, String, Option<String>) = (
            Arc::clone(&self.inner),
            prefix.to_owned(),
            bucket.map(ToOwned::to_owned),
        );
        blocking(move || {
            if inner.cipher.is_none() {
                return Err(StorageError::Invalid(
                    "this store has no encryption_keys to encrypt with".to_owned(),
                ));
            }
            let mut rewritten: u64 = 0;
            for key in inner.list_sync(&prefix, bucket.as_deref(), true)? {
                if super::rewrite::rewrite_sync(&inner, &key, bucket.as_deref(), rotate)? {
                    rewritten += 1;
                }
            }
            Ok(rewritten)
        })
        .await
    }
}

impl DownloadableStore for LocalObjectStorageClient {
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
