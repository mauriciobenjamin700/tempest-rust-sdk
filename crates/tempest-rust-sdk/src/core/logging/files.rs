//! The per-level log files and their size rotation.

use std::ffi::OsString;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use super::setup::{HTTP_500_LOG_FILE, HTTP_500_MARKER};
use super::{LogLevel, LogRecord};
use crate::python;

/// Each standard level and the file that receives exactly that level.
///
/// Ported from `tempest_fastapi_sdk`'s `LEVEL_LOG_FILES`.
const LEVEL_LOG_FILES: [(LogLevel, &str); 5] = [
    (LogLevel::Debug, "debug.log"),
    (LogLevel::Info, "info.log"),
    (LogLevel::Warning, "warning.log"),
    (LogLevel::Error, "error.log"),
    (LogLevel::Critical, "critical.log"),
];

enum Route {
    Level(LogLevel),
    Http500,
}

/// The files [`configure_logging`](super::configure_logging) writes under
/// `log_dir`: one per level, by exact level, plus `500.log` for records
/// carrying the [`HTTP_500_MARKER`] field.
pub(super) struct LevelFiles {
    handlers: Vec<(Route, RotatingFile)>,
}

impl LevelFiles {
    /// Create `log_dir` and open every file in append mode.
    pub(super) fn open(log_dir: &Path, max_bytes: u64, backup_count: u32) -> io::Result<Self> {
        fs::create_dir_all(log_dir)?;
        let mut handlers: Vec<(Route, RotatingFile)> = Vec::with_capacity(6);
        for (level, name) in LEVEL_LOG_FILES {
            handlers.push((
                Route::Level(level),
                RotatingFile::open(log_dir.join(name), max_bytes, backup_count)?,
            ));
        }
        handlers.push((
            Route::Http500,
            RotatingFile::open(log_dir.join(HTTP_500_LOG_FILE), max_bytes, backup_count)?,
        ));
        Ok(Self { handlers })
    }

    /// Write `line` to every file whose route admits `record`.
    pub(super) fn write(&mut self, record: &LogRecord, line: &str) {
        let is_500: bool = record
            .fields
            .get(HTTP_500_MARKER)
            .is_some_and(python::is_truthy);
        for (route, file) in &mut self.handlers {
            let admitted: bool = match route {
                Route::Level(level) => *level == record.level,
                Route::Http500 => is_500,
            };
            if admitted && let Err(error) = file.emit(line) {
                eprintln!("--- Logging error ---\n{}: {error}", file.path.display());
            }
        }
    }
}

/// Python's `RotatingFileHandler`, or a plain `FileHandler` when
/// `max_bytes` is `0`.
struct RotatingFile {
    path: PathBuf,
    max_bytes: u64,
    backup_count: u32,
    file: Option<File>,
}

impl RotatingFile {
    fn open(path: PathBuf, max_bytes: u64, backup_count: u32) -> io::Result<Self> {
        let file: File = OpenOptions::new().create(true).append(true).open(&path)?;
        Ok(Self {
            path,
            max_bytes,
            backup_count,
            file: Some(file),
        })
    }

    fn stream(&mut self) -> io::Result<&mut File> {
        if self.file.is_none() {
            self.file = Some(
                OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(&self.path)?,
            );
        }
        self.file
            .as_mut()
            .ok_or_else(|| io::Error::other("log file is not open"))
    }

    fn emit(&mut self, line: &str) -> io::Result<()> {
        let message: String = format!("{line}\n");
        if self.should_rollover(&message)? {
            self.do_rollover()?;
        }
        let stream: &mut File = self.stream()?;
        stream.write_all(message.as_bytes())?;
        stream.flush()
    }

    /// Python's `shouldRollover`: never for an empty file, never for a
    /// path that is not a regular file, and the incoming message measured
    /// in characters, as Python's `len(msg)` measures it.
    fn should_rollover(&mut self, message: &str) -> io::Result<bool> {
        if self.max_bytes == 0 {
            return Ok(false);
        }
        let position: u64 = self.stream()?.seek(SeekFrom::End(0))?;
        if position == 0 {
            return Ok(false);
        }
        let length: u64 = u64::try_from(message.chars().count()).unwrap_or(u64::MAX);
        if position.saturating_add(length) < self.max_bytes {
            return Ok(false);
        }
        Ok(!self.path.exists() || self.path.is_file())
    }

    fn numbered(&self, index: u32) -> PathBuf {
        let mut name: OsString = self.path.clone().into_os_string();
        name.push(format!(".{index}"));
        PathBuf::from(name)
    }

    /// Python's `doRollover`: shift `.1` … `.n-1` up by one and move the
    /// live file to `.1`. With `backup_count` `0` nothing moves and the
    /// file keeps growing, as in Python.
    fn do_rollover(&mut self) -> io::Result<()> {
        self.file = None;
        if self.backup_count > 0 {
            for index in (1..self.backup_count).rev() {
                let source: PathBuf = self.numbered(index);
                let destination: PathBuf = self.numbered(index + 1);
                if source.exists() {
                    if destination.exists() {
                        fs::remove_file(&destination)?;
                    }
                    fs::rename(&source, &destination)?;
                }
            }
            let first: PathBuf = self.numbered(1);
            if first.exists() {
                fs::remove_file(&first)?;
            }
            if self.path.exists() {
                fs::rename(&self.path, &first)?;
            }
        }
        self.stream().map(|_| ())
    }
}
