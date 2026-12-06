//! Heartbeat files: Python's `tempest_fastapi_sdk.tasks.heartbeat`.
//!
//! A worker or a scheduler proves it is doing its job by rewriting a UTC
//! timestamp; a container healthcheck asks how old it is. The file format
//! is Python's (`2026-01-01T12:00:00Z` and a newline), so either SDK's
//! checker reads either SDK's file.

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

use chrono::{DateTime, NaiveDate, NaiveDateTime, TimeDelta, Utc};
use tokio::task::JoinHandle;

use super::cron::seconds_between;
use super::error::TaskQueueError;
use crate::python::{repr_float, strip};

/// Task name of the scheduler heartbeat schedule: `HEARTBEAT_TASK_NAME`.
/// Never sent: the schedule is cancelled each time it fires.
pub const HEARTBEAT_TASK_NAME: &str = "tempest:heartbeat";

/// Fixed id of the scheduler heartbeat schedule: `HEARTBEAT_SCHEDULE_ID`.
pub const HEARTBEAT_SCHEDULE_ID: &str = "tempest-heartbeat";

/// Default period between two beats, in seconds: `DEFAULT_HEARTBEAT_EVERY`.
pub const DEFAULT_HEARTBEAT_EVERY: u64 = 30;

/// How far in the future a beat may be and still read as fresh:
/// `HEARTBEAT_FUTURE_TOLERANCE_SECONDS`.
pub const HEARTBEAT_FUTURE_TOLERANCE_SECONDS: f64 = 5.0;

/// Permission bits of a written heartbeat file: `HEARTBEAT_FILE_MODE`.
pub const HEARTBEAT_FILE_MODE: u32 = 0o644;

/// The text a heartbeat at `moment` holds: ISO 8601 in UTC with `Z`.
#[must_use]
pub fn heartbeat_payload(moment: &DateTime<Utc>) -> String {
    format!("{}\n", crate::schemas::format_utc(moment))
}

/// Atomically write `now` (the current time by default) to `path`:
/// Python's `write_heartbeat`.
///
/// The text goes to a temporary file beside `path`, made readable by
/// everyone ([`HEARTBEAT_FILE_MODE`]), which then replaces `path`.
///
/// # Errors
///
/// The I/O error when the directory is missing, read-only or full.
pub fn write_heartbeat(path: &Path, now: Option<DateTime<Utc>>) -> std::io::Result<()> {
    let moment: DateTime<Utc> = now.unwrap_or_else(Utc::now);
    let directory: &Path = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let name: String = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let temporary: PathBuf =
        directory.join(format!(".{name}.{}.tmp", uuid::Uuid::new_v4().simple()));
    let written: std::io::Result<()> = (|| {
        std::fs::write(&temporary, heartbeat_payload(&moment))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(
                &temporary,
                std::fs::Permissions::from_mode(HEARTBEAT_FILE_MODE),
            )?;
        }
        std::fs::rename(&temporary, path)
    })();
    if written.is_err() {
        let _ = std::fs::remove_file(&temporary);
    }
    written
}

/// Python's `datetime.fromisoformat` for the shapes a heartbeat holds:
/// date, `T` or space, time with optional fraction, optional `Z` or
/// `±HH:MM`. A naive time is UTC.
fn parse_iso(text: &str) -> Option<DateTime<Utc>> {
    let normalized: String = text.replace('Z', "+00:00");
    if let Ok(aware) = DateTime::parse_from_str(&normalized, "%Y-%m-%dT%H:%M:%S%.f%:z")
        .or_else(|_| DateTime::parse_from_str(&normalized, "%Y-%m-%d %H:%M:%S%.f%:z"))
    {
        return Some(aware.with_timezone(&Utc));
    }
    for format in [
        "%Y-%m-%dT%H:%M:%S%.f",
        "%Y-%m-%d %H:%M:%S%.f",
        "%Y-%m-%dT%H:%M",
        "%Y-%m-%d %H:%M",
    ] {
        if let Ok(naive) = NaiveDateTime::parse_from_str(&normalized, format) {
            return Some(naive.and_utc());
        }
    }
    NaiveDate::parse_from_str(&normalized, "%Y-%m-%d")
        .ok()
        .and_then(|date| date.and_hms_opt(0, 0, 0))
        .map(|naive| naive.and_utc())
}

/// The instant a heartbeat file holds: Python's `read_heartbeat`. `None`
/// when the file is missing, unreadable or holds no timestamp.
#[must_use]
pub fn read_heartbeat(path: &Path) -> Option<DateTime<Utc>> {
    let raw: String = std::fs::read_to_string(path).ok()?;
    parse_iso(strip(&raw))
}

/// Seconds since the heartbeat in `path` was written, from the timestamp
/// inside it (negative when from the future): Python's `heartbeat_age`.
#[must_use]
pub fn heartbeat_age(path: &Path, now: Option<DateTime<Utc>>) -> Option<f64> {
    let moment: DateTime<Utc> = read_heartbeat(path)?;
    Some(seconds_between(&moment, &now.unwrap_or_else(Utc::now)))
}

/// Refuse a `max_age` no heartbeat can be judged against: Python's
/// `validate_max_age`.
///
/// # Errors
///
/// [`TaskQueueError::Value`] when `max_age` is not finite or not positive.
pub fn validate_max_age(max_age: f64) -> Result<f64, TaskQueueError> {
    if !max_age.is_finite() || max_age <= 0.0 {
        return Err(TaskQueueError::value(format!(
            "max_age must be a finite number of seconds above 0, got {}",
            repr_float(max_age)
        )));
    }
    Ok(max_age)
}

/// Whether the heartbeat in `path` is at most `max_age` seconds old and no
/// more than [`HEARTBEAT_FUTURE_TOLERANCE_SECONDS`] ahead: Python's
/// `is_heartbeat_fresh`.
///
/// # Errors
///
/// As [`validate_max_age`].
pub fn is_heartbeat_fresh(
    path: &Path,
    max_age: f64,
    now: Option<DateTime<Utc>>,
) -> Result<bool, TaskQueueError> {
    validate_max_age(max_age)?;
    Ok(heartbeat_age(path, now)
        .is_some_and(|age| (-HEARTBEAT_FUTURE_TOLERANCE_SECONDS..=max_age).contains(&age)))
}

/// Writes a heartbeat file without ever failing the caller: Python's
/// `HeartbeatWriter`. The first failure is logged, the next ones are not
/// until a write succeeds again.
#[derive(Debug)]
pub struct HeartbeatWriter {
    path: PathBuf,
    failing: Mutex<bool>,
}

impl HeartbeatWriter {
    /// A writer of `path`.
    #[must_use]
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self {
            path: path.into(),
            failing: Mutex::new(false),
        }
    }

    /// The heartbeat file.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Write the current time; whether it worked.
    pub fn write(&self) -> bool {
        let written: std::io::Result<()> = write_heartbeat(&self.path, None);
        let mut failing = self
            .failing
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match written {
            Ok(()) => {
                *failing = false;
                true
            }
            Err(error) => {
                if !*failing {
                    tracing::warn!(
                        "Cannot write heartbeat file {}: {error}. The healthcheck that reads it \
                         will report this process as unhealthy; further failures are not logged \
                         until a write succeeds.",
                        self.path.display()
                    );
                }
                *failing = true;
                false
            }
        }
    }
}

/// Rewrites a heartbeat file every period from inside one process:
/// Python's `HeartbeatLoop`, the worker heartbeat.
#[derive(Debug)]
pub struct HeartbeatLoop {
    writer: std::sync::Arc<HeartbeatWriter>,
    every: Duration,
    task: Mutex<Option<JoinHandle<()>>>,
}

impl HeartbeatLoop {
    /// A loop writing through `writer` every `every`.
    #[must_use]
    pub fn new(writer: HeartbeatWriter, every: Duration) -> Self {
        Self {
            writer: std::sync::Arc::new(writer),
            every,
            task: Mutex::new(None),
        }
    }

    /// Start writing on the running runtime (idempotent).
    pub fn start(&self) {
        let mut task = self
            .task
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if task.as_ref().is_some_and(|running| !running.is_finished()) {
            return;
        }
        let writer = std::sync::Arc::clone(&self.writer);
        let every: Duration = self.every;
        *task = Some(tokio::spawn(async move {
            loop {
                writer.write();
                tokio::time::sleep(every).await;
            }
        }));
    }

    /// Stop writing.
    pub fn stop(&self) {
        if let Some(task) = self
            .task
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
        {
            task.abort();
        }
    }
}

impl Drop for HeartbeatLoop {
    fn drop(&mut self) {
        self.stop();
    }
}

/// `every` as whole seconds of at least one, as `enable_heartbeat` demands.
pub(crate) fn heartbeat_every(every: TimeDelta) -> Result<Duration, TaskQueueError> {
    let micros: i64 = every.num_microseconds().unwrap_or(i64::MAX);
    if micros < 1_000_000 || micros % 1_000_000 != 0 {
        #[expect(clippy::cast_precision_loss, reason = "only formats the refused value")]
        let seconds: f64 = micros as f64 / 1_000_000.0;
        return Err(TaskQueueError::value(format!(
            "enable_heartbeat(every=...) must be a whole number of seconds of at least 1, got {}s",
            general(seconds)
        )));
    }
    Ok(Duration::from_secs(
        u64::try_from(micros / 1_000_000).unwrap_or(u64::MAX),
    ))
}

/// Python's `f"{x:g}"` for the small values a refused period has.
fn general(value: f64) -> String {
    let fixed: String = format!("{value:.6}");
    fixed.trim_end_matches('0').trim_end_matches('.').to_owned()
}
