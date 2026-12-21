//! Reading, clearing and exporting the per-level JSON log files: the file
//! side of Python's `api/routers/logs.py`.

use std::cmp::Ordering;
use std::collections::VecDeque;
use std::fmt;
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use chrono::{DateTime, Utc};
use serde_json::{Map, Value};

use super::LogLevel;
use super::files::LEVEL_LOG_FILES;
use super::setup::HTTP_500_LOG_FILE;
use crate::python::{self, is_python_whitespace, str_value};
use crate::schemas::Loc;
use crate::schemas::input::{FromInput, InputErrors, literal};

/// How many of the newest records are read from each log file, its rotated
/// backups included, per request.
///
/// A bound is required, not tuning: without one a log directory grown to
/// gigabytes is read into memory whole before a page is cut.
pub const DEFAULT_MAX_RECORDS_PER_FILE: usize = 20_000;

/// Which file(s) a log read or clear selects.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum LogSource {
    /// Every level file. Reading leaves `500.log` out (its records are
    /// also in `error.log`); clearing includes it.
    #[default]
    All,
    /// `debug.log`.
    Debug,
    /// `info.log`.
    Info,
    /// `warning.log`.
    Warning,
    /// `error.log`.
    Error,
    /// `critical.log`.
    Critical,
    /// `500.log`, selected as `"500"`.
    Http500,
}

const SOURCE_CHOICES: [(&str, LogSource); 7] = [
    ("all", LogSource::All),
    ("debug", LogSource::Debug),
    ("info", LogSource::Info),
    ("warning", LogSource::Warning),
    ("error", LogSource::Error),
    ("critical", LogSource::Critical),
    ("500", LogSource::Http500),
];

impl LogSource {
    /// The selector as the query string writes it: `"all"`, `"info"`,
    /// `"500"`.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        SOURCE_CHOICES
            .iter()
            .find(|(_, source)| *source == self)
            .map_or("all", |(name, _)| name)
    }

    const fn level(self) -> Option<LogLevel> {
        match self {
            Self::Debug => Some(LogLevel::Debug),
            Self::Info => Some(LogLevel::Info),
            Self::Warning => Some(LogLevel::Warning),
            Self::Error => Some(LogLevel::Error),
            Self::Critical => Some(LogLevel::Critical),
            Self::All | Self::Http500 => None,
        }
    }
}

impl fmt::Display for LogSource {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

impl FromInput for LogSource {
    /// Python's `Literal["all", "debug", ..., "500"]`: the exact string,
    /// or `literal_error`.
    fn from_input(input: &Value, loc: &[Loc], errors: &mut InputErrors) -> Option<Self> {
        literal(input, &SOURCE_CHOICES, loc, errors)
    }
}

/// An empty `log_dir`, which means file logging is off, given to a
/// function that would otherwise use the current working directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogDirUnsetError {
    caller: &'static str,
}

impl fmt::Display for LogDirUnsetError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "{}: log_dir is empty, which means file logging is off; refusing to use the \
             current working directory instead",
            self.caller
        )
    }
}

impl std::error::Error for LogDirUnsetError {}

/// Whether `log_dir` is the empty (or whitespace-only) value that turns
/// file logging off: Python's `log_dir=""`.
#[must_use]
pub fn is_log_dir_unset(log_dir: &Path) -> bool {
    log_dir
        .to_str()
        .is_some_and(|text| python::strip(text).is_empty())
}

pub(crate) fn require_log_dir(
    log_dir: &Path,
    caller: &'static str,
) -> Result<(), LogDirUnsetError> {
    if is_log_dir_unset(log_dir) {
        Err(LogDirUnsetError { caller })
    } else {
        Ok(())
    }
}

/// The files a `source` selects under `log_dir`, existing or not.
///
/// With `include_http_500`, [`LogSource::All`] covers `500.log` too: a
/// clear must, a read must not.
///
/// # Errors
///
/// [`LogDirUnsetError`] when `log_dir` is empty.
pub fn resolve_log_files(
    log_dir: &Path,
    source: LogSource,
    include_http_500: bool,
) -> Result<Vec<PathBuf>, LogDirUnsetError> {
    require_log_dir(log_dir, "resolve_log_files")?;
    Ok(match source {
        LogSource::All => {
            let mut names: Vec<&str> = LEVEL_LOG_FILES.iter().map(|(_, name)| *name).collect();
            if include_http_500 {
                names.push(HTTP_500_LOG_FILE);
            }
            names.into_iter().map(|name| log_dir.join(name)).collect()
        }
        LogSource::Http500 => vec![log_dir.join(HTTP_500_LOG_FILE)],
        level => LEVEL_LOG_FILES
            .iter()
            .filter(|(file_level, _)| Some(*file_level) == level.level())
            .map(|(_, name)| log_dir.join(name))
            .collect(),
    })
}

fn is_numbered_backup(suffix: &str) -> bool {
    !suffix.is_empty() && suffix.bytes().all(|byte| byte.is_ascii_digit())
}

/// `TimedRotatingFileHandler`'s suffixes: `%Y-%m-%d`, then optionally
/// `_%H`, `-%M`, `-%S`.
fn is_timed_backup(suffix: &str) -> bool {
    let bytes: &[u8] = suffix.as_bytes();
    let digits = |range: std::ops::Range<usize>| bytes[range].iter().all(u8::is_ascii_digit);
    let date: bool = bytes.len() >= 10
        && digits(0..4)
        && bytes[4] == b'-'
        && digits(5..7)
        && bytes[7] == b'-'
        && digits(8..10);
    if !date {
        return false;
    }
    match bytes.len() {
        10 => true,
        13 => bytes[10] == b'_' && digits(11..13),
        16 => bytes[10] == b'_' && digits(11..13) && bytes[13] == b'-' && digits(14..16),
        19 => {
            bytes[10] == b'_'
                && digits(11..13)
                && bytes[13] == b'-'
                && digits(14..16)
                && bytes[16] == b'-'
                && digits(17..19)
        }
        _ => false,
    }
}

/// Python's sort key `tuple(-ord(c) for c in value)`: later characters
/// first, and on a common prefix the shorter string first.
fn reverse_key(left: &str, right: &str) -> Ordering {
    for (left, right) in left.chars().zip(right.chars()) {
        match right.cmp(&left) {
            Ordering::Equal => {}
            other => return other,
        }
    }
    left.chars().count().cmp(&right.chars().count())
}

/// The rotated backups of one log file, newest first: `info.log.1` (size
/// rotation) and `info.log.2026-10-20` (time rotation) alike.
///
/// Ordered by modification time, newest first; on a tie, the lower number,
/// then the later date. Empty when the directory does not exist.
#[must_use]
pub fn rotated_log_files(path: &Path) -> Vec<PathBuf> {
    let parent: &Path = match path.parent() {
        Some(parent) if parent.as_os_str().is_empty() => Path::new("."),
        Some(parent) => parent,
        None => return Vec::new(),
    };
    let Some(live) = path.file_name().and_then(|name| name.to_str()) else {
        return Vec::new();
    };
    let Ok(entries) = fs::read_dir(parent) else {
        return Vec::new();
    };
    let prefix: String = format!("{live}.");
    let mut found: Vec<(f64, u128, String, PathBuf)> = Vec::new();
    for entry in entries.flatten() {
        let name: String = match entry.file_name().into_string() {
            Ok(name) => name,
            Err(_) => continue,
        };
        let Some(suffix) = name.strip_prefix(&prefix) else {
            continue;
        };
        let (rank, tiebreak): (u128, String) = if is_numbered_backup(suffix) {
            (suffix.parse().unwrap_or(u128::MAX), String::new())
        } else if is_timed_backup(suffix) {
            (0, suffix.to_owned())
        } else {
            continue;
        };
        let candidate: PathBuf = entry.path();
        let Ok(metadata) = fs::metadata(&candidate) else {
            continue;
        };
        if !metadata.is_file() {
            continue;
        }
        let Some(mtime) = metadata
            .modified()
            .ok()
            .and_then(|modified| modified.duration_since(UNIX_EPOCH).ok())
        else {
            continue;
        };
        #[expect(
            clippy::cast_precision_loss,
            reason = "CPython's st_mtime is the same double: seconds + nanoseconds * 1e-9"
        )]
        let seconds: f64 = mtime.as_secs() as f64 + f64::from(mtime.subsec_nanos()) * 1e-9;
        found.push((seconds, rank, tiebreak, candidate));
    }
    found.sort_by(|left, right| {
        right
            .0
            .total_cmp(&left.0)
            .then(left.1.cmp(&right.1))
            .then_with(|| reverse_key(&left.2, &right.2))
    });
    found.into_iter().map(|(_, _, _, path)| path).collect()
}

/// Every line of `reader` as Python's text mode yields it: `\n`, `\r\n`
/// and a lone `\r` all end a line.
fn for_each_line(reader: impl BufRead, mut visit: impl FnMut(&[u8])) -> io::Result<()> {
    for chunk in reader.split(b'\n') {
        for line in chunk?.split(|byte| *byte == b'\r') {
            visit(line);
        }
    }
    Ok(())
}

fn read_newest(path: &Path, limit: usize) -> io::Result<(Vec<Map<String, Value>>, usize)> {
    let mut window: VecDeque<Map<String, Value>> = VecDeque::new();
    let mut seen: usize = 0;
    for_each_line(BufReader::new(File::open(path)?), |raw| {
        let Ok(text) = std::str::from_utf8(raw) else {
            return;
        };
        let line: &str = python::strip(text);
        if line.is_empty() {
            return;
        }
        if let Ok(Value::Object(record)) = serde_json::from_str::<Value>(line)
            && crate::schemas::LogEntrySchema::from_record(&record).is_some()
        {
            seen += 1;
            if limit == 0 {
                return;
            }
            if window.len() == limit {
                window.pop_front();
            }
            window.push_back(record);
        }
    })?;
    Ok((window.into(), seen))
}

fn read_entries(
    files: &[PathBuf],
    max_records_per_file: usize,
) -> io::Result<(Vec<Map<String, Value>>, bool)> {
    let mut entries: Vec<Map<String, Value>> = Vec::new();
    let mut truncated: bool = false;
    for live in files {
        let mut family: Vec<PathBuf> = Vec::new();
        if live.exists() {
            family.push(live.clone());
        }
        family.extend(rotated_log_files(live));
        let mut remaining: usize = max_records_per_file;
        for (index, file) in family.iter().enumerate() {
            if remaining == 0 {
                truncated = true;
                break;
            }
            let (kept, seen) = match read_newest(file, remaining) {
                Ok(read) => read,
                Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                Err(error) => return Err(error),
            };
            let kept_count: usize = kept.len();
            entries.extend(kept);
            remaining -= kept_count;
            if seen > kept_count {
                truncated = true;
                break;
            }
            if remaining == 0 && index + 1 < family.len() {
                truncated = true;
                break;
            }
        }
    }
    Ok((entries, truncated))
}

/// What [`read_log_entries`] found.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct LogReadResult {
    /// The matching records, newest first, each the JSON object the
    /// formatter wrote, every extra field included.
    pub entries: Vec<Map<String, Value>>,
    /// Whether a selected file held more than `max_records_per_file`
    /// records, so its oldest were not read.
    pub truncated: bool,
}

/// The keyword arguments of Python's `read_log_entries`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReadLogEntriesOptions {
    /// Case-insensitive substring the message must contain; `None` or
    /// empty keeps every record.
    pub q: Option<String>,
    /// Keep records at or after this instant.
    pub start: Option<DateTime<Utc>>,
    /// Keep records at or before this instant.
    pub end: Option<DateTime<Utc>>,
    /// How many of the newest records each level file yields, backups
    /// included. Default [`DEFAULT_MAX_RECORDS_PER_FILE`].
    pub max_records_per_file: usize,
}

impl Default for ReadLogEntriesOptions {
    fn default() -> Self {
        Self {
            q: None,
            start: None,
            end: None,
            max_records_per_file: DEFAULT_MAX_RECORDS_PER_FILE,
        }
    }
}

/// A record's `timestamp`, as `datetime.fromisoformat` reads it. A value
/// without an offset is UTC.
fn parse_timestamp(value: &str) -> Option<DateTime<Utc>> {
    let bytes: &[u8] = value.as_bytes();
    if bytes.len() < 10 || !bytes[..4].iter().all(u8::is_ascii_digit) || bytes[4] != b'-' {
        return None;
    }
    let mut errors: InputErrors = InputErrors::default();
    DateTime::<Utc>::from_input(&Value::from(value), &[], &mut errors)
}

/// Read, filter and sort the on-disk JSON logs, newest first.
///
/// Each level file is read with its rotated backups ([`rotated_log_files`]),
/// at most `max_records_per_file` of the newest records across them;
/// `truncated` reports when the bound cut a file. Missing files, blank and
/// malformed lines and lines that are not JSON objects are skipped. An
/// empty `log_dir` reads as no files, never as the current directory.
///
/// Synchronous file I/O: from an async handler, run it on
/// `tokio::task::spawn_blocking`.
///
/// # Errors
///
/// A file that exists but cannot be read.
pub fn read_log_entries(
    log_dir: &Path,
    source: LogSource,
    options: &ReadLogEntriesOptions,
) -> io::Result<LogReadResult> {
    let Ok(files) = resolve_log_files(log_dir, source, false) else {
        return Ok(LogReadResult::default());
    };
    let (entries, truncated) = read_entries(&files, options.max_records_per_file)?;
    let needle: Option<String> = options
        .q
        .as_deref()
        .filter(|q| !q.is_empty())
        .map(str::to_lowercase);
    let mut filtered: Vec<Map<String, Value>> = entries
        .into_iter()
        .filter(|entry| {
            if let Some(needle) = &needle {
                let message: String = entry.get("message").map_or_else(String::new, str_value);
                if !message.to_lowercase().contains(needle.as_str()) {
                    return false;
                }
            }
            if options.start.is_none() && options.end.is_none() {
                return true;
            }
            let timestamp: String = entry.get("timestamp").map_or_else(String::new, str_value);
            let Some(moment) = parse_timestamp(&timestamp) else {
                return false;
            };
            options.start.is_none_or(|start| moment >= start)
                && options.end.is_none_or(|end| moment <= end)
        })
        .collect();
    filtered.sort_by(|left, right| {
        let key =
            |entry: &Map<String, Value>| entry.get("timestamp").map_or_else(String::new, str_value);
        key(right).cmp(&key(left))
    });
    Ok(LogReadResult {
        entries: filtered,
        truncated,
    })
}

/// Why [`clear_log_files`] failed.
#[derive(Debug)]
pub enum ClearLogFilesError {
    /// `log_dir` is empty: file logging is off.
    LogDirUnset(LogDirUnsetError),
    /// A file could not be truncated, or a backup deleted.
    Io(io::Error),
}

impl fmt::Display for ClearLogFilesError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::LogDirUnset(error) => error.fmt(formatter),
            Self::Io(error) => error.fmt(formatter),
        }
    }
}

impl std::error::Error for ClearLogFilesError {}

impl From<io::Error> for ClearLogFilesError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

/// Empty the log files `source` selects, `500.log` included for
/// [`LogSource::All`], and return their names.
///
/// Files are **truncated in place**, not deleted: the logging handlers keep
/// a descriptor open on each path. A missing file is created empty. With
/// `delete_backups`, each file's rotated backups are deleted too and listed
/// after it; by default they stay, and a later read still shows them.
///
/// # Errors
///
/// [`ClearLogFilesError::LogDirUnset`] for an empty `log_dir`,
/// [`ClearLogFilesError::Io`] when a file cannot be opened for writing or a
/// backup deleted.
pub fn clear_log_files(
    log_dir: &Path,
    source: LogSource,
    delete_backups: bool,
) -> Result<Vec<String>, ClearLogFilesError> {
    require_log_dir(log_dir, "clear_log_files").map_err(ClearLogFilesError::LogDirUnset)?;
    let paths: Vec<PathBuf> =
        resolve_log_files(log_dir, source, true).map_err(ClearLogFilesError::LogDirUnset)?;
    let mut cleared: Vec<String> = Vec::new();
    for path in paths {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        File::create(&path)?;
        cleared.push(file_name(&path));
        if !delete_backups {
            continue;
        }
        for backup in rotated_log_files(&path) {
            match fs::remove_file(&backup) {
                Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error.into()),
                _ => {}
            }
            cleared.push(file_name(&backup));
        }
    }
    Ok(cleared)
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default()
}

const MARKDOWN_CONTEXT_KEYS: [&str; 5] =
    ["path", "method", "status_code", "request_id", "http_500"];

const RESERVED_KEYS: [&str; 6] = [
    "timestamp",
    "level",
    "logger",
    "name",
    "message",
    "exception",
];

fn rstrip(text: &str) -> &str {
    text.trim_end_matches(is_python_whitespace)
}

fn entry_to_markdown(entry: &Map<String, Value>, index: usize) -> Vec<String> {
    let text = |key: &str, fallback: &str| {
        entry
            .get(key)
            .map_or_else(|| fallback.to_owned(), str_value)
    };
    let logger: String = entry
        .get("logger")
        .or_else(|| entry.get("name"))
        .map_or_else(|| "—".to_owned(), str_value);
    let mut lines: Vec<String> = vec![
        format!(
            "### {index}. `{}` · {}",
            text("level", "—"),
            text("timestamp", "—")
        ),
        String::new(),
        format!("- **Logger:** `{logger}`"),
        format!("- **Message:** {}", text("message", "")),
    ];
    for key in MARKDOWN_CONTEXT_KEYS {
        if let Some(value) = entry.get(key).filter(|value| !value.is_null()) {
            lines.push(format!("- **{key}:** `{}`", str_value(value)));
        }
    }
    let mut extras: Vec<(&String, &Value)> = entry
        .iter()
        .filter(|(key, _)| {
            !RESERVED_KEYS.contains(&key.as_str()) && !MARKDOWN_CONTEXT_KEYS.contains(&key.as_str())
        })
        .collect();
    extras.sort_by(|left, right| left.0.cmp(right.0));
    if !extras.is_empty() {
        let rendered: Vec<String> = extras
            .iter()
            .map(|(key, value)| format!("`{key}={}`", str_value(value)))
            .collect();
        lines.push(format!("- **Other fields:** {}", rendered.join(", ")));
    }
    if let Some(traceback) = entry
        .get("exception")
        .filter(|value| python::is_truthy(value))
    {
        lines.extend([
            String::new(),
            "```pytb".to_owned(),
            rstrip(&str_value(traceback)).to_owned(),
            "```".to_owned(),
        ]);
    }
    lines.push(String::new());
    lines
}

/// The keyword arguments of Python's `render_entries_markdown`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenderMarkdownOptions {
    /// The source the export came from, echoed in the header. Default
    /// `"all"`.
    pub source: String,
    /// The message filter that produced the selection, echoed when set.
    pub query: Option<String>,
    /// When the selection was capped, the total of matching records.
    pub truncated_from: Option<usize>,
}

impl Default for RenderMarkdownOptions {
    fn default() -> Self {
        Self {
            source: "all".to_owned(),
            query: None,
            truncated_from: None,
        }
    }
}

/// Log records as a Markdown document to paste into an issue: a header,
/// then one section per record with its context fields and the traceback
/// in a fenced `pytb` block.
#[must_use]
pub fn render_entries_markdown(
    entries: &[Map<String, Value>],
    options: &RenderMarkdownOptions,
) -> String {
    let mut lines: Vec<String> = vec![
        "# Application logs".to_owned(),
        String::new(),
        format!("- **Source:** `{}`", options.source),
        format!("- **Records:** {}", entries.len()),
    ];
    if let Some(query) = options.query.as_deref().filter(|query| !query.is_empty()) {
        lines.push(format!("- **Message filter:** `{query}`"));
    }
    if let Some(total) = options.truncated_from {
        lines.push(format!(
            "- **Truncated:** showing the {} most recent of {total} matching records",
            entries.len()
        ));
    }
    lines.push(String::new());
    if entries.is_empty() {
        lines.extend([
            "_No records matched the current filter._".to_owned(),
            String::new(),
        ]);
        return lines.join("\n");
    }
    for (position, entry) in entries.iter().enumerate() {
        lines.extend(entry_to_markdown(entry, position + 1));
    }
    lines.join("\n")
}

/// Log records as a JSON array indented by two spaces, verbatim: Python's
/// `json.dumps(entries, indent=2, ensure_ascii=False)`.
#[must_use]
pub fn render_entries_json(entries: &[Map<String, Value>]) -> String {
    let array: Value = Value::Array(entries.iter().cloned().map(Value::Object).collect());
    python::dumps_indent(&array, 2, false)
}
