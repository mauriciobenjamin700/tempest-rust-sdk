//! Bucket and key validation and the confinement of every path to the
//! store.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use super::LOCAL_META_SUFFIX;
use crate::python::repr_str;
use crate::storage::error::StorageError;

/// Whether one segment of a bucket or key is acceptable: not empty, not
/// `.`/`..`, no backslash or NUL, not ending in the metadata suffix.
pub(super) fn segment_ok(segment: &str) -> bool {
    !segment.is_empty()
        && segment != "."
        && segment != ".."
        && !segment.contains(['\\', '\0'])
        && !segment.ends_with(LOCAL_META_SUFFIX)
}

/// Validate a bucket name: one valid segment, not starting with `.`.
pub(super) fn check_bucket(bucket: &str) -> Result<&str, StorageError> {
    if bucket.contains('/') || bucket.starts_with('.') || !segment_ok(bucket) {
        return Err(StorageError::Invalid(format!(
            "invalid bucket name {}",
            repr_str(bucket)
        )));
    }
    Ok(bucket)
}

/// Validate an object key, `/`-separated.
pub(super) fn check_key(key: &str) -> Result<&str, StorageError> {
    if key.is_empty() || key.starts_with('/') || !key.split('/').all(segment_ok) {
        return Err(StorageError::Invalid(format!(
            "invalid object key {}",
            repr_str(key)
        )));
    }
    Ok(key)
}

/// Python's non-strict `Path.resolve()`: the longest existing ancestor is
/// canonicalized (symlinks followed) and the rest appended as is.
pub(super) fn resolve(path: &Path) -> PathBuf {
    let mut existing: &Path = path;
    let mut rest: Vec<OsString> = Vec::new();
    loop {
        if let Ok(canonical) = std::fs::canonicalize(existing) {
            let mut resolved: PathBuf = canonical;
            for part in rest.iter().rev() {
                resolved.push(part);
            }
            return resolved;
        }
        match (existing.parent(), existing.file_name()) {
            (Some(parent), Some(name)) => {
                rest.push(name.to_owned());
                existing = parent;
            }
            _ => return path.to_path_buf(),
        }
    }
}

/// Join `relative` under `root` and refuse anything that resolves out of
/// it, symlinks included.
pub(super) fn inside(root: &Path, relative: &str) -> Result<PathBuf, StorageError> {
    let resolved_root: PathBuf = resolve(root);
    let candidate: PathBuf = resolve(&resolved_root.join(relative));
    if candidate == resolved_root || !candidate.starts_with(&resolved_root) {
        return Err(StorageError::Invalid(format!(
            "object path escapes the store: {}",
            repr_str(relative)
        )));
    }
    Ok(candidate)
}
