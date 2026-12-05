//! `LogSettings`: level, format, files and rotation.

use crate::python::{repr_str, strip};
use crate::settings::Settings;

/// Every rotation unit `LOG_ROTATE_WHEN` accepts, compared in upper case.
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
        repr_str(when),
        LOG_ROTATE_WHEN_CHOICES.join(", ")
    ))
}

/// Structured logging configuration. Each field reads the variable of the
/// same name in upper case.
#[derive(Debug, Clone, PartialEq, Eq, Settings)]
pub struct LogSettings {
    /// `LOG_LEVEL`: the root level. Default: `INFO`.
    #[settings(default = "INFO")]
    pub log_level: String,
    /// `LOG_JSON`: emit stdout logs as JSON. Default: `true`.
    #[settings(default = true)]
    pub log_json: bool,
    /// `LOG_DIR`: directory of the per-level files; empty disables file
    /// logging. Default: `logs`.
    #[settings(default = "logs")]
    pub log_dir: String,
    /// `LOG_MAX_BYTES`: size at which each file rotates; `0` turns
    /// rotation off. Default: `10_000_000`.
    #[settings(default = 10_000_000, ge = 0)]
    pub log_max_bytes: i64,
    /// `LOG_BACKUP_COUNT`: rotated files kept per level. Default: `5`.
    #[settings(default = 5, ge = 0)]
    pub log_backup_count: i64,
    /// `LOG_ROTATE_WHEN`: rotate by time instead of size (`midnight`, `H`,
    /// `D`, `W0`-`W6`, `S`, `M`, any case); empty keeps size-based
    /// rotation. Default: `""`.
    #[settings(default, validate = Self::check_rotate_when)]
    pub log_rotate_when: String,
    /// `LOG_ROTATE_INTERVAL`: units of `LOG_ROTATE_WHEN` per period.
    /// Default: `1`.
    #[settings(default = 1, ge = 1)]
    pub log_rotate_interval: i64,
    /// `LOG_REDACT`: redact e-mails, credentials and sensitive keys from
    /// every record. Default: `false`.
    #[settings(default)]
    pub log_redact: bool,
}

impl LogSettings {
    /// Refuse an unknown rotation unit at boot, not at the first log.
    fn check_rotate_when(value: String) -> Result<String, String> {
        let stripped: String = if strip(&value).len() == value.len() {
            value
        } else {
            strip(&value).to_owned()
        };
        if !stripped.is_empty() {
            validate_rotate_when(&stripped)?;
        }
        Ok(stripped)
    }
}
