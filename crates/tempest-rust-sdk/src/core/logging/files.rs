//! The per-level log files and their size or time rotation.

use std::ffi::OsString;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use super::setup::{HTTP_500_LOG_FILE, HTTP_500_MARKER};
use super::timed::{Clock, TimedRotation, system_clock};
use super::{LogLevel, LogRecord};
use crate::python;

/// Each standard level and the file that receives exactly that level.
///
/// Ported from `tempest_fastapi_sdk`'s `LEVEL_LOG_FILES`.
pub(super) const LEVEL_LOG_FILES: [(LogLevel, &str); 5] = [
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
    pub(super) fn open(
        log_dir: &Path,
        max_bytes: u64,
        backup_count: u32,
        rotate: Option<(&str, u32)>,
    ) -> io::Result<Self> {
        fs::create_dir_all(log_dir)?;
        let clock: Clock = system_clock();
        let mut handlers: Vec<(Route, RotatingFile)> = Vec::with_capacity(6);
        for (level, name) in LEVEL_LOG_FILES {
            handlers.push((
                Route::Level(level),
                RotatingFile::open(log_dir.join(name), max_bytes, backup_count, rotate, &clock)?,
            ));
        }
        handlers.push((
            Route::Http500,
            RotatingFile::open(
                log_dir.join(HTTP_500_LOG_FILE),
                max_bytes,
                backup_count,
                rotate,
                &clock,
            )?,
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

/// Python's `RotatingFileHandler`, `TimedRotatingFileHandler` when a
/// time unit is set (size then plays no part), or a plain `FileHandler`
/// when `max_bytes` is `0`.
struct RotatingFile {
    path: PathBuf,
    max_bytes: u64,
    backup_count: u32,
    file: Option<File>,
    timed: Option<TimedRotation>,
}

impl RotatingFile {
    fn open(
        path: PathBuf,
        max_bytes: u64,
        backup_count: u32,
        rotate: Option<(&str, u32)>,
        clock: &Clock,
    ) -> io::Result<Self> {
        let file: File = OpenOptions::new().create(true).append(true).open(&path)?;
        let timed: Option<TimedRotation> = rotate
            .map(|(when, units)| TimedRotation::new(when, units, &path, Arc::clone(clock)))
            .transpose()?;
        Ok(Self {
            path,
            max_bytes,
            backup_count,
            file: Some(file),
            timed,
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
        if let Some(timed) = self.timed.as_mut() {
            if timed.should_rollover(&self.path) {
                self.do_timed_rollover()?;
            }
        } else if self.should_rollover(&message)? {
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

    /// CPython's timed `doRollover`. When the destination already exists
    /// it returns without rescheduling, so every later record tries again,
    /// as in Python.
    fn do_timed_rollover(&mut self) -> io::Result<()> {
        let Some(timed) = self.timed.as_ref() else {
            return Ok(());
        };
        let current: i64 = timed.now();
        let destination: PathBuf = timed.destination(&self.path);
        if destination.exists() {
            return Ok(());
        }
        self.file = None;
        if self.path.exists() {
            fs::rename(&self.path, &destination)?;
        }
        if self.backup_count > 0 {
            for old in timed.files_to_delete(&self.path, self.backup_count)? {
                fs::remove_file(old)?;
            }
        }
        self.stream()?;
        if let Some(timed) = self.timed.as_mut() {
            timed.reschedule(current);
        }
        Ok(())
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

#[cfg(test)]
mod tests {
    use std::fs::{self, File};
    use std::path::Path;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicI64, Ordering};
    use std::time::{Duration, UNIX_EPOCH};

    use serde_json::{Map, Value};

    use super::RotatingFile;
    use crate::core::logging::timed::Clock;

    const FIXTURES: &str = include_str!("../../../tests/fixtures/rotation_time.json");

    fn play(scenario: &Value, directory: &Path) -> Map<String, Value> {
        for (name, mtime) in scenario["files"].as_object().expect("files") {
            let path = directory.join(name);
            fs::write(&path, format!("{name}\n")).expect("write");
            File::options()
                .write(true)
                .open(&path)
                .expect("open")
                .set_modified(UNIX_EPOCH + Duration::from_secs(mtime.as_u64().expect("mtime")))
                .expect("mtime");
        }
        let now: Arc<AtomicI64> = Arc::new(AtomicI64::new(0));
        let reading: Arc<AtomicI64> = Arc::clone(&now);
        let clock: Clock = Arc::new(move || reading.load(Ordering::SeqCst));
        let mut file: RotatingFile = RotatingFile::open(
            directory.join("app.log"),
            0,
            u32::try_from(scenario["backup_count"].as_u64().expect("backups")).expect("u32"),
            Some((
                scenario["when"].as_str().expect("when"),
                u32::try_from(scenario["interval"].as_u64().expect("interval")).expect("u32"),
            )),
            &clock,
        )
        .expect("open");
        for (index, step) in scenario["steps"]
            .as_array()
            .expect("steps")
            .iter()
            .enumerate()
        {
            let at: i64 = step.as_i64().expect("step");
            now.store(at, Ordering::SeqCst);
            file.emit(&format!("line {index} at {at}")).expect("emit");
        }
        drop(file);
        let mut names: Vec<String> = fs::read_dir(directory)
            .expect("dir")
            .map(|entry| {
                entry
                    .expect("entry")
                    .file_name()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
        names.sort();
        names
            .into_iter()
            .map(|name| {
                let content: String = fs::read_to_string(directory.join(&name)).expect("read");
                (name, Value::String(content))
            })
            .collect()
    }

    #[test]
    fn time_rotation_leaves_the_python_files() {
        let fixtures: Value = serde_json::from_str(FIXTURES).expect("valid JSON");
        let scenarios: &Vec<Value> = fixtures["scenarios"].as_array().expect("scenarios");
        for (index, scenario) in scenarios.iter().enumerate() {
            let directory = std::env::temp_dir()
                .join(format!("tempest-rotation-{}-{index}", std::process::id()));
            let _ = fs::remove_dir_all(&directory);
            fs::create_dir_all(&directory).expect("dir");
            let result: Map<String, Value> = play(scenario, &directory);
            let _ = fs::remove_dir_all(&directory);
            assert_eq!(
                Value::Object(result),
                scenario["result"],
                "{}",
                scenario["name"]
            );
        }
        assert_eq!(scenarios.len(), 10);
    }
}
