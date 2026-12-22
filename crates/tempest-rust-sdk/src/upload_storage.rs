//! The upload backend protocol: Python's `UploadStorage` and `UploadResult`
//! (`tempest_fastapi_sdk.utils.storage_backends`), shared by the panel's
//! upload fields and the storage integrations.

use std::fmt;
use std::path::PathBuf;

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
