//! Where a tus upload's bytes and record live between requests: Python's
//! `storage/tus/store.py`.
//!
//! [`TusStore`] is the contract the router writes through;
//! [`LocalTusStore`] keeps both on the server's disk. Every method reads and
//! writes the persisted state, never a copy in memory, so a store rebuilt
//! after a restart (or another process on the same directory) sees every
//! upload the previous one accepted.

use std::io::{Read, SeekFrom, Write};
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncSeekExt};

use super::locks::TusUploadLocks;
use super::models::{TusUpload, valid_upload_id};
use crate::core::BoxFuture;
use crate::storage::error::StorageError;
use crate::storage::local::hex;
use crate::storage::stream::ObjectStream;

/// Bytes per chunk [`TusStore::stream`] yields by default (64 KiB).
pub const TUS_STREAM_CHUNK_SIZE: usize = 64 * 1024;

/// Length of a SHA-256 hex digest, the only idempotency key a store
/// accepts.
const DIGEST_LENGTH: usize = 64;

const IDEMPOTENCY_DIR: &str = "_idempotency";

/// Whether `digest` is a lowercase SHA-256 hex digest.
pub(crate) fn valid_digest(digest: &str) -> bool {
    digest.len() == DIGEST_LENGTH
        && digest
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

pub(crate) fn invalid_id() -> StorageError {
    StorageError::Invalid("invalid tus upload id".to_owned())
}

pub(crate) fn invalid_digest() -> StorageError {
    StorageError::Invalid("invalid idempotency digest or upload id".to_owned())
}

/// Persistence of [`make_tus_router`](super::make_tus_router): Python's
/// `TusStore`.
///
/// Every method returns a boxed future so a store lives behind
/// `Arc<dyn TusStore>`. Writes to one upload are serialized by the
/// [`locks`](Self::locks) table, shared by every router built over the
/// store and by [`purge_expired`](Self::purge_expired). A method given an
/// id that fails [`valid_upload_id`] treats it as absent instead of
/// building a path or key from it.
///
/// Implement it to keep uploads elsewhere; [`list_uploads`](Self::list_uploads)
/// and [`purge_expired`](Self::purge_expired) come for free.
pub trait TusStore: Send + Sync {
    /// This store's lock table.
    fn locks(&self) -> &TusUploadLocks;

    /// Smallest chunk the router accepts, except the one that ends the
    /// upload. Default `0`.
    fn min_chunk_size(&self) -> u64 {
        0
    }

    /// Persist a new upload with no bytes.
    fn create<'a>(&'a self, upload: &'a TusUpload) -> BoxFuture<'a, Result<(), StorageError>>;

    /// An upload's record; `None` when absent or the id is malformed.
    fn load<'a>(
        &'a self,
        upload_id: &'a str,
    ) -> BoxFuture<'a, Result<Option<TusUpload>, StorageError>>;

    /// Overwrite an upload's record.
    fn save<'a>(&'a self, upload: &'a TusUpload) -> BoxFuture<'a, Result<(), StorageError>>;

    /// Store `size` bytes of `data` at `upload.offset`. The record is not
    /// changed: the router saves the new offset after this returns, so a
    /// failure leaves the upload where it was.
    fn write<'a>(
        &'a self,
        upload: &'a TusUpload,
        data: &'a mut (dyn AsyncRead + Unpin + Send),
        size: u64,
    ) -> BoxFuture<'a, Result<(), StorageError>>;

    /// Turn the stored chunks into the finished file. Called once
    /// `offset == length`, before `on_complete`.
    fn finalize<'a>(&'a self, upload: &'a TusUpload) -> BoxFuture<'a, Result<(), StorageError>>;

    /// Drop whatever [`finalize`](Self::finalize) assembled from, once the
    /// record says complete. A failure here never leaves an upload that
    /// cannot finish; the default does nothing.
    fn discard_parts<'a>(
        &'a self,
        upload: &'a TusUpload,
    ) -> BoxFuture<'a, Result<(), StorageError>> {
        let _ = upload;
        Box::pin(async { Ok(()) })
    }

    /// A finished upload's bytes, in `chunk_size` chunks
    /// ([`TUS_STREAM_CHUNK_SIZE`] is the usual value).
    fn stream<'a>(
        &'a self,
        upload_id: &'a str,
        chunk_size: usize,
    ) -> BoxFuture<'a, Result<ObjectStream, StorageError>>;

    /// Remove an upload's bytes, record and idempotency entry. Idempotent.
    fn delete<'a>(&'a self, upload_id: &'a str) -> BoxFuture<'a, Result<(), StorageError>>;

    /// The ids of every stored upload; empty when there are none.
    fn list_ids(&self) -> BoxFuture<'_, Result<Vec<String>, StorageError>>;

    /// The upload a creation `Idempotency-Key` produced (`digest` is the
    /// SHA-256 hex of owner and key).
    fn find_idempotent<'a>(
        &'a self,
        digest: &'a str,
    ) -> BoxFuture<'a, Result<Option<String>, StorageError>>;

    /// Record which upload a creation `Idempotency-Key` produced.
    fn remember_idempotent<'a>(
        &'a self,
        digest: &'a str,
        upload_id: &'a str,
    ) -> BoxFuture<'a, Result<(), StorageError>>;

    /// Every stored upload's record; an id whose record vanished between
    /// the listing and the read is skipped.
    fn list_uploads(&self) -> BoxFuture<'_, Result<Vec<TusUpload>, StorageError>> {
        Box::pin(async move {
            let mut uploads: Vec<TusUpload> = Vec::new();
            for upload_id in self.list_ids().await? {
                if let Some(upload) = self.load(&upload_id).await? {
                    uploads.push(upload);
                }
            }
            Ok(uploads)
        })
    }

    /// Delete every incomplete upload past its `expires_at` at `now`
    /// (`None`: the system clock) and return their ids.
    ///
    /// Run it on a schedule. Each upload is re-read under the lock the
    /// router writes under, and one with a request in progress is skipped.
    /// A complete upload is never purged, notified or not: its bytes belong
    /// to the service, which deletes them with [`delete`](Self::delete).
    fn purge_expired(
        &self,
        now: Option<DateTime<Utc>>,
    ) -> BoxFuture<'_, Result<Vec<String>, StorageError>> {
        Box::pin(async move {
            let moment: DateTime<Utc> = now.unwrap_or_else(Utc::now);
            let mut purged: Vec<String> = Vec::new();
            for candidate in self.list_uploads().await? {
                if !candidate.is_expired(moment) {
                    continue;
                }
                let Some(_guard) = self.locks().try_hold(&candidate.id) else {
                    continue;
                };
                if let Some(upload) = self.load(&candidate.id).await?
                    && upload.is_expired(moment)
                {
                    self.delete(&upload.id).await?;
                    purged.push(upload.id);
                }
            }
            Ok(purged)
        })
    }
}

/// Replace `target` with `text` through a uniquely named temporary file in
/// its directory, synced before the rename.
fn atomic_write(target: &Path, text: &str) -> Result<(), StorageError> {
    let directory: &Path = target.parent().unwrap_or_else(|| Path::new("."));
    let name: String = target
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let (mut file, temporary): (std::fs::File, PathBuf) = loop {
        let mut suffix: [u8; 6] = [0; 6];
        getrandom::fill(&mut suffix).map_err(|error| StorageError::Io(error.into()))?;
        let path: PathBuf = directory.join(format!(".{name}.{}.tmp", hex(&suffix)));
        match std::fs::File::options()
            .write(true)
            .create_new(true)
            .open(&path)
        {
            Ok(file) => break (file, path),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error.into()),
        }
    };
    let written: std::io::Result<()> = file
        .write_all(text.as_bytes())
        .and_then(|()| file.sync_all())
        .and_then(|()| std::fs::rename(&temporary, target));
    if let Err(error) = written {
        let _ = std::fs::remove_file(&temporary);
        return Err(error.into());
    }
    Ok(())
}

fn read_text(path: &Path) -> Result<Option<String>, StorageError> {
    match std::fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

fn remove_file(path: &Path) -> Result<(), StorageError> {
    match std::fs::remove_file(path) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error.into()),
        _ => Ok(()),
    }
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

/// Keep tus uploads in a directory of the server: Python's
/// `LocalTusStore`.
///
/// Layout under `root`: `<id>.json` holds the record (replaced atomically
/// by rename), `<id>.bin` the bytes, written in place at the offset and
/// synced, and `_idempotency/<digest>` the upload id a creation key
/// produced. File names come from the generated id only, never from
/// `Upload-Metadata`, so a client name cannot escape `root`. The layout
/// and the record are Python's, byte for byte: both SDKs serve the same
/// directory.
///
/// ```
/// use std::sync::Arc;
/// use tempest_rust_sdk::storage::{LocalTusStore, TusStore};
///
/// let store: Arc<dyn TusStore> = Arc::new(LocalTusStore::new("/var/lib/app/tus"));
/// assert_eq!(store.min_chunk_size(), 0);
/// ```
#[derive(Debug)]
pub struct LocalTusStore {
    root: PathBuf,
    locks: TusUploadLocks,
}

impl LocalTusStore {
    /// A store over `root`, created with its parents on first write.
    #[must_use]
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            locks: TusUploadLocks::default(),
        }
    }

    /// The directory uploads live in.
    #[must_use]
    pub fn root(&self) -> &Path {
        &self.root
    }

    fn record_path(&self, upload_id: &str) -> PathBuf {
        self.root.join(format!("{upload_id}.json"))
    }

    fn idempotency_path(&self, digest: &str) -> PathBuf {
        self.root.join(IDEMPOTENCY_DIR).join(digest)
    }

    /// Path of an upload's bytes, `root/<id>.bin`. Once the upload is
    /// complete this is the finished file, ready to move or read.
    ///
    /// # Errors
    ///
    /// [`StorageError::Invalid`] when `upload_id` is not a valid id.
    pub fn data_path(&self, upload_id: &str) -> Result<PathBuf, StorageError> {
        if !valid_upload_id(upload_id) {
            return Err(invalid_id());
        }
        Ok(self.root.join(format!("{upload_id}.bin")))
    }

    fn write_record(root: &Path, target: &Path, upload: &TusUpload) -> Result<(), StorageError> {
        std::fs::create_dir_all(root)?;
        atomic_write(target, &upload.to_json())
    }
}

impl TusStore for LocalTusStore {
    fn locks(&self) -> &TusUploadLocks {
        &self.locks
    }

    fn create<'a>(&'a self, upload: &'a TusUpload) -> BoxFuture<'a, Result<(), StorageError>> {
        Box::pin(async move {
            let data: PathBuf = self.data_path(&upload.id)?;
            let (root, record, upload): (PathBuf, PathBuf, TusUpload) = (
                self.root.clone(),
                self.record_path(&upload.id),
                upload.clone(),
            );
            blocking(move || {
                std::fs::create_dir_all(&root)?;
                std::fs::File::options()
                    .write(true)
                    .create_new(true)
                    .open(&data)?;
                Self::write_record(&root, &record, &upload)
            })
            .await
        })
    }

    fn load<'a>(
        &'a self,
        upload_id: &'a str,
    ) -> BoxFuture<'a, Result<Option<TusUpload>, StorageError>> {
        Box::pin(async move {
            if !valid_upload_id(upload_id) {
                return Ok(None);
            }
            let path: PathBuf = self.record_path(upload_id);
            blocking(move || {
                read_text(&path)?
                    .map(|raw| TusUpload::from_json(&raw))
                    .transpose()
            })
            .await
        })
    }

    fn save<'a>(&'a self, upload: &'a TusUpload) -> BoxFuture<'a, Result<(), StorageError>> {
        Box::pin(async move {
            if !valid_upload_id(&upload.id) {
                return Err(invalid_id());
            }
            let (root, record, upload): (PathBuf, PathBuf, TusUpload) = (
                self.root.clone(),
                self.record_path(&upload.id),
                upload.clone(),
            );
            blocking(move || Self::write_record(&root, &record, &upload)).await
        })
    }

    fn write<'a>(
        &'a self,
        upload: &'a TusUpload,
        data: &'a mut (dyn AsyncRead + Unpin + Send),
        size: u64,
    ) -> BoxFuture<'a, Result<(), StorageError>> {
        Box::pin(async move {
            let path: PathBuf = self.data_path(&upload.id)?;
            let mut file: tokio::fs::File = tokio::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(&path)
                .await?;
            file.set_len(upload.offset).await?;
            file.seek(SeekFrom::Start(upload.offset)).await?;
            let copied: u64 = tokio::io::copy(&mut data.take(size), &mut file).await?;
            if copied < size {
                return Err(StorageError::Invalid(
                    "chunk stream ended before its declared size".to_owned(),
                ));
            }
            file.sync_all().await?;
            Ok(())
        })
    }

    fn finalize<'a>(&'a self, upload: &'a TusUpload) -> BoxFuture<'a, Result<(), StorageError>> {
        let _ = upload;
        Box::pin(async { Ok(()) })
    }

    fn stream<'a>(
        &'a self,
        upload_id: &'a str,
        chunk_size: usize,
    ) -> BoxFuture<'a, Result<ObjectStream, StorageError>> {
        Box::pin(async move {
            let path: PathBuf = self.data_path(upload_id)?;
            let mut file: std::fs::File = blocking(move || Ok(std::fs::File::open(path)?)).await?;
            let size: usize = chunk_size.max(1);
            let chunks = std::iter::from_fn(move || {
                let mut block: Vec<u8> = Vec::with_capacity(size);
                match (&mut file).take(size as u64).read_to_end(&mut block) {
                    Ok(0) => None,
                    Ok(_) => Some(Ok(block)),
                    Err(error) => Some(Err(StorageError::Io(error))),
                }
            });
            Ok(ObjectStream::spawn(chunks))
        })
    }

    fn delete<'a>(&'a self, upload_id: &'a str) -> BoxFuture<'a, Result<(), StorageError>> {
        Box::pin(async move {
            let upload: Option<TusUpload> = self.load(upload_id).await?;
            if !valid_upload_id(upload_id) {
                return Ok(());
            }
            let entry: Option<PathBuf> = upload
                .and_then(|upload| upload.idempotency_digest)
                .map(|digest| self.idempotency_path(&digest));
            let (data, record, upload_id): (PathBuf, PathBuf, String) = (
                self.data_path(upload_id)?,
                self.record_path(upload_id),
                upload_id.to_owned(),
            );
            blocking(move || {
                if let Some(entry) = entry
                    && read_text(&entry)?.as_deref() == Some(upload_id.as_str())
                {
                    remove_file(&entry)?;
                }
                remove_file(&data)?;
                remove_file(&record)
            })
            .await
        })
    }

    fn list_ids(&self) -> BoxFuture<'_, Result<Vec<String>, StorageError>> {
        let root: PathBuf = self.root.clone();
        Box::pin(blocking(move || {
            let entries: std::fs::ReadDir = match std::fs::read_dir(&root) {
                Ok(entries) => entries,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    return Ok(Vec::new());
                }
                Err(error) => return Err(error.into()),
            };
            let mut ids: Vec<String> = Vec::new();
            for entry in entries {
                let name: String = entry?.file_name().to_string_lossy().into_owned();
                if let Some(stem) = name.strip_suffix(".json")
                    && valid_upload_id(stem)
                {
                    ids.push(stem.to_owned());
                }
            }
            ids.sort();
            Ok(ids)
        }))
    }

    fn find_idempotent<'a>(
        &'a self,
        digest: &'a str,
    ) -> BoxFuture<'a, Result<Option<String>, StorageError>> {
        Box::pin(async move {
            if !valid_digest(digest) {
                return Ok(None);
            }
            let path: PathBuf = self.idempotency_path(digest);
            blocking(move || {
                Ok(read_text(&path)?
                    .map(|text| crate::python::strip(&text).to_owned())
                    .filter(|text| !text.is_empty()))
            })
            .await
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
            let (path, upload_id): (PathBuf, String) =
                (self.idempotency_path(digest), upload_id.to_owned());
            blocking(move || {
                if let Some(parent) = path.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                atomic_write(&path, &upload_id)
            })
            .await
        })
    }
}
