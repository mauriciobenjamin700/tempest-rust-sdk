//! Streamed, memoized SHA-256 digests of immutable artifact sources: the
//! port of `tempest_fastapi_sdk.artifacts.digest`.
//!
//! An artifact's `file_key` (and a bundled file on disk) is immutable for
//! its identity, so the `(sha256, size)` pair is computed once. Both
//! helpers read 1 MiB chunks, never the whole payload, and memoize the
//! result in a process-local map keyed by the immutable identity: the
//! path, or the `(bucket, key)` pair.

use std::collections::HashMap;
use std::fmt::Write;
use std::fs::File;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex, PoisonError};

use sha2::{Digest, Sha256};

#[cfg(feature = "minio")]
use crate::storage::{AsyncMinioClient, ObjectStream, StorageError, StreamOptions};

/// Bytes read per chunk: 1 MiB, Python's `_CHUNK_SIZE`.
const CHUNK_SIZE: usize = 1024 * 1024;

/// Computed `(sha256, size)` pairs, by immutable identity.
type DigestCache<K> = LazyLock<Mutex<HashMap<K, (String, u64)>>>;

/// Digests already computed, by path.
static FILE_CACHE: DigestCache<PathBuf> = LazyLock::new(|| Mutex::new(HashMap::new()));

/// Digests already computed, by `(bucket, key)`.
#[cfg(feature = "minio")]
static OBJECT_CACHE: DigestCache<(String, String)> = LazyLock::new(|| Mutex::new(HashMap::new()));

/// Hex-encode a digest, lowercase, as `hexdigest()`.
fn hex(digest: &[u8]) -> String {
    digest.iter().fold(String::new(), |mut out, byte| {
        let _ = write!(out, "{byte:02x}");
        out
    })
}

/// `(sha256, size)` of a file, streamed.
fn read_file_digest(path: &Path) -> io::Result<(String, u64)> {
    let mut file: File = File::open(path)?;
    let mut hasher: Sha256 = Sha256::new();
    let mut buffer: Vec<u8> = vec![0; CHUNK_SIZE];
    let mut size: u64 = 0;
    loop {
        let read: usize = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
        size += read as u64;
    }
    Ok((hex(&hasher.finalize()), size))
}

/// The streamed `(sha256, size)` of a file on disk, memoized by path.
///
/// The read runs on tokio's blocking pool (Python's `asyncio.to_thread`),
/// so the runtime stays responsive; repeat calls with the same path never
/// read the file again.
///
/// ```
/// use tempest_rust_sdk::artifacts::file_digest;
///
/// # tokio::runtime::Builder::new_current_thread().build().unwrap().block_on(async {
/// let path = std::env::temp_dir().join("tempest-file-digest-doc.bin");
/// std::fs::write(&path, b"abc").unwrap();
/// let (sha256, size) = file_digest(&path).await.unwrap();
/// assert_eq!(sha256, "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
/// assert_eq!(size, 3);
/// # });
/// ```
///
/// # Errors
///
/// The I/O error of opening or reading the file; a failure is not cached.
pub async fn file_digest(path: impl AsRef<Path>) -> io::Result<(String, u64)> {
    let path: PathBuf = path.as_ref().to_path_buf();
    if let Some(cached) = FILE_CACHE
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get(&path)
    {
        return Ok(cached.clone());
    }
    let source: PathBuf = path.clone();
    let computed: (String, u64) = tokio::task::spawn_blocking(move || read_file_digest(&source))
        .await
        .map_err(io::Error::other)??;
    FILE_CACHE
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .insert(path, computed.clone());
    Ok(computed)
}

/// The streamed `(sha256, size)` of a stored object, memoized by
/// `(bucket, key)`: safe because an object key is immutable for its
/// content.
///
/// # Errors
///
/// The client's errors opening or reading the object; a failure is not
/// cached.
#[cfg(feature = "minio")]
pub async fn object_digest(
    client: &AsyncMinioClient,
    bucket: &str,
    key: &str,
) -> Result<(String, u64), StorageError> {
    let cache_key: (String, String) = (bucket.to_owned(), key.to_owned());
    if let Some(cached) = OBJECT_CACHE
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get(&cache_key)
    {
        return Ok(cached.clone());
    }
    let mut stream: ObjectStream = client
        .stream_object(
            key,
            StreamOptions {
                bucket: Some(bucket.to_owned()),
                chunk_size: CHUNK_SIZE,
                ..StreamOptions::default()
            },
        )
        .await?;
    let mut hasher: Sha256 = Sha256::new();
    let mut size: u64 = 0;
    while let Some(chunk) = stream.next_chunk().await {
        let chunk = chunk?;
        hasher.update(&chunk);
        size += chunk.len() as u64;
    }
    let computed: (String, u64) = (hex(&hasher.finalize()), size);
    OBJECT_CACHE
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .insert(cache_key, computed.clone());
    Ok(computed)
}
