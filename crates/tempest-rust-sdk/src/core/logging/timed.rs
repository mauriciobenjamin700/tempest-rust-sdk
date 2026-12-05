//! Time-based rotation: CPython's `TimedRotatingFileHandler` with
//! `utc=True`, the way `configure_logging` builds it.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use chrono::{DateTime, Datelike, Timelike, Utc};
use fancy_regex::Regex;

/// Every rotation unit `rotate_when` accepts, compared in upper case.
///
/// Ported from `tempest_fastapi_sdk.core.logging.LOG_ROTATE_WHEN_CHOICES`,
/// the branches of CPython's `TimedRotatingFileHandler`: `W0` is Monday.
pub const LOG_ROTATE_WHEN_CHOICES: [&str; 12] = [
    "D", "H", "M", "MIDNIGHT", "S", "W0", "W1", "W2", "W3", "W4", "W5", "W6",
];

/// Check a time-rotation unit before any handler is built: the Python
/// `validate_rotate_when`.
///
/// # Errors
///
/// The Python `ValueError` message, listing the accepted values, when
/// `when` is not one of [`LOG_ROTATE_WHEN_CHOICES`] in any case.
pub fn validate_rotate_when(when: &str) -> Result<&str, String> {
    if LOG_ROTATE_WHEN_CHOICES.contains(&when.to_uppercase().as_str()) {
        return Ok(when);
    }
    Err(format!(
        "invalid log rotation when={}; expected one of {} (case-insensitive, W0 is Monday)",
        crate::python::repr_str(when),
        LOG_ROTATE_WHEN_CHOICES.join(", ")
    ))
}

const DAY: i64 = 86_400;

/// The wall clock in whole Unix seconds, `int(time.time())`.
pub(super) type Clock = Arc<dyn Fn() -> i64 + Send + Sync>;

/// The system clock.
pub(super) fn system_clock() -> Clock {
    Arc::new(|| {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |elapsed| {
                i64::try_from(elapsed.as_secs()).unwrap_or(i64::MAX)
            })
    })
}

/// The schedule of one file.
pub(super) struct TimedRotation {
    when: String,
    interval: i64,
    day_of_week: i64,
    suffix: &'static str,
    extension: Regex,
    rollover_at: i64,
    clock: Clock,
}

impl TimedRotation {
    /// The schedule of `path`, which already exists: the first rollover is
    /// computed from its modification time, as CPython does.
    pub(super) fn new(when: &str, units: u32, path: &Path, clock: Clock) -> io::Result<Self> {
        let when: String = when.to_uppercase();
        let (seconds, suffix, pattern): (i64, &'static str, &str) = match when.as_str() {
            "S" => (
                1,
                "%Y-%m-%d_%H-%M-%S",
                r"(?<!\d)\d{4}-\d{2}-\d{2}_\d{2}-\d{2}-\d{2}(?!\d)",
            ),
            "M" => (
                60,
                "%Y-%m-%d_%H-%M",
                r"(?<!\d)\d{4}-\d{2}-\d{2}_\d{2}-\d{2}(?!\d)",
            ),
            "H" => (3600, "%Y-%m-%d_%H", r"(?<!\d)\d{4}-\d{2}-\d{2}_\d{2}(?!\d)"),
            "D" | "MIDNIGHT" => (DAY, "%Y-%m-%d", r"(?<!\d)\d{4}-\d{2}-\d{2}(?!\d)"),
            weekly if weekly.len() == 2 && weekly.starts_with('W') => {
                (7 * DAY, "%Y-%m-%d", r"(?<!\d)\d{4}-\d{2}-\d{2}(?!\d)")
            }
            other => {
                return Err(io::Error::other(
                    validate_rotate_when(other).err().unwrap_or_default(),
                ));
            }
        };
        let day_of_week: i64 = when
            .strip_prefix('W')
            .and_then(|day| day.parse().ok())
            .unwrap_or(0);
        let extension: Regex = Regex::new(&format!(r"\A(?:{})\z", pattern.replace(r"\d", "[0-9]")))
            .map_err(|error| io::Error::other(error.to_string()))?;
        let modified: i64 = fs::metadata(path)?
            .modified()?
            .duration_since(UNIX_EPOCH)
            .map_or(0, |elapsed| {
                i64::try_from(elapsed.as_secs()).unwrap_or(i64::MAX)
            });
        let mut rotation: Self = Self {
            when,
            interval: seconds * i64::from(units),
            day_of_week,
            suffix,
            extension,
            rollover_at: 0,
            clock,
        };
        rotation.rollover_at = rotation.compute_rollover(modified);
        Ok(rotation)
    }

    /// CPython's `computeRollover` in UTC, without `atTime`: the time left
    /// until midnight is never zero, so its `r <= 0` branch is gone.
    fn compute_rollover(&self, current: i64) -> i64 {
        let mut result: i64 = current + self.interval;
        if self.when == "MIDNIGHT" || self.when.starts_with('W') {
            let moment: DateTime<Utc> = DateTime::from_timestamp(current, 0).unwrap_or_default();
            let current_day: i64 = i64::from(moment.weekday().num_days_from_monday());
            result = current + DAY - i64::from(moment.num_seconds_from_midnight());
            if self.when.starts_with('W') {
                if current_day != self.day_of_week {
                    let days_to_wait: i64 = if current_day < self.day_of_week {
                        self.day_of_week - current_day
                    } else {
                        6 - current_day + self.day_of_week + 1
                    };
                    result += days_to_wait * DAY;
                }
                result += self.interval - DAY * 7;
            } else {
                result += self.interval - DAY;
            }
        }
        result
    }

    /// The clock's current second.
    pub(super) fn now(&self) -> i64 {
        (self.clock)()
    }

    /// CPython's `shouldRollover`: due, unless the path is not a regular
    /// file, in which case the schedule moves on.
    pub(super) fn should_rollover(&mut self, path: &Path) -> bool {
        let now: i64 = self.now();
        if now < self.rollover_at {
            return false;
        }
        if path.exists() && !path.is_file() {
            self.rollover_at = self.compute_rollover(now);
            return false;
        }
        true
    }

    /// The name the live file takes: the start of the interval that ends.
    pub(super) fn destination(&self, path: &Path) -> PathBuf {
        let start: DateTime<Utc> =
            DateTime::from_timestamp(self.rollover_at - self.interval, 0).unwrap_or_default();
        let mut name: std::ffi::OsString = path.as_os_str().to_owned();
        name.push(format!(".{}", start.format(self.suffix)));
        PathBuf::from(name)
    }

    /// CPython's `getFilesToDelete`: the oldest rotated files past
    /// `backup_count`, recognised by the exact suffix.
    pub(super) fn files_to_delete(
        &self,
        path: &Path,
        backup_count: u32,
    ) -> io::Result<Vec<PathBuf>> {
        let directory: &Path = path.parent().unwrap_or_else(|| Path::new("."));
        let prefix: String = format!(
            "{}.",
            path.file_name()
                .map(|name| name.to_string_lossy())
                .unwrap_or_default()
        );
        let mut found: Vec<PathBuf> = Vec::new();
        for entry in fs::read_dir(directory)? {
            let name: String = entry?.file_name().to_string_lossy().into_owned();
            if let Some(suffix) = name.strip_prefix(&prefix)
                && self.extension.is_match(suffix).unwrap_or(false)
            {
                found.push(directory.join(&name));
            }
        }
        let keep: usize = usize::try_from(backup_count).unwrap_or(usize::MAX);
        if found.len() < keep {
            return Ok(Vec::new());
        }
        found.sort();
        found.truncate(found.len() - keep);
        Ok(found)
    }

    /// Schedule the next rollover after one done at `current`.
    pub(super) fn reschedule(&mut self, current: i64) {
        self.rollover_at = self.compute_rollover(current);
    }
}
