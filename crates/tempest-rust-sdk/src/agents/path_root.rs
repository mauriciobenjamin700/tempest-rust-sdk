//! The directory a model may name files of.

use std::fs::File;
use std::io::{self, Read};
use std::path::{Path, PathBuf};

use axum::body::Bytes;

use super::tools::AgentToolError;

/// The largest file a tool reads: 64 MiB.
pub const MAX_PATH_FILE_BYTES: u64 = 64 * 1024 * 1024;

/// A directory the `path` argument of a tool is confined to.
///
/// The model writes the path, and it writes what whoever talks to it asks
/// for. So the path is resolved, symbolic links included, and must end in a
/// regular file inside the directory. Every refusal has the same message:
/// a tool that told "outside" from "missing" would say which files the
/// host has.
///
/// ```
/// use tempest_rust_sdk::agents::PathRoot;
///
/// let root: PathRoot = PathRoot::new(std::env::temp_dir())?;
/// assert!(root.read("../etc/passwd").is_err());
/// # Ok::<(), std::io::Error>(())
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PathRoot {
    directory: PathBuf,
}

fn refused() -> AgentToolError {
    AgentToolError::new("'path' must name a file under the allowed directory")
}

impl PathRoot {
    /// Confine to `directory`.
    ///
    /// # Errors
    ///
    /// When it does not exist or is not a directory.
    pub fn new(directory: impl AsRef<Path>) -> io::Result<Self> {
        let directory: PathBuf = directory.as_ref().canonicalize()?;
        if !directory.is_dir() {
            return Err(io::Error::new(
                io::ErrorKind::NotADirectory,
                format!("path_root must be a directory: {}", directory.display()),
            ));
        }
        Ok(Self { directory })
    }

    /// The directory, resolved.
    #[must_use]
    pub fn directory(&self) -> &Path {
        &self.directory
    }

    /// The content of the file `path` names, relative to the directory. It
    /// blocks.
    ///
    /// # Errors
    ///
    /// With one message when the path is a URL, leaves the directory, is
    /// not a regular file or cannot be read; with another when the file is
    /// larger than [`MAX_PATH_FILE_BYTES`].
    pub fn read(&self, path: &str) -> Result<Bytes, AgentToolError> {
        if path.contains("://") || path.contains('\0') {
            return Err(refused());
        }
        let file: PathBuf = self
            .directory
            .join(path)
            .canonicalize()
            .map_err(|_| refused())?;
        if !file.starts_with(&self.directory) || !file.is_file() {
            return Err(refused());
        }
        let mut content: Vec<u8> = Vec::new();
        File::open(&file)
            .and_then(|file| file.take(MAX_PATH_FILE_BYTES + 1).read_to_end(&mut content))
            .map_err(|_| refused())?;
        if u64::try_from(content.len()).unwrap_or(u64::MAX) > MAX_PATH_FILE_BYTES {
            return Err(AgentToolError::new(format!(
                "the file is larger than {MAX_PATH_FILE_BYTES} bytes"
            )));
        }
        Ok(Bytes::from(content))
    }
}
