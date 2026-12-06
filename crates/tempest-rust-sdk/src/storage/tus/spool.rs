//! Bytes held in memory up to a limit, then in a temporary file: Python's
//! `tempfile.SpooledTemporaryFile`.

use std::io::{Cursor, SeekFrom};
use std::path::PathBuf;
use std::pin::Pin;
use std::task::{Context, Poll};

use tokio::io::{AsyncRead, AsyncSeekExt, AsyncWriteExt, ReadBuf};

use crate::storage::local::hex;

/// A temporary file removed on drop.
struct TempPath(PathBuf);

impl Drop for TempPath {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// A write-once buffer: memory until `limit` bytes, a temporary file past it.
pub(crate) struct Spool {
    limit: usize,
    memory: Vec<u8>,
    file: Option<(tokio::fs::File, TempPath)>,
    size: u64,
}

impl Spool {
    pub(crate) fn new(limit: usize) -> Self {
        Self {
            limit,
            memory: Vec::new(),
            file: None,
            size: 0,
        }
    }

    /// Bytes written so far.
    pub(crate) fn size(&self) -> u64 {
        self.size
    }

    async fn roll_over() -> std::io::Result<(tokio::fs::File, TempPath)> {
        loop {
            let mut suffix: [u8; 8] = [0; 8];
            getrandom::fill(&mut suffix).map_err(std::io::Error::from)?;
            let path: PathBuf =
                std::env::temp_dir().join(format!("tempest-tus-{}.spool", hex(&suffix)));
            match tokio::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .create_new(true)
                .open(&path)
                .await
            {
                Ok(file) => return Ok((file, TempPath(path))),
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(error) => return Err(error),
            }
        }
    }

    /// Append `data`, moving to a temporary file once past the limit.
    pub(crate) async fn write(&mut self, data: &[u8]) -> std::io::Result<()> {
        self.size += data.len() as u64;
        if self.file.is_none() && self.memory.len() + data.len() <= self.limit {
            self.memory.extend_from_slice(data);
            return Ok(());
        }
        if self.file.is_none() {
            let (mut file, path) = Self::roll_over().await?;
            file.write_all(&std::mem::take(&mut self.memory)).await?;
            self.file = Some((file, path));
        }
        if let Some((file, _)) = self.file.as_mut() {
            file.write_all(data).await?;
        }
        Ok(())
    }

    /// The bytes, from the first, as a reader.
    pub(crate) async fn into_reader(self) -> std::io::Result<SpoolReader> {
        match self.file {
            None => Ok(SpoolReader {
                source: Source::Memory(Cursor::new(self.memory)),
                _temporary: None,
            }),
            Some((mut file, path)) => {
                file.flush().await?;
                file.seek(SeekFrom::Start(0)).await?;
                Ok(SpoolReader {
                    source: Source::File(file),
                    _temporary: Some(path),
                })
            }
        }
    }
}

enum Source {
    Memory(Cursor<Vec<u8>>),
    File(tokio::fs::File),
}

/// The reader of a finished [`Spool`]; its temporary file goes with it.
pub(crate) struct SpoolReader {
    source: Source,
    _temporary: Option<TempPath>,
}

impl AsyncRead for SpoolReader {
    fn poll_read(
        self: Pin<&mut Self>,
        context: &mut Context<'_>,
        buffer: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        match &mut self.get_mut().source {
            Source::Memory(cursor) => Pin::new(cursor).poll_read(context, buffer),
            Source::File(file) => Pin::new(file).poll_read(context, buffer),
        }
    }
}
