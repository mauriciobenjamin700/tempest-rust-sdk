//! Where the panel's upload fields store their files: Python's
//! `UploadStorage` protocol and its `LocalUploadStorage` and
//! `S3UploadStorage` backends (`tempest_fastapi_sdk.utils.storage_backends`),
//! plus the `sniff_mime` check `upload_accept` runs
//! (`tempest_fastapi_sdk.utils.upload`).

use std::fmt;
use std::path::{Component, Path, PathBuf};

use chrono::TimeDelta;

use crate::core::{BoxError, BoxFuture};

/// What [`UploadStorage::write_stream`] stored: Python's `UploadResult`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UploadResult {
    /// The key the object is read back with; the panel writes it into the
    /// column.
    pub key: String,
    /// Bytes written.
    pub size: u64,
    /// Where the file lives on disk, for a disk backend.
    pub path: Option<PathBuf>,
    /// A download URL, for a backend that mints one.
    pub url: Option<String>,
}

/// A backend for the panel's `upload_fields`: Python's `UploadStorage`
/// protocol.
///
/// The panel reads the multipart body whole, so `write_stream` takes the
/// bytes at once instead of Python's async chunk iterator. A backend that
/// cannot mint a temporary link answers `Ok(None)` from
/// [`presigned_url`](Self::presigned_url) (Python also accepts a
/// `PresignedUrlUnsupportedException`; here an `Err` is a failure). The two
/// provided methods stand for the Python runtime checks of the download
/// route: [`web_view_link`](Self::web_view_link) is
/// `SupportsWebViewLink`, [`local_path`](Self::local_path) the
/// `isinstance(storage, LocalUploadStorage)` branch.
pub trait UploadStorage: Send + Sync + fmt::Debug {
    /// Store `data` under `key` with `content_type`.
    ///
    /// # Errors
    ///
    /// The backend's failure; the panel answers `500`.
    fn write_stream<'a>(
        &'a self,
        key: &'a str,
        data: Vec<u8>,
        content_type: &'a str,
    ) -> BoxFuture<'a, Result<UploadResult, BoxError>>;

    /// Delete the object under `key`; `true` when one was removed.
    ///
    /// # Errors
    ///
    /// The backend's failure; the panel logs it and goes on.
    fn delete<'a>(&'a self, key: &'a str) -> BoxFuture<'a, Result<bool, BoxError>>;

    /// Whether an object lives at `key`.
    ///
    /// # Errors
    ///
    /// The backend's failure.
    fn exists<'a>(&'a self, key: &'a str) -> BoxFuture<'a, Result<bool, BoxError>>;

    /// A temporary download URL valid for `expires`, or `None` when the
    /// backend cannot mint one.
    ///
    /// # Errors
    ///
    /// The backend's failure; the panel answers `500`.
    fn presigned_url<'a>(
        &'a self,
        key: &'a str,
        expires: TimeDelta,
    ) -> BoxFuture<'a, Result<Option<String>, BoxError>>;

    /// A permanent link that opens only for someone the store authorizes
    /// (Python's `SupportsWebViewLink`); `None` by default.
    ///
    /// # Errors
    ///
    /// The backend's failure; the panel answers `500`.
    fn web_view_link<'a>(
        &'a self,
        _key: &'a str,
    ) -> BoxFuture<'a, Result<Option<String>, BoxError>> {
        Box::pin(async { Ok(None) })
    }

    /// The file on disk the download route streams when no link exists;
    /// `None` by default.
    fn local_path(&self, _key: &str) -> Option<PathBuf> {
        None
    }
}

/// Disk-backed [`UploadStorage`]: Python's `LocalUploadStorage`.
///
/// Writes `base_dir / key` and refuses a key that leaves `base_dir`. The
/// check is lexical (`..`, an absolute key); Python's `Path.resolve` also
/// follows symlinks. `content_type` has nowhere to go and is dropped, as
/// in Python.
#[derive(Debug, Clone)]
pub struct LocalUploadStorage {
    base_dir: PathBuf,
}

impl LocalUploadStorage {
    /// Use `base_dir`, created with its parents.
    ///
    /// # Errors
    ///
    /// The directory cannot be created or resolved.
    pub fn new(base_dir: impl AsRef<Path>) -> std::io::Result<Self> {
        std::fs::create_dir_all(base_dir.as_ref())?;
        Ok(Self {
            base_dir: std::fs::canonicalize(base_dir.as_ref())?,
        })
    }

    /// The resolved root of every write.
    #[must_use]
    pub fn base_dir(&self) -> &Path {
        &self.base_dir
    }

    /// Where `key` lives under `base_dir`; it may not exist: Python's
    /// `local_path`.
    ///
    /// # Errors
    ///
    /// [`std::io::ErrorKind::InvalidInput`] when `key` leaves `base_dir`.
    pub fn local_path(&self, key: &str) -> std::io::Result<PathBuf> {
        let mut parts: Vec<&std::ffi::OsStr> = Vec::new();
        for component in Path::new(key).components() {
            match component {
                Component::Normal(part) => parts.push(part),
                Component::CurDir => {}
                Component::ParentDir if parts.pop().is_some() => {}
                Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::InvalidInput,
                        format!("upload key {key:?} escapes base_dir"),
                    ));
                }
            }
        }
        Ok(parts
            .into_iter()
            .fold(self.base_dir.clone(), |path, part| path.join(part)))
    }
}

impl UploadStorage for LocalUploadStorage {
    fn write_stream<'a>(
        &'a self,
        key: &'a str,
        data: Vec<u8>,
        _content_type: &'a str,
    ) -> BoxFuture<'a, Result<UploadResult, BoxError>> {
        Box::pin(async move {
            let target: PathBuf = Self::local_path(self, key)?;
            if let Some(parent) = target.parent() {
                tokio::fs::create_dir_all(parent).await?;
            }
            if let Err(error) = tokio::fs::write(&target, &data).await {
                let _ = tokio::fs::remove_file(&target).await;
                return Err(error.into());
            }
            Ok(UploadResult {
                key: key.to_owned(),
                size: data.len() as u64,
                path: Some(target),
                url: None,
            })
        })
    }

    fn delete<'a>(&'a self, key: &'a str) -> BoxFuture<'a, Result<bool, BoxError>> {
        Box::pin(async move {
            let target: PathBuf = Self::local_path(self, key)?;
            if !tokio::fs::try_exists(&target).await? {
                return Ok(false);
            }
            tokio::fs::remove_file(&target).await?;
            Ok(true)
        })
    }

    fn exists<'a>(&'a self, key: &'a str) -> BoxFuture<'a, Result<bool, BoxError>> {
        Box::pin(async move { Ok(tokio::fs::try_exists(Self::local_path(self, key)?).await?) })
    }

    fn presigned_url<'a>(
        &'a self,
        _key: &'a str,
        _expires: TimeDelta,
    ) -> BoxFuture<'a, Result<Option<String>, BoxError>> {
        Box::pin(async { Ok(None) })
    }

    fn local_path(&self, key: &str) -> Option<PathBuf> {
        Self::local_path(self, key).ok()
    }
}

/// [`UploadStorage`] on an S3-compatible store: Python's `S3UploadStorage`.
#[cfg(feature = "s3")]
#[derive(Clone)]
pub struct S3UploadStorage {
    /// The shared client.
    pub client: crate::storage::AsyncS3Client,
    /// Target bucket; `None` uses the client's default bucket.
    pub bucket: Option<String>,
}

#[cfg(feature = "s3")]
impl fmt::Debug for S3UploadStorage {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("S3UploadStorage")
            .field("bucket", &self.bucket)
            .finish_non_exhaustive()
    }
}

#[cfg(feature = "s3")]
impl S3UploadStorage {
    /// Store through `client`, in `bucket` or the client's default.
    #[must_use]
    pub const fn new(client: crate::storage::AsyncS3Client, bucket: Option<String>) -> Self {
        Self { client, bucket }
    }

    fn get_options(&self, expires: TimeDelta) -> crate::storage::PresignedGetOptions {
        crate::storage::PresignedGetOptions {
            bucket: self.bucket.clone(),
            expires,
            ..crate::storage::PresignedGetOptions::default()
        }
    }
}

#[cfg(feature = "s3")]
impl UploadStorage for S3UploadStorage {
    fn write_stream<'a>(
        &'a self,
        key: &'a str,
        data: Vec<u8>,
        content_type: &'a str,
    ) -> BoxFuture<'a, Result<UploadResult, BoxError>> {
        Box::pin(async move {
            let size: u64 = data.len() as u64;
            let options = crate::storage::PutObjectOptions {
                bucket: self.bucket.clone(),
                content_type: content_type.to_owned(),
                ..crate::storage::PutObjectOptions::default()
            };
            self.client.put_object(key, data, options).await?;
            let url: String = self
                .client
                .presigned_get_url(key, self.get_options(TimeDelta::hours(1)))?;
            Ok(UploadResult {
                key: key.to_owned(),
                size,
                path: None,
                url: Some(url),
            })
        })
    }

    fn delete<'a>(&'a self, key: &'a str) -> BoxFuture<'a, Result<bool, BoxError>> {
        Box::pin(async move {
            self.client
                .remove_object(key, self.bucket.as_deref())
                .await?;
            Ok(true)
        })
    }

    fn exists<'a>(&'a self, key: &'a str) -> BoxFuture<'a, Result<bool, BoxError>> {
        Box::pin(async move {
            Ok(self
                .client
                .stat_object(key, self.bucket.as_deref())
                .await
                .is_ok())
        })
    }

    fn presigned_url<'a>(
        &'a self,
        key: &'a str,
        expires: TimeDelta,
    ) -> BoxFuture<'a, Result<Option<String>, BoxError>> {
        Box::pin(async move {
            Ok(Some(
                self.client
                    .presigned_get_url(key, self.get_options(expires))?,
            ))
        })
    }
}

/// Leading bytes and the type they mark: Python's `_MAGIC_SIGNATURES`.
const MAGIC_SIGNATURES: [(&[u8], &str); 6] = [
    (b"\xff\xd8\xff", "image/jpeg"),
    (b"\x89PNG\r\n\x1a\n", "image/png"),
    (b"GIF87a", "image/gif"),
    (b"GIF89a", "image/gif"),
    (b"BM", "image/bmp"),
    (b"%PDF-", "application/pdf"),
];

/// HEVC-coded HEIF brands. Ported from `tempest_fastapi_sdk`'s
/// `HEIC_BRANDS`.
const HEIC_BRANDS: [&[u8]; 8] = [
    b"heic", b"heix", b"heim", b"heis", b"hevc", b"hevx", b"hevm", b"hevs",
];

/// Codec-neutral HEIF brands. Ported from `tempest_fastapi_sdk`'s
/// `HEIF_STRUCTURAL_BRANDS`.
const HEIF_STRUCTURAL_BRANDS: [&[u8]; 2] = [b"mif1", b"msf1"];

/// The types [`sniff_mime`] recognizes: Python's `SNIFFABLE_MIMETYPES`.
pub(crate) const SNIFFABLE_MIMETYPES: [&str; 7] = [
    "image/jpeg",
    "image/png",
    "image/gif",
    "image/bmp",
    "application/pdf",
    "image/webp",
    "image/heic",
];

/// Whether an ISO-BMFF `ftyp` box declares HEIC: Python's `_is_heic_ftyp`.
fn is_heic_ftyp(prefix: &[u8]) -> bool {
    let major: &[u8] = prefix.get(8..12).unwrap_or_default();
    if HEIC_BRANDS.contains(&major) {
        return true;
    }
    if !HEIF_STRUCTURAL_BRANDS.contains(&major) {
        return false;
    }
    let declared: usize = prefix
        .get(..4)
        .and_then(|size| <[u8; 4]>::try_from(size).ok())
        .map_or(0, |size| u32::from_be_bytes(size) as usize);
    let box_end: usize = declared.min(prefix.len());
    (16..box_end.saturating_sub(3))
        .step_by(4)
        .any(|offset| HEIC_BRANDS.contains(&&prefix[offset..offset + 4]))
}

/// The type the leading bytes of a file mark, or `None`: Python's
/// `sniff_mime`.
pub(crate) fn sniff_mime(prefix: &[u8]) -> Option<&'static str> {
    if let Some((_, mime)) = MAGIC_SIGNATURES
        .iter()
        .find(|(signature, _)| prefix.starts_with(signature))
    {
        return Some(mime);
    }
    if prefix.get(..4) == Some(b"RIFF") && prefix.get(8..12) == Some(b"WEBP") {
        return Some("image/webp");
    }
    if prefix.get(4..8) == Some(b"ftyp") && is_heic_ftyp(prefix) {
        return Some("image/heic");
    }
    None
}

#[cfg(test)]
mod tests {
    use super::{LocalUploadStorage, UploadStorage, sniff_mime};

    #[test]
    fn signatures_are_sniffed() {
        assert_eq!(sniff_mime(b"%PDF-1.7"), Some("application/pdf"));
        assert_eq!(sniff_mime(b"RIFF\0\0\0\0WEBPVP8 "), Some("image/webp"));
        assert_eq!(
            sniff_mime(b"\0\0\0\x18ftypmif1\0\0\0\0heic\0\0\0\0"),
            Some("image/heic")
        );
        assert_eq!(sniff_mime(b"\0\0\0\x14ftypmif1\0\0\0\0av01"), None);
        assert_eq!(sniff_mime(b"hello"), None);
    }

    #[tokio::test]
    async fn the_local_backend_writes_under_its_base() {
        let dir: std::path::PathBuf =
            std::env::temp_dir().join(format!("tempest-upload-{}", uuid::Uuid::new_v4()));
        let storage: LocalUploadStorage = LocalUploadStorage::new(&dir).expect("base dir");
        let stored = storage
            .write_stream("docs/a.txt", b"hi".to_vec(), "text/plain")
            .await
            .expect("written");
        assert_eq!(stored.size, 2);
        assert!(storage.exists("docs/a.txt").await.expect("exists"));
        assert!(UploadStorage::local_path(&storage, "docs/../docs/a.txt").is_some());
        assert!(storage.local_path("../out.txt").is_err());
        assert!(storage.local_path("/etc/passwd").is_err());
        assert!(storage.delete("docs/a.txt").await.expect("deleted"));
        assert!(!storage.delete("docs/a.txt").await.expect("gone"));
        std::fs::remove_dir_all(dir).expect("cleanup");
    }
}
