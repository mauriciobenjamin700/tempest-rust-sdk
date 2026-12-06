//! The encryption migrations of the local store: `encrypt_existing` and
//! `reencrypt`.

use std::fs::{File, Metadata};
use std::path::PathBuf;

use super::ops::{ObjectMeta, ObjectWriter, TempFile, plain_chunks};
use super::{Inner, LOCAL_STORAGE_CHUNK_SIZE, LocalObjectStorageClient};
use crate::storage::crypto::{EncryptedHeader, LocalObjectCipher};
use crate::storage::error::StorageError;

/// What tells a file changed while it was read: inode, size and
/// modification time.
fn fingerprint(info: &Metadata) -> (u64, u64, Option<std::time::SystemTime>) {
    #[cfg(unix)]
    let inode: u64 = std::os::unix::fs::MetadataExt::ino(info);
    #[cfg(not(unix))]
    let inode: u64 = 0;
    (inode, info.len(), info.modified().ok())
}

/// Rewrite one object under the write key when it needs it. The new file
/// is swapped in only if the object did not change while it was read; a
/// concurrent write wins and the object is left for the next run.
pub(super) fn rewrite_sync(
    inner: &Inner,
    key: &str,
    bucket: Option<&str>,
    rotate: bool,
) -> Result<bool, StorageError> {
    let Some(cipher) = &inner.cipher else {
        return Err(StorageError::Invalid(
            "this store has no encryption_keys to encrypt with".to_owned(),
        ));
    };
    let path: PathBuf = inner.object_path(key, bucket)?;
    let Ok(mut handle) = File::open(&path) else {
        return Ok(false);
    };
    let before: Metadata = handle.metadata()?;
    if before.is_dir() {
        return Ok(false);
    }
    let header: Option<EncryptedHeader> = EncryptedHeader::read(&mut handle)?;
    let source: Box<dyn Iterator<Item = Result<Vec<u8>, StorageError>>> = if rotate {
        let Some(header) = header.filter(|header| header.key_id != cipher.write_key_id()) else {
            return Ok(false);
        };
        Box::new(
            LocalObjectCipher::reader(
                cipher,
                handle,
                header,
                before.len(),
                &inner.object_name(key, bucket)?,
            )?
            .iter_range(0, None),
        )
    } else {
        if header.is_some() {
            return Ok(false);
        }
        Box::new(plain_chunks(handle, None, LOCAL_STORAGE_CHUNK_SIZE))
    };
    let meta: Option<ObjectMeta> = inner.read_meta(key, bucket);
    let (file, temp): (File, TempFile) = TempFile::create(&inner.base_dir)?;
    let mut writer: ObjectWriter = inner.writer(file, key, bucket)?;
    for chunk in source {
        writer.write(&chunk?)?;
    }
    let etag: String = writer.finish()?;
    let Ok(after) = std::fs::metadata(&path) else {
        return Ok(false);
    };
    if fingerprint(&after) != fingerprint(&before) {
        return Ok(false);
    }
    let (content_type, metadata) = meta.map_or_else(
        || {
            (
                "application/octet-stream".to_owned(),
                indexmap::IndexMap::new(),
            )
        },
        |meta| (meta.content_type, meta.metadata),
    );
    inner.commit(
        &temp,
        key,
        bucket,
        &ObjectMeta {
            content_type,
            metadata,
            etag,
        },
    )?;
    Ok(true)
}

impl LocalObjectStorageClient {
    /// Encrypt every plaintext object under `prefix` with the write key:
    /// the migration of a store that held files before keys were set.
    /// Idempotent; content type and metadata are kept, the `ETag` becomes the
    /// MD5 of the encrypted file. Returns how many objects it encrypted.
    ///
    /// # Errors
    ///
    /// [`StorageError::Invalid`] without keys or for an invalid bucket,
    /// [`StorageError::Io`], [`StorageError::Disabled`].
    pub async fn encrypt_existing(
        &self,
        prefix: &str,
        bucket: Option<&str>,
    ) -> Result<u64, StorageError> {
        self.rewrite_all(prefix, bucket, false).await
    }

    /// Rewrite every object sealed with an older key under the write key:
    /// the second half of a key rotation. Idempotent; plaintext objects are
    /// skipped. An object that fails to decrypt stops the run, before
    /// anything is written for it.
    ///
    /// # Errors
    ///
    /// [`StorageError::Integrity`] when an object fails to decrypt, and the
    /// errors of [`encrypt_existing`](Self::encrypt_existing).
    pub async fn reencrypt(&self, prefix: &str, bucket: Option<&str>) -> Result<u64, StorageError> {
        self.rewrite_all(prefix, bucket, true).await
    }
}
