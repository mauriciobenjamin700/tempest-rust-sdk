//! `configure_logging`: the process-wide logging setup.

use std::fmt;
use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError, RwLock};

use chrono::Local;
use serde_json::Map;
use tracing::subscriber::Interest;
use tracing::{Event, Metadata, Subscriber};
use tracing_subscriber::Registry;
use tracing_subscriber::layer::{Context, Layer, SubscriberExt};

use super::files::LevelFiles;
use super::{JsonFormatter, LogLevel, LogRecord, RedactionFilter, record_from_event};
use crate::core::redaction::RedactionPolicy;
use crate::python;

/// The field the 500 catch-all handler sets so grave failures are routed
/// to a dedicated `500.log` file.
pub const HTTP_500_MARKER: &str = "http_500";

/// The file that receives only records carrying [`HTTP_500_MARKER`].
pub const HTTP_500_LOG_FILE: &str = "500.log";

/// Size at which each log file rotates, about 10 MB.
///
/// Rotation is on by default because the alternative is an outage: the
/// per-level files never stop growing, and on a service that logs a line
/// per request `info.log` fills the host's disk. `0` opts out.
pub const DEFAULT_LOG_MAX_BYTES: u64 = 10_000_000;

/// Rotated files kept per level: roughly 60 MB per level at the default
/// size.
pub const DEFAULT_LOG_BACKUP_COUNT: u32 = 5;

/// The keyword arguments of [`configure_logging`], with the Python
/// defaults.
#[derive(Debug, Clone)]
pub struct LoggingOptions {
    /// The minimum level to emit. Defaults to [`LogLevel::Info`].
    pub level: LogLevel,
    /// JSON on stdout when `true` (default); the human-readable
    /// `"<time> <LEVEL> <logger> <message>"` line otherwise. Files are
    /// always JSON.
    pub json_output: bool,
    /// The logger to configure: events whose `tracing` target is this name
    /// or below it (`name.child`, `name::child`). `None` (default)
    /// configures the root, which receives every event no more specific
    /// configuration claims.
    pub logger_name: Option<String>,
    /// Directory for the per-level files and `500.log`. Defaults to
    /// `logs`. `None` or an empty path disables file logging.
    pub log_dir: Option<PathBuf>,
    /// Write to stdout. Defaults to `true`.
    pub stdout: bool,
    /// Write the per-level files under `log_dir`. Defaults to `true`.
    pub file_output: bool,
    /// Size at which each file rotates; `0` turns rotation off. Ignored
    /// when [`rotate_when`](Self::rotate_when) is set.
    pub max_bytes: u64,
    /// Rotated files kept per level.
    pub backup_count: u32,
    /// Rotate by time instead of size: one of
    /// [`LOG_ROTATE_WHEN_CHOICES`](super::LOG_ROTATE_WHEN_CHOICES), in any
    /// case (`S`, `M`, `H`, `D`, `MIDNIGHT`, `W0`–`W6`), always in UTC as
    /// in Python. Rotated files are named after the start of the interval
    /// (`info.log.2026-12-05`). `None` (default) rotates by size.
    pub rotate_when: Option<String>,
    /// Units of `rotate_when` between rotations. Default `1`.
    pub rotate_interval: u32,
    /// Redact every event with this policy before any output sees it.
    /// `None` (default) leaves events untouched; Python's `redact=True` is
    /// `Some(RedactionPolicy::default())`.
    pub redact: Option<RedactionPolicy>,
}

impl Default for LoggingOptions {
    fn default() -> Self {
        Self {
            level: LogLevel::Info,
            json_output: true,
            logger_name: None,
            log_dir: Some(PathBuf::from("logs")),
            stdout: true,
            file_output: true,
            max_bytes: DEFAULT_LOG_MAX_BYTES,
            backup_count: DEFAULT_LOG_BACKUP_COUNT,
            rotate_when: None,
            rotate_interval: 1,
            redact: None,
        }
    }
}

/// Why [`configure_logging`] or [`configure_root_once`] refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LoggingConfigError {
    /// `stdout` and `file_output` were both off, which would silence every
    /// output. Python's `ValueError`.
    Silenced,
    /// [`configure_root_once`] got a `logger_name`. Python's `TypeError`.
    NamedLogger,
    /// Another global `tracing` subscriber was installed before the first
    /// call, so this setup cannot receive events.
    SubscriberAlreadySet,
    /// `rotate_when` is not a rotation unit; the Python `ValueError` of
    /// [`validate_rotate_when`](super::validate_rotate_when).
    InvalidRotateWhen(String),
}

impl fmt::Display for LoggingConfigError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Self::InvalidRotateWhen(message) = self {
            return formatter.write_str(message);
        }
        formatter.write_str(match self {
            Self::Silenced => {
                "configure_logging: stdout=false and file_output=false would silence every handler. Pick at least one."
            }
            Self::NamedLogger => {
                "configure_root_once() configures the root logger; pass logger_name to configure_logging() instead"
            }
            Self::SubscriberAlreadySet | Self::InvalidRotateWhen(_) => {
                "configure_logging: another global tracing subscriber is already installed"
            }
        })
    }
}

impl std::error::Error for LoggingConfigError {}

struct Sink {
    level: LogLevel,
    json_output: bool,
    stdout: bool,
    files: Option<Mutex<LevelFiles>>,
    redaction: Option<RedactionFilter>,
}

impl Sink {
    fn emit(&self, mut record: LogRecord) {
        if record.level < self.level {
            return;
        }
        if let Some(filter) = &self.redaction {
            filter.filter(&mut record);
        }
        let line: String = JsonFormatter::default().format(&record);
        if self.stdout {
            let text: String = if self.json_output {
                line.clone()
            } else {
                format!(
                    "{} {} {} {}",
                    record
                        .created
                        .with_timezone(&Local)
                        .format("%Y-%m-%dT%H:%M:%S"),
                    record.level.name(),
                    record.logger,
                    record.message
                )
            };
            let mut stdout: std::io::StdoutLock<'_> = std::io::stdout().lock();
            let _ = writeln!(stdout, "{text}");
            let _ = stdout.flush();
        }
        if let Some(files) = &self.files {
            files
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .write(&record, &line);
        }
    }
}

type Sinks = Vec<(Option<String>, Arc<Sink>)>;

static SINKS: RwLock<Sinks> = RwLock::new(Vec::new());

static INSTALLED: OnceLock<bool> = OnceLock::new();

static ROOT_CONFIGURED: AtomicBool = AtomicBool::new(false);

fn claims(name: &str, target: &str) -> bool {
    target
        .strip_prefix(name)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with('.') || rest.starts_with("::"))
}

/// The sink of the most specific configured logger at or above `target`,
/// as Python walks a logger's parents to the first one with handlers.
fn sink_for(target: &str) -> Option<Arc<Sink>> {
    let sinks = SINKS.read().unwrap_or_else(PoisonError::into_inner);
    sinks
        .iter()
        .filter(|(name, _)| name.as_deref().is_none_or(|name| claims(name, target)))
        .max_by_key(|(name, _)| name.as_ref().map_or(0, |name| name.len() + 1))
        .map(|(_, sink)| Arc::clone(sink))
}

struct DispatchLayer;

impl<S: Subscriber> Layer<S> for DispatchLayer {
    fn register_callsite(&self, _metadata: &'static Metadata<'static>) -> Interest {
        Interest::sometimes()
    }

    fn enabled(&self, metadata: &Metadata<'_>, _context: Context<'_, S>) -> bool {
        sink_for(metadata.target())
            .is_some_and(|sink| LogLevel::from(*metadata.level()) >= sink.level)
    }

    fn on_event(&self, event: &Event<'_>, _context: Context<'_, S>) {
        if let Some(sink) = sink_for(event.metadata().target()) {
            sink.emit(record_from_event(event));
        }
    }
}

/// Install the structured logging setup for the process.
///
/// The default writes JSON to **both** stdout and a `logs/` directory,
/// one file per level plus `500.log`:
///
/// - `debug.log` … `critical.log` each receive only their own level, so
///   every severity has an isolated, greppable stream;
/// - `500.log` receives only records carrying the [`HTTP_500_MARKER`]
///   field, which the 500 catch-all handler sets.
///
/// Files rotate by size ([`DEFAULT_LOG_MAX_BYTES`],
/// [`DEFAULT_LOG_BACKUP_COUNT`]) the way Python's `RotatingFileHandler`
/// does.
///
/// Calling it again for the same `logger_name` **replaces** the previous
/// setup and closes its files, so it is safe to call once per test. The
/// first call installs the global `tracing` subscriber.
///
/// File logging is **best-effort**: when `log_dir` cannot be created or
/// opened, files are skipped, a warning goes to stdout (or stderr when
/// stdout is off) and the call still succeeds.
///
/// ```no_run
/// use tempest_rust_sdk::core::{LoggingOptions, configure_logging};
///
/// configure_logging(LoggingOptions { file_output: false, ..LoggingOptions::default() }).unwrap();
/// tracing::info!(order_id = 7, "created");
/// ```
///
/// # Errors
///
/// [`LoggingConfigError::Silenced`] when both `stdout` and `file_output`
/// are off; [`LoggingConfigError::SubscriberAlreadySet`] when another
/// global subscriber was installed first.
pub fn configure_logging(options: LoggingOptions) -> Result<(), LoggingConfigError> {
    if !options.stdout && !options.file_output {
        return Err(LoggingConfigError::Silenced);
    }
    if let Some(when) = options
        .rotate_when
        .as_deref()
        .filter(|when| !when.is_empty())
    {
        super::validate_rotate_when(when).map_err(LoggingConfigError::InvalidRotateWhen)?;
    }
    let installed: bool = *INSTALLED.get_or_init(|| {
        tracing::subscriber::set_global_default(Registry::default().with(DispatchLayer)).is_ok()
    });
    if !installed {
        return Err(LoggingConfigError::SubscriberAlreadySet);
    }
    let mut failure: Option<String> = None;
    let mut files: Option<Mutex<LevelFiles>> = None;
    if options.file_output
        && let Some(log_dir) = options
            .log_dir
            .as_ref()
            .filter(|dir| !dir.as_os_str().is_empty())
    {
        let rotate: Option<(&str, u32)> = options
            .rotate_when
            .as_deref()
            .filter(|when| !when.is_empty())
            .map(|when| (when, options.rotate_interval));
        match LevelFiles::open(log_dir, options.max_bytes, options.backup_count, rotate) {
            Ok(opened) => files = Some(Mutex::new(opened)),
            Err(error) => {
                failure = Some(format!(
                    "tempest_rust_sdk: file logging disabled — could not prepare log_dir {}: {error}. Continuing with stdout logging only.",
                    python::repr_str(&log_dir.to_string_lossy())
                ));
            }
        }
    }
    let sink: Arc<Sink> = Arc::new(Sink {
        level: options.level,
        json_output: options.json_output,
        stdout: options.stdout,
        files,
        redaction: options.redact.map(RedactionFilter::new),
    });
    {
        let mut sinks = SINKS.write().unwrap_or_else(PoisonError::into_inner);
        sinks.retain(|(name, _)| *name != options.logger_name);
        sinks.push((options.logger_name.clone(), Arc::clone(&sink)));
    }
    if options.logger_name.is_none() {
        ROOT_CONFIGURED.store(true, Ordering::SeqCst);
    }
    if let Some(message) = failure {
        if options.stdout {
            sink.emit(LogRecord {
                created: chrono::Utc::now(),
                level: LogLevel::Warning,
                logger: options.logger_name.unwrap_or_else(|| "root".to_owned()),
                message,
                fields: Map::new(),
            });
        } else {
            eprintln!("{message}");
        }
    }
    Ok(())
}

/// Configure the root logger the first time, and only the first time.
///
/// The idempotent entry point for the common shape: one setup on the root,
/// every module's events flowing into it. Later calls return `Ok(())`
/// without touching anything, until [`reinitialize_logging`].
///
/// # Errors
///
/// [`LoggingConfigError::NamedLogger`] when `options.logger_name` is set,
/// plus the errors of [`configure_logging`].
pub fn configure_root_once(options: LoggingOptions) -> Result<(), LoggingConfigError> {
    if options.logger_name.is_some() {
        return Err(LoggingConfigError::NamedLogger);
    }
    if ROOT_CONFIGURED.load(Ordering::SeqCst) {
        return Ok(());
    }
    configure_logging(options)
}

/// Clear the configure-once latch, so the next [`configure_root_once`]
/// configures the root again.
///
/// Python also re-enables the loggers `logging.config.fileConfig()`
/// disabled; `tracing` has no such switch, so the latch is all there is.
pub fn reinitialize_logging() {
    ROOT_CONFIGURED.store(false, Ordering::SeqCst);
}
