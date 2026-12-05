//! The vocabulary alerts, app error reports and settings share.
//!
//! A leaf module, as in Python: the settings read these defaults without
//! pulling the [`alerts`](crate::alerts) module.

use std::fmt;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::python::repr_str;
use crate::schemas::Loc;
use crate::schemas::input::{FromInput, InputErrors};

/// How long one fingerprint stays silenced after a delivery: 15 minutes.
pub const DEFAULT_ALERT_WINDOW_SECONDS: u64 = 900;

/// Deliveries allowed per source (API, app) across its fingerprints in one
/// window.
pub const DEFAULT_ALERT_MAX_PER_WINDOW: u64 = 20;

/// What every alert subject starts with, so a mail filter can route it.
pub const DEFAULT_ALERT_SUBJECT_PREFIX: &str = "[ALERT]";

/// How bad the client says an error is.
///
/// Ordered: [`at_least`](Self::at_least) compares by position, so `Fatal`
/// is at least `Error`. The value comes from the client and the write
/// endpoint is public, so it is a hint for triage and for alerting, never a
/// trust boundary: an attacker can send `fatal` as easily as `info`, which
/// is why every alert it drives goes through the notifier's throttle.
///
/// ```
/// use tempest_rust_sdk::core::AppErrorSeverityEnum;
///
/// assert!(AppErrorSeverityEnum::Fatal.at_least(AppErrorSeverityEnum::Error));
/// assert!(!AppErrorSeverityEnum::Warning.at_least(AppErrorSeverityEnum::Error));
/// assert_eq!(AppErrorSeverityEnum::Fatal.value(), "fatal");
/// ```
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "lowercase")]
pub enum AppErrorSeverityEnum {
    /// `info`: diagnostic; nothing failed for the user.
    Info,
    /// `warning`: degraded, the user could go on.
    Warning,
    /// `error`: an operation failed. The default.
    #[default]
    Error,
    /// `fatal`: the app crashed or became unusable.
    Fatal,
}

impl AppErrorSeverityEnum {
    /// Every member, in order.
    pub const MEMBERS: [Self; 4] = [Self::Info, Self::Warning, Self::Error, Self::Fatal];

    /// The member's value, as Python's `str()` writes it.
    #[must_use]
    pub const fn value(self) -> &'static str {
        match self {
            Self::Info => "info",
            Self::Warning => "warning",
            Self::Error => "error",
            Self::Fatal => "fatal",
        }
    }

    /// The member whose value is exactly `value`.
    #[must_use]
    pub fn from_value(value: &str) -> Option<Self> {
        Self::MEMBERS
            .into_iter()
            .find(|member| member.value() == value)
    }

    /// Whether this severity is `minimum` or worse.
    #[must_use]
    pub fn at_least(self, minimum: Self) -> bool {
        self >= minimum
    }
}

impl fmt::Display for AppErrorSeverityEnum {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.value())
    }
}

impl FromInput for AppErrorSeverityEnum {
    /// Pydantic's enum validation: the exact value, or an `enum` error
    /// listing every value.
    fn from_input(input: &Value, loc: &[Loc], errors: &mut InputErrors) -> Option<Self> {
        if let Some(member) = input.as_str().and_then(Self::from_value) {
            return Some(member);
        }
        let quoted: Vec<String> = Self::MEMBERS
            .iter()
            .map(|member| repr_str(member.value()))
            .collect();
        let (last, rest) = quoted.split_last()?;
        let expected: String = format!("{} or {last}", rest.join(", "));
        errors.push(
            loc,
            "enum",
            format!("Input should be {expected}"),
            input,
            Some(Map::from_iter([(
                "expected".to_owned(),
                Value::from(expected),
            )])),
        );
        None
    }
}

#[cfg(feature = "settings")]
impl crate::settings::SettingsField for AppErrorSeverityEnum {}
