//! `make_logs_router`: `GET` and `DELETE` over the on-disk JSON logs.

use std::fmt;
use std::future::Future;
use std::path::PathBuf;
use std::sync::Arc;

use axum::Router;
use axum::extract::Request;
use axum::http::StatusCode;
use axum::http::header::CONTENT_TYPE;
use axum::http::request::Parts;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use chrono::{DateTime, Utc};
use serde_json::{Map, Value};

use super::extract::reject;
use super::x_token::{TokenAuth, TokenOptions};
use crate::core::{
    BoxFuture, DEFAULT_MAX_RECORDS_PER_FILE, LogDirUnsetError, LogReadResult, LogSource,
    ReadLogEntriesOptions, clear_log_files, read_log_entries, require_log_dir,
};
use crate::exceptions::AppError;
use crate::python::{dumps_compact, strip};
use crate::schemas::{BasePaginationSchema, LogEntrySchema, LogFilesClearedSchema, parse_query};

/// A check run before a route's handler, as a FastAPI route
/// `dependencies=[...]` item: `Err` answers instead of the handler.
///
/// It reads the request head and returns an owned future, so it can copy
/// what it needs (a header, an extension) before awaiting.
pub type RouteDependency =
    Arc<dyn Fn(&Parts) -> BoxFuture<'static, Result<(), AppError>> + Send + Sync>;

/// Wrap a closure as a [`RouteDependency`].
///
/// ```
/// use tempest_rust_sdk::api::{RouteDependency, route_dependency};
/// use tempest_rust_sdk::ForbiddenException;
///
/// let admin_only: RouteDependency = route_dependency(|parts| {
///     let admin: bool = parts.headers.get("x-role").is_some_and(|role| role == "admin");
///     async move {
///         if admin { Ok(()) } else { Err(ForbiddenException::default().into()) }
///     }
/// });
/// ```
pub fn route_dependency<F, Fut>(dependency: F) -> RouteDependency
where
    F: Fn(&Parts) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Result<(), AppError>> + Send + 'static,
{
    Arc::new(
        move |parts: &Parts| -> BoxFuture<'static, Result<(), AppError>> {
            Box::pin(dependency(parts))
        },
    )
}

/// The keyword arguments of Python's `make_logs_router`.
///
/// Python's `tag` and `docs_locale` document the routes in OpenAPI; the
/// Rust router is not documented there yet.
#[derive(Clone)]
pub struct LogsRouterOptions {
    /// Directory holding the log files: the `log_dir` of
    /// [`configure_logging`](crate::configure_logging). Default `logs`.
    pub log_dir: PathBuf,
    /// Shared secret expected in `header_name`; empty turns this gate off.
    /// Surrounding whitespace is stripped.
    pub token_secret: String,
    /// Build the router without any gate: for a local run nothing else
    /// reaches. Default `false`.
    pub allow_unauthenticated: bool,
    /// The service's own checks, run on both routes after the token.
    pub dependencies: Vec<RouteDependency>,
    /// URL of both routes. Default `/logs`.
    pub prefix: String,
    /// The token header. Default `X-Token`.
    pub header_name: String,
    /// Page size when the caller omits it. Default `20`.
    pub default_page_size: i64,
    /// Upper bound on `page_size`. Default `200`.
    pub max_page_size: i64,
    /// Newest records read per level file, backups included. Default
    /// [`DEFAULT_MAX_RECORDS_PER_FILE`].
    pub max_records_per_file: usize,
}

impl fmt::Debug for LogsRouterOptions {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("LogsRouterOptions")
            .field("log_dir", &self.log_dir)
            .field("allow_unauthenticated", &self.allow_unauthenticated)
            .field("dependencies", &self.dependencies.len())
            .field("prefix", &self.prefix)
            .field("header_name", &self.header_name)
            .field("default_page_size", &self.default_page_size)
            .field("max_page_size", &self.max_page_size)
            .field("max_records_per_file", &self.max_records_per_file)
            .finish_non_exhaustive()
    }
}

impl Default for LogsRouterOptions {
    fn default() -> Self {
        Self {
            log_dir: PathBuf::from("logs"),
            token_secret: String::new(),
            allow_unauthenticated: false,
            dependencies: Vec::new(),
            prefix: "/logs".to_owned(),
            header_name: "X-Token".to_owned(),
            default_page_size: 20,
            max_page_size: 200,
            max_records_per_file: DEFAULT_MAX_RECORDS_PER_FILE,
        }
    }
}

/// A [`LogsRouterOptions`] that [`make_logs_router`] refuses: Python's
/// `ValueError` at construction.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LogsRouterError {
    /// `log_dir` is empty: file logging is off.
    LogDirUnset(LogDirUnsetError),
    /// Neither a token nor a dependency, and no `allow_unauthenticated`.
    Ungated {
        /// The route prefix.
        prefix: String,
        /// The token header.
        header_name: String,
    },
}

impl fmt::Display for LogsRouterError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::LogDirUnset(error) => error.fmt(formatter),
            Self::Ungated {
                prefix,
                header_name,
            } => write!(
                formatter,
                "make_logs_router() needs a non-empty token_secret or dependencies: GET {prefix} \
                 exposes tracebacks and DELETE {prefix} truncates the log files. Pass the secret \
                 clients send in {header_name} (set TOKEN_SECRET, e.g. with `tempest secrets \
                 init`), pass dependencies=[...] with the service's own auth, or pass \
                 allow_unauthenticated=True for a local run nothing else reaches."
            ),
        }
    }
}

impl std::error::Error for LogsRouterError {}

#[derive(Debug, crate::Schema)]
struct ReadLogsQuery {
    #[schema(default = LogSource::All)]
    source: LogSource,
    q: Option<String>,
    start: Option<DateTime<Utc>>,
    end: Option<DateTime<Utc>>,
    #[schema(default = 1, ge = 1)]
    page: i64,
    #[schema(ge = 1)]
    page_size: Option<i64>,
}

#[derive(Debug, crate::Schema)]
struct ClearLogsQuery {
    #[schema(default = LogSource::All)]
    source: LogSource,
    #[schema(default = false)]
    delete_backups: bool,
}

struct Config {
    log_dir: PathBuf,
    dependencies: Vec<RouteDependency>,
    default_page_size: i64,
    max_page_size: i64,
    max_records_per_file: usize,
}

fn json_response(value: &Value) -> Response {
    (
        [(CONTENT_TYPE, "application/json")],
        dumps_compact(value, false),
    )
        .into_response()
}

fn internal_error(error: &dyn fmt::Display) -> Response {
    tracing::error!(error = %error, "log files could not be read or cleared");
    StatusCode::INTERNAL_SERVER_ERROR.into_response()
}

async fn run_dependencies(config: &Config, parts: &Parts) -> Result<(), Response> {
    for dependency in &config.dependencies {
        dependency(parts)
            .await
            .map_err(IntoResponse::into_response)?;
    }
    Ok(())
}

fn page_of(result: &LogReadResult, page: i64, size: i64) -> Value {
    let entries: Vec<LogEntrySchema> = result
        .entries
        .iter()
        .filter_map(LogEntrySchema::from_record)
        .collect();
    let total: i64 = i64::try_from(entries.len()).unwrap_or(i64::MAX);
    let pages: i64 = if total == 0 {
        0
    } else {
        (total + size - 1) / size
    };
    let offset: usize =
        usize::try_from(page.saturating_sub(1).saturating_mul(size)).unwrap_or(usize::MAX);
    let window: Vec<LogEntrySchema> = entries
        .into_iter()
        .skip(offset)
        .take(usize::try_from(size).unwrap_or(usize::MAX))
        .collect();
    serde_json::to_value(BasePaginationSchema {
        items: window,
        total,
        page,
        page_size: size,
        pages,
    })
    .unwrap_or_else(|_| Value::Object(Map::new()))
}

async fn read_logs(config: Arc<Config>, request: Request) -> Response {
    let (parts, _) = request.into_parts();
    if let Err(response) = run_dependencies(&config, &parts).await {
        return response;
    }
    let query: ReadLogsQuery = match parse_query(parts.uri.query()) {
        Ok(query) => query,
        Err(error) => return reject(error),
    };
    let size: i64 = query
        .page_size
        .unwrap_or(config.default_page_size)
        .min(config.max_page_size);
    let options: ReadLogEntriesOptions = ReadLogEntriesOptions {
        q: query.q,
        start: query.start,
        end: query.end,
        max_records_per_file: config.max_records_per_file,
    };
    let log_dir: PathBuf = config.log_dir.clone();
    let source: LogSource = query.source;
    let read =
        tokio::task::spawn_blocking(move || read_log_entries(&log_dir, source, &options)).await;
    let result: LogReadResult = match read {
        Ok(Ok(result)) => result,
        Ok(Err(error)) => return internal_error(&error),
        Err(error) => return internal_error(&error),
    };
    if result.truncated {
        tracing::warn!(
            "Log source '{source}' exceeds {} records per file; older records were not read for \
             this request.",
            config.max_records_per_file
        );
    }
    json_response(&page_of(&result, query.page, size))
}

async fn clear_logs(config: Arc<Config>, request: Request) -> Response {
    let (parts, _) = request.into_parts();
    if let Err(response) = run_dependencies(&config, &parts).await {
        return response;
    }
    let query: ClearLogsQuery = match parse_query(parts.uri.query()) {
        Ok(query) => query,
        Err(error) => return reject(error),
    };
    let log_dir: PathBuf = config.log_dir.clone();
    let cleared = tokio::task::spawn_blocking(move || {
        clear_log_files(&log_dir, query.source, query.delete_backups)
    })
    .await;
    match cleared {
        Ok(Ok(cleared)) => json_response(
            &serde_json::to_value(LogFilesClearedSchema { cleared }).unwrap_or(Value::Null),
        ),
        Ok(Err(error)) => internal_error(&error),
        Err(error) => internal_error(&error),
    }
}

/// `GET <prefix>` (a page of the on-disk JSON logs, newest first) and
/// `DELETE <prefix>` (truncate them), both behind the same gate.
///
/// The gate adds up two pieces: the `token_secret` header check
/// ([`TokenAuth`], with `Cache-Control: no-store` on what it lets through)
/// and the `dependencies`, run after it. With neither, construction is
/// refused unless `allow_unauthenticated`: `GET` hands out tracebacks and
/// `DELETE` truncates the files, so a gate missing because a variable was
/// left empty must fail the boot, not answer `200`.
///
/// `GET` takes `source`, `q`, `start`, `end`, `page` and `page_size` (capped
/// at `max_page_size`) and answers a [`BasePaginationSchema`] of
/// [`LogEntrySchema`]; `DELETE` takes `source` and `delete_backups` and
/// answers a [`LogFilesClearedSchema`].
///
/// ```
/// use axum::Router;
/// use tempest_rust_sdk::api::{LogsRouterOptions, make_logs_router};
///
/// let logs: Router = make_logs_router(LogsRouterOptions {
///     token_secret: "ops-secret".to_owned(),
///     ..LogsRouterOptions::default()
/// })
/// .unwrap();
/// ```
///
/// # Errors
///
/// [`LogsRouterError::LogDirUnset`] for an empty `log_dir`,
/// [`LogsRouterError::Ungated`] without a token, a dependency or
/// `allow_unauthenticated`.
pub fn make_logs_router(options: LogsRouterOptions) -> Result<Router, LogsRouterError> {
    require_log_dir(&options.log_dir, "make_logs_router").map_err(LogsRouterError::LogDirUnset)?;
    let secret: &str = strip(&options.token_secret);
    if secret.is_empty() && options.dependencies.is_empty() && !options.allow_unauthenticated {
        return Err(LogsRouterError::Ungated {
            prefix: options.prefix,
            header_name: options.header_name,
        });
    }
    let gate: Option<TokenAuth> = if secret.is_empty() {
        None
    } else {
        TokenAuth::new(
            secret,
            TokenOptions {
                header_name: options.header_name.clone(),
                ..TokenOptions::default()
            },
        )
        .ok()
    };
    let config: Arc<Config> = Arc::new(Config {
        log_dir: options.log_dir,
        dependencies: options.dependencies,
        default_page_size: options.default_page_size,
        max_page_size: options.max_page_size,
        max_records_per_file: options.max_records_per_file,
    });
    let (for_get, for_delete): (Arc<Config>, Arc<Config>) = (Arc::clone(&config), config);
    let method_router = get(move |request: Request| read_logs(Arc::clone(&for_get), request))
        .delete(move |request: Request| clear_logs(Arc::clone(&for_delete), request));
    let router: Router = Router::new().route(&options.prefix, method_router);
    Ok(match gate {
        Some(gate) => router.route_layer(gate),
        None => router,
    })
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use crate::core::is_log_dir_unset;

    #[test]
    fn a_blank_directory_is_unset() {
        assert!(is_log_dir_unset(Path::new("  ")));
        assert!(!is_log_dir_unset(Path::new("logs")));
    }
}
