//! Structured JSON logging with request-id correlation, on `tracing`.
//!
//! [`JsonFormatter`] renders a [`LogRecord`] as the single JSON line the
//! Python `JSONFormatter` writes: the same keys, in the same order, with
//! the same timestamp and the same separators. [`JsonFormatter::layer`]
//! turns it into a `tracing_subscriber` layer, and
//! [`configure_logging`] installs the whole setup the Python function
//! installs: stdout, one file per level, `500.log` and size rotation.

mod files;
mod reader;
mod setup;
mod timed;

use std::fmt::{self, Debug};
use std::io::Write;

use chrono::{DateTime, TimeZone, Utc};
use serde_json::{Map, Number, Value};
use tracing::field::{Field, Visit};
use tracing::{Event, Level, Subscriber};
use tracing_subscriber::fmt::MakeWriter;
use tracing_subscriber::layer::{Context, Layer};

#[cfg(feature = "api")]
pub(crate) use reader::require_log_dir;
pub use reader::{
    ClearLogFilesError, DEFAULT_MAX_RECORDS_PER_FILE, LogDirUnsetError, LogReadResult, LogSource,
    ReadLogEntriesOptions, RenderMarkdownOptions, clear_log_files, is_log_dir_unset,
    read_log_entries, render_entries_json, render_entries_markdown, resolve_log_files,
    rotated_log_files,
};
pub use setup::{
    DEFAULT_LOG_BACKUP_COUNT, DEFAULT_LOG_MAX_BYTES, HTTP_500_LOG_FILE, HTTP_500_MARKER,
    LoggingConfigError, LoggingOptions, configure_logging, configure_root_once,
    reinitialize_logging,
};
pub use timed::{LOG_ROTATE_WHEN_CHOICES, validate_rotate_when};

use super::context::get_request_id;
use super::redaction::RedactionPolicy;
use crate::python;

/// The severity of a [`LogRecord`], with Python's level names.
///
/// `tracing` has no `CRITICAL` and Python has no `TRACE`; both exist here
/// so a record from either side keeps its level. A `tracing` event maps
/// `WARN` to [`Warning`](Self::Warning) and never produces
/// [`Critical`](Self::Critical).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum LogLevel {
    /// `TRACE`, below Python's lowest level.
    Trace,
    /// `DEBUG`.
    Debug,
    /// `INFO`.
    Info,
    /// `WARNING`.
    Warning,
    /// `ERROR`.
    Error,
    /// `CRITICAL`.
    Critical,
}

impl LogLevel {
    /// The level name written to the `level` key.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Trace => "TRACE",
            Self::Debug => "DEBUG",
            Self::Info => "INFO",
            Self::Warning => "WARNING",
            Self::Error => "ERROR",
            Self::Critical => "CRITICAL",
        }
    }
}

impl From<Level> for LogLevel {
    fn from(level: Level) -> Self {
        match level {
            Level::TRACE => Self::Trace,
            Level::DEBUG => Self::Debug,
            Level::INFO => Self::Info,
            Level::WARN => Self::Warning,
            Level::ERROR => Self::Error,
        }
    }
}

/// One log event, the Rust side of Python's `logging.LogRecord`.
///
/// `fields` are the `extra=` of the Python call: each becomes a top-level
/// key of the JSON line. A `tracing` event fills them from its fields.
#[derive(Debug, Clone, PartialEq)]
pub struct LogRecord {
    /// When the event happened.
    pub created: DateTime<Utc>,
    /// The severity.
    pub level: LogLevel,
    /// The logger name: the `tracing` target of an event.
    pub logger: String,
    /// The rendered message.
    pub message: String,
    /// Every other field, in the order it was recorded.
    pub fields: Map<String, Value>,
}

/// The `LogRecord` attribute names Python's formatter never copies as an
/// extra key.
///
/// Ported from `tempest_fastapi_sdk`'s `_RESERVED_LOG_FIELDS`.
const RESERVED_LOG_FIELDS: &[&str] = &[
    "args",
    "created",
    "exc_info",
    "exc_text",
    "filename",
    "funcName",
    "levelname",
    "levelno",
    "lineno",
    "message",
    "module",
    "msecs",
    "msg",
    "name",
    "pathname",
    "process",
    "processName",
    "relativeCreated",
    "stack_info",
    "taskName",
    "thread",
    "threadName",
];

fn is_extra_key(key: &str) -> bool {
    !key.starts_with('_') && !RESERVED_LOG_FIELDS.contains(&key)
}

/// Python's `datetime.fromtimestamp(created, tz=UTC).isoformat()` with the
/// `+00:00` written as `Z`.
///
/// Microseconds, rounded half to even like Python rounds a float timestamp,
/// and omitted entirely when they are zero, as `isoformat()` does.
#[must_use]
pub fn format_timestamp(created: DateTime<Utc>) -> String {
    let mut seconds: i64 = created.timestamp();
    let nanos: u32 = created.timestamp_subsec_nanos();
    let mut micros: u32 = nanos / 1000;
    let rest: u32 = nanos % 1000;
    if rest > 500 || (rest == 500 && micros % 2 == 1) {
        micros += 1;
    }
    if micros == 1_000_000 {
        seconds += 1;
        micros = 0;
    }
    let whole: DateTime<Utc> = Utc.timestamp_opt(seconds, 0).single().unwrap_or(created);
    let base: String = whole.format("%Y-%m-%dT%H:%M:%S").to_string();
    if micros == 0 {
        format!("{base}Z")
    } else {
        format!("{base}.{micros:06}Z")
    }
}

/// Render every record as a single-line JSON object.
///
/// The keys are `timestamp`, `level`, `logger` and `message`, then
/// `request_id` when [`get_request_id`](crate::core::get_request_id) has
/// one, then, with the `otel` feature, `trace_id` (32 hex chars) and
/// `span_id` (16) when a valid, recording OpenTelemetry span is current,
/// then every field of the record. A field whose name is already a
/// key replaces that key's value **in place**, as Python's dict assignment
/// does; a field starting with `_` or named like a Python `LogRecord`
/// attribute is skipped.
///
/// The line is Python's `json.dumps(payload, ensure_ascii=False)`: `", "`
/// and `": "` as separators, non-ASCII kept as is, floats as Python's
/// `repr`.
///
/// ```
/// use chrono::{TimeZone, Utc};
/// use serde_json::{Map, Value};
/// use tempest_rust_sdk::core::{JsonFormatter, LogLevel, LogRecord};
///
/// let mut fields: Map<String, Value> = Map::new();
/// fields.insert("order_id".to_owned(), Value::from(7));
/// let record: LogRecord = LogRecord {
///     created: Utc.timestamp_opt(1_700_000_000, 500_000_000).unwrap(),
///     level: LogLevel::Info,
///     logger: "svc.orders".to_owned(),
///     message: "created".to_owned(),
///     fields,
/// };
/// assert_eq!(
///     JsonFormatter::default().format(&record),
///     r#"{"timestamp": "2023-11-14T22:13:20.500000Z", "level": "INFO", "logger": "svc.orders", "message": "created", "order_id": 7}"#,
/// );
/// ```
#[derive(Debug, Clone, Default)]
pub struct JsonFormatter {
    redaction: Option<RedactionFilter>,
}

impl JsonFormatter {
    /// A formatter that runs `filter` over each event before rendering it,
    /// when used as a [`layer`](Self::layer).
    #[must_use]
    pub fn with_redaction(filter: RedactionFilter) -> Self {
        Self {
            redaction: Some(filter),
        }
    }

    /// Serialize `record` to one JSON line, without the newline.
    #[must_use]
    pub fn format(&self, record: &LogRecord) -> String {
        let mut payload: Map<String, Value> = Map::new();
        payload.insert(
            "timestamp".to_owned(),
            Value::String(format_timestamp(record.created)),
        );
        payload.insert(
            "level".to_owned(),
            Value::String(record.level.name().to_owned()),
        );
        payload.insert("logger".to_owned(), Value::String(record.logger.clone()));
        payload.insert("message".to_owned(), Value::String(record.message.clone()));
        if let Some(request_id) = get_request_id() {
            payload.insert("request_id".to_owned(), Value::String(request_id));
        }
        #[cfg(feature = "otel")]
        if let Some((trace_id, span_id)) = super::otel::active_trace_ids() {
            payload.insert("trace_id".to_owned(), Value::String(trace_id));
            payload.insert("span_id".to_owned(), Value::String(span_id));
        }
        for (key, value) in &record.fields {
            if is_extra_key(key) {
                payload.insert(key.clone(), value.clone());
            }
        }
        python::dumps(&Value::Object(payload))
    }

    /// A `tracing_subscriber` layer that writes each event as a line to
    /// `make_writer`.
    ///
    /// ```
    /// use tracing_subscriber::Registry;
    /// use tracing_subscriber::layer::SubscriberExt;
    /// use tempest_rust_sdk::core::JsonFormatter;
    ///
    /// let subscriber = Registry::default().with(JsonFormatter::default().layer(std::io::stdout));
    /// tracing::subscriber::with_default(subscriber, || {
    ///     tracing::info!(order_id = 7, "created");
    /// });
    /// ```
    pub fn layer<W>(self, make_writer: W) -> JsonFormatterLayer<W>
    where
        W: for<'writer> MakeWriter<'writer> + 'static,
    {
        JsonFormatterLayer {
            formatter: self,
            make_writer,
        }
    }
}

/// The layer [`JsonFormatter::layer`] builds.
pub struct JsonFormatterLayer<W> {
    formatter: JsonFormatter,
    make_writer: W,
}

impl<W> Debug for JsonFormatterLayer<W> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("JsonFormatterLayer")
            .field("formatter", &self.formatter)
            .finish_non_exhaustive()
    }
}

impl<S, W> Layer<S> for JsonFormatterLayer<W>
where
    S: Subscriber,
    W: for<'writer> MakeWriter<'writer> + 'static,
{
    fn on_event(&self, event: &Event<'_>, _context: Context<'_, S>) {
        let mut record: LogRecord = record_from_event(event);
        if let Some(filter) = &self.formatter.redaction {
            filter.filter(&mut record);
        }
        let mut line: String = self.formatter.format(&record);
        line.push('\n');
        let _ = self.make_writer.make_writer().write_all(line.as_bytes());
    }
}

/// Build the [`LogRecord`] of a `tracing` event, stamped now.
pub(crate) fn record_from_event(event: &Event<'_>) -> LogRecord {
    let mut visitor: FieldCollector = FieldCollector {
        message: String::new(),
        fields: Map::new(),
    };
    event.record(&mut visitor);
    LogRecord {
        created: Utc::now(),
        level: LogLevel::from(*event.metadata().level()),
        logger: event.metadata().target().to_owned(),
        message: visitor.message,
        fields: visitor.fields,
    }
}

/// Suffix of a `tracing` field that carries a JSON document.
///
/// `tracing` fields are scalars, while Python's `extra=` takes any object.
/// A string field named `<key>_json` holding valid JSON is written as the
/// nested value under `<key>`: `layers_json = r#"{"service_ms": 1.5}"#`
/// renders as `"layers": {"service_ms": 1.5}`. Invalid JSON is kept as the
/// string, under the full field name.
pub const JSON_FIELD_SUFFIX: &str = "_json";

struct FieldCollector {
    message: String,
    fields: Map<String, Value>,
}

impl FieldCollector {
    fn put(&mut self, field: &Field, value: Value) {
        if field.name() == "message" {
            self.message = match value {
                Value::String(text) => text,
                other => python::str_value(&other),
            };
        } else if let Some(key) = field.name().strip_suffix(JSON_FIELD_SUFFIX)
            && let Value::String(document) = &value
            && let Ok(parsed) = serde_json::from_str::<Value>(document)
        {
            self.fields.insert(key.to_owned(), parsed);
        } else {
            self.fields.insert(field.name().to_owned(), value);
        }
    }
}

impl Visit for FieldCollector {
    fn record_f64(&mut self, field: &Field, value: f64) {
        let number: Value = Number::from_f64(value)
            .map_or_else(|| Value::String(python::repr_float(value)), Value::Number);
        self.put(field, number);
    }

    fn record_i64(&mut self, field: &Field, value: i64) {
        self.put(field, Value::from(value));
    }

    fn record_u64(&mut self, field: &Field, value: u64) {
        self.put(field, Value::from(value));
    }

    fn record_i128(&mut self, field: &Field, value: i128) {
        let number: Value =
            i64::try_from(value).map_or_else(|_| Value::String(value.to_string()), Value::from);
        self.put(field, number);
    }

    fn record_u128(&mut self, field: &Field, value: u128) {
        let number: Value =
            u64::try_from(value).map_or_else(|_| Value::String(value.to_string()), Value::from);
        self.put(field, number);
    }

    fn record_bool(&mut self, field: &Field, value: bool) {
        self.put(field, Value::Bool(value));
    }

    fn record_str(&mut self, field: &Field, value: &str) {
        self.put(field, Value::String(value.to_owned()));
    }

    fn record_error(&mut self, field: &Field, value: &(dyn std::error::Error + 'static)) {
        self.put(field, Value::String(value.to_string()));
    }

    fn record_debug(&mut self, field: &Field, value: &dyn Debug) {
        self.put(field, Value::String(format!("{value:?}")));
    }
}

/// Redact a [`LogRecord`] in place before any formatter renders it.
///
/// What it rewrites:
///
/// - the message, through [`RedactionPolicy::redact_text`];
/// - every field: a sensitive key is replaced whole, any other value goes
///   through [`RedactionPolicy::redact_value`].
///
/// [`configure_logging`] runs it once per event for every output when
/// [`LoggingOptions::redact`] is set. The filter never drops a record.
///
/// ```
/// use chrono::Utc;
/// use serde_json::{Map, Value, json};
/// use tempest_rust_sdk::core::{LogLevel, LogRecord, RedactionFilter};
///
/// let mut fields: Map<String, Value> = Map::new();
/// fields.insert("password".to_owned(), json!("hunter2"));
/// let mut record: LogRecord = LogRecord {
///     created: Utc::now(),
///     level: LogLevel::Info,
///     logger: "svc".to_owned(),
///     message: "login a@b.com".to_owned(),
///     fields,
/// };
/// RedactionFilter::default().filter(&mut record);
/// assert_eq!(record.message, "login [REDACTED]");
/// assert_eq!(record.fields["password"], json!("[REDACTED]"));
/// ```
#[derive(Debug, Clone, Default)]
pub struct RedactionFilter {
    /// What to redact.
    pub policy: RedactionPolicy,
}

impl RedactionFilter {
    /// A filter applying `policy`.
    #[must_use]
    pub const fn new(policy: RedactionPolicy) -> Self {
        Self { policy }
    }

    /// Redact `record` in place. Always returns `true`: redaction never
    /// suppresses a record.
    pub fn filter(&self, record: &mut LogRecord) -> bool {
        record.message = self.policy.redact_text(&record.message);
        for (key, value) in &mut record.fields {
            if !is_extra_key(key) {
                continue;
            }
            *value = if self.policy.is_sensitive_key(key) {
                Value::String(self.policy.replacement().to_owned())
            } else {
                self.policy.redact_value(value)
            };
        }
        true
    }
}
