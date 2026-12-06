//! Check severity levels and the message a check emits.

use std::fmt;

/// Severity of a system-check message, mirroring the logging levels.
///
/// A run fails when a message reaches the threshold (`Error` by default):
/// `Warning` surfaces advice without blocking startup, `Error` and
/// `Critical` block it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum CheckLevelEnum {
    /// `10`.
    Debug = 10,
    /// `20`.
    Info = 20,
    /// `30`.
    Warning = 30,
    /// `40`.
    Error = 40,
    /// `50`.
    Critical = 50,
}

impl CheckLevelEnum {
    /// The member name Python prints: `DEBUG`, `INFO`, `WARNING`, `ERROR`
    /// or `CRITICAL`.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Debug => "DEBUG",
            Self::Info => "INFO",
            Self::Warning => "WARNING",
            Self::Error => "ERROR",
            Self::Critical => "CRITICAL",
        }
    }

    /// The integer value, as the logging level of the same name.
    #[must_use]
    pub const fn value(self) -> u8 {
        self as u8
    }
}

/// The keyword arguments of Python's `debug`, `info`, `warning`, `error`
/// and `critical` builders.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CheckMessageOptions {
    /// How to fix it, shown after the message.
    pub hint: Option<String>,
    /// A stable identifier (`"security.W001"`) for allow-listing.
    pub id: Option<String>,
}

/// One finding produced by a system check.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct CheckMessage {
    /// The severity.
    pub level: CheckLevelEnum,
    /// What is wrong, or noteworthy.
    pub message: String,
    /// How to fix it, shown after the message.
    pub hint: Option<String>,
    /// A stable identifier (`"security.W001"`) for allow-listing.
    pub id: Option<String>,
}

impl CheckMessage {
    /// A message at `level`.
    #[must_use]
    pub fn new(
        level: CheckLevelEnum,
        message: impl Into<String>,
        options: CheckMessageOptions,
    ) -> Self {
        Self {
            level,
            message: message.into(),
            hint: options.hint,
            id: options.id,
        }
    }

    /// Whether this message reaches `threshold`: `level >= threshold`.
    #[must_use]
    pub fn is_serious(&self, threshold: CheckLevelEnum) -> bool {
        self.level >= threshold
    }
}

impl fmt::Display for CheckMessage {
    /// `LEVEL: (id) message`, plus a `\tHINT: ...` line when there is a
    /// hint. An empty id or hint is left out, as Python's truthiness does.
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}: ", self.level.name())?;
        if let Some(id) = self.id.as_deref().filter(|id| !id.is_empty()) {
            write!(formatter, "({id}) ")?;
        }
        formatter.write_str(&self.message)?;
        if let Some(hint) = self.hint.as_deref().filter(|hint| !hint.is_empty()) {
            write!(formatter, "\n\tHINT: {hint}")?;
        }
        Ok(())
    }
}

/// A `DEBUG` message.
#[must_use]
pub fn debug(message: impl Into<String>, options: CheckMessageOptions) -> CheckMessage {
    CheckMessage::new(CheckLevelEnum::Debug, message, options)
}

/// An `INFO` message.
#[must_use]
pub fn info(message: impl Into<String>, options: CheckMessageOptions) -> CheckMessage {
    CheckMessage::new(CheckLevelEnum::Info, message, options)
}

/// A `WARNING` message.
#[must_use]
pub fn warning(message: impl Into<String>, options: CheckMessageOptions) -> CheckMessage {
    CheckMessage::new(CheckLevelEnum::Warning, message, options)
}

/// An `ERROR` message.
#[must_use]
pub fn error(message: impl Into<String>, options: CheckMessageOptions) -> CheckMessage {
    CheckMessage::new(CheckLevelEnum::Error, message, options)
}

/// A `CRITICAL` message.
#[must_use]
pub fn critical(message: impl Into<String>, options: CheckMessageOptions) -> CheckMessage {
    CheckMessage::new(CheckLevelEnum::Critical, message, options)
}
