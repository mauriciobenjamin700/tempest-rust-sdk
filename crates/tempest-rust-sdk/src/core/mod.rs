//! Cross-cutting primitives: the request id in context, JSON logging,
//! redaction, per-layer timing, the shapes of pluggable async backends, the
//! alert vocabulary and the Sentry `before_send`.
//!
//! Always compiled, as the Python `core` package is always installed.
//!
//! ```
//! use tempest_rust_sdk::core::{RedactionPolicy, redact_capability_url, RedactCapabilityUrlOptions};
//!
//! let policy: RedactionPolicy = RedactionPolicy::default();
//! assert_eq!(policy.redact_text("token=abc"), "token=[REDACTED]");
//! assert_eq!(
//!     redact_capability_url("/activate/abc", &RedactCapabilityUrlOptions::default()),
//!     "/activate/[REDACTED]",
//! );
//! ```

mod alerting;
mod backend;
mod context;
mod logging;
#[cfg(feature = "otel")]
pub(crate) mod otel;
mod redaction;
mod sentry;
pub(crate) mod timing;

pub use alerting::{
    AppErrorSeverityEnum, DEFAULT_ALERT_MAX_PER_WINDOW, DEFAULT_ALERT_SUBJECT_PREFIX,
    DEFAULT_ALERT_WINDOW_SECONDS,
};
pub(crate) use backend::monotonic_clock;
#[cfg(any(feature = "api", feature = "http", feature = "geo"))]
pub(crate) use backend::unix_clock;
pub use backend::{
    BoxError, BoxFuture, Clock, UtcClock, UuidFactory, monotonic, unix_time, utc_clock,
};
pub use context::{get_request_id, with_request_id};
#[cfg(feature = "api")]
pub(crate) use logging::require_log_dir;
pub use logging::{
    ClearLogFilesError, DEFAULT_MAX_RECORDS_PER_FILE, LogDirUnsetError, LogReadResult, LogSource,
    ReadLogEntriesOptions, RenderMarkdownOptions, clear_log_files, is_log_dir_unset,
    read_log_entries, render_entries_json, render_entries_markdown, resolve_log_files,
    rotated_log_files,
};
pub use logging::{
    DEFAULT_LOG_BACKUP_COUNT, DEFAULT_LOG_MAX_BYTES, HTTP_500_LOG_FILE, HTTP_500_MARKER,
    JSON_FIELD_SUFFIX, JsonFormatter, JsonFormatterLayer, LOG_ROTATE_WHEN_CHOICES, LogLevel,
    LogRecord, LoggingConfigError, LoggingOptions, RedactionFilter, configure_logging,
    configure_root_once, format_timestamp, reinitialize_logging, validate_rotate_when,
};
pub use redaction::{
    BEARER_PATTERN, CAPABILITY_PATH_PATTERN, CAPABILITY_PATH_SEGMENTS, CAPABILITY_QUERY_PATTERN,
    DEFAULT_REDACT_KEYS, DEFAULT_REDACT_PATTERNS, EMAIL_PATTERN, JWT_PATTERN, REDACTED,
    RedactCapabilityUrlOptions, RedactionPolicy, RedactionPolicyOptions, SECRET_KEY_PATTERN,
    redact_capability_url,
};
pub use sentry::{SENTRY_FILTERED, SENTRY_META_KEY, SentryBeforeSend, make_sentry_before_send};

pub use timing::{
    DEFAULT_TIMING_LOGGER, Timed, TimingConfigError, get_layer_timings, record_layer_timing,
    with_layer_timings,
};

pub use fancy_regex;
