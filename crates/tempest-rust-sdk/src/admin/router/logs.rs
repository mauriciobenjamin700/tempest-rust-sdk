//! The logs page and its export: Python's `logs_view`, `logs_export` and
//! `_collect_log_entries` in `admin/_routes_pages.py`.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::http::header::{CONTENT_DISPOSITION, CONTENT_TYPE};
use axum::http::{HeaderValue, StatusCode};
use axum::response::Response;
use axum::routing::get;
use minijinja::Value;
use minijinja::value::Serde;
use serde_json::{Map, Value as Json};

use super::surfaces::require_surface;
use super::{AdminError, AdminResult, AdminState, Incoming, Params, endpoint};
use crate::admin::auth::AdminAuthBackend;
use crate::admin::session::AdminSession;
use crate::admin::site::AdminSurface;
use crate::admin::templates::PaginationObject;
use crate::core::{
    DEFAULT_MAX_RECORDS_PER_FILE, LogSource, ReadLogEntriesOptions, RenderMarkdownOptions,
    is_log_dir_unset, read_log_entries, render_entries_json, render_entries_markdown,
    resolve_log_files, rotated_log_files,
};
use crate::schemas::input::{FromInput, InputErrors, literal, parse_query};
use crate::schemas::link_headers::urlencode;
use crate::schemas::{Loc, ValidateError};

/// Records per page: Python's `_logs_page_size`.
const LOGS_PAGE_SIZE: usize = 50;

/// Most records one export writes: Python's `_logs_export_max`.
const LOGS_EXPORT_MAX: usize = 500;

/// The source choices of the filter, in Python's order.
const LOG_SOURCES: [&str; 7] = [
    "all", "debug", "info", "warning", "error", "critical", "500",
];

/// The record fields listed under a message: Python's `context_keys`.
const CONTEXT_KEYS: [&str; 4] = ["path", "method", "status_code", "request_id"];

/// The export's `format`: Python's `Literal["md", "json"]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ExportFormat {
    Md,
    Json,
}

impl FromInput for ExportFormat {
    fn from_input(input: &Json, loc: &[Loc], errors: &mut InputErrors) -> Option<Self> {
        literal(
            input,
            &[("md", Self::Md), ("json", Self::Json)],
            loc,
            errors,
        )
    }
}

/// The page's query: Python's `source`, `q` and `page` parameters.
#[derive(Debug, crate::Schema)]
struct LogsQuery {
    #[schema(default = LogSource::All)]
    source: LogSource,
    q: Option<String>,
    #[schema(default = 1, ge = 1)]
    page: i64,
}

/// The export's query: Python's `source`, `q` and `format` parameters.
#[derive(Debug, crate::Schema)]
struct ExportQuery {
    #[schema(default = LogSource::All)]
    source: LogSource,
    q: Option<String>,
    #[schema(default = ExportFormat::Md)]
    format: ExportFormat,
}

/// The query as `T`, else FastAPI's `422`.
pub(super) fn query<T: crate::schemas::input::Schema>(
    incoming: &Incoming,
) -> Result<T, AdminError> {
    let raw: String = urlencode(&incoming.query);
    parse_query::<T>(Some(raw.as_str())).map_err(|error| match error {
        ValidateError::Fields(items) => AdminError::Validation(
            items
                .iter()
                .map(|item| serde_json::to_value(item).unwrap_or(Json::Null))
                .collect(),
        ),
        ValidateError::App(_) => AdminError::Internal,
    })
}

/// Python's `_collect_log_entries`: the matching records, newest first,
/// none when `log_dir` is unset. Shared by the page and the export, so
/// the export is the selection on screen.
async fn collect<B: AdminAuthBackend>(
    state: &AdminState<B>,
    source: LogSource,
    q: Option<String>,
) -> Result<Vec<Map<String, Json>>, AdminError> {
    if is_log_dir_unset(&state.log_dir) {
        return Ok(Vec::new());
    }
    let log_dir: PathBuf = state.log_dir.clone();
    let options: ReadLogEntriesOptions = ReadLogEntriesOptions {
        q,
        start: None,
        end: None,
        max_records_per_file: DEFAULT_MAX_RECORDS_PER_FILE,
    };
    let result = tokio::task::spawn_blocking(move || read_log_entries(&log_dir, source, &options))
        .await
        .map_err(|_| AdminError::Internal)?
        .map_err(|_| AdminError::Internal)?;
    if result.truncated {
        tracing::warn!(
            "Admin log source '{source}' exceeds the per-file read cap; older records were not \
             read for this request."
        );
    }
    Ok(result.entries)
}

/// Whether any log file exists, rotated backups included: Python's
/// `available`.
fn logs_available(log_dir: &std::path::Path) -> bool {
    !is_log_dir_unset(log_dir)
        && log_dir.exists()
        && resolve_log_files(log_dir, LogSource::All, false).is_ok_and(|files| {
            files
                .iter()
                .any(|candidate| candidate.exists() || !rotated_log_files(candidate).is_empty())
        })
}

/// The non-empty `source` and `q` pairs the links keep.
fn kept_params(source: LogSource, q: Option<&str>) -> Vec<(String, String)> {
    [("source", source.as_str()), ("q", q.unwrap_or_default())]
        .into_iter()
        .filter(|(_, value)| !value.is_empty())
        .map(|(key, value)| (key.to_owned(), value.to_owned()))
        .collect()
}

/// The pagination of the page: Python's `_Pagination` with an exact
/// total.
fn pagination(page: usize, total: usize, query_params: Vec<(String, String)>) -> Value {
    let pages: usize = if total > 0 {
        total.div_ceil(LOGS_PAGE_SIZE).max(1)
    } else {
        1
    };
    Value::from_object(PaginationObject {
        attributes: BTreeMap::from([
            ("page", Value::from(page)),
            ("size", Value::from(LOGS_PAGE_SIZE)),
            ("total", Value::from(total)),
            ("estimated", Value::from(false)),
            ("pages", Value::from(pages)),
            ("has_next", Value::from(page < pages)),
            ("show_nav", Value::from(pages > 1)),
        ]),
        query_params,
    })
}

/// `GET /logs`: a filtered, paginated page of the structured logs.
async fn logs_view<B: AdminAuthBackend>(
    state: Arc<AdminState<B>>,
    incoming: Incoming,
    _params: Params,
) -> AdminResult {
    let session: AdminSession = state.require_session(&incoming.headers).await?;
    let parsed: LogsQuery = query(&incoming)?;
    let (principal, nav) = state.resolve_principal(&session).await?;
    require_surface(&nav, AdminSurface::Logs)?;
    let entries: Vec<Map<String, Json>> = collect(&state, parsed.source, parsed.q.clone()).await?;
    let page: usize = usize::try_from(parsed.page).unwrap_or(1);
    let window: Vec<Json> = entries
        .iter()
        .skip((page - 1).saturating_mul(LOGS_PAGE_SIZE))
        .take(LOGS_PAGE_SIZE)
        .cloned()
        .map(Json::Object)
        .collect();
    let kept: Vec<(String, String)> = kept_params(parsed.source, parsed.q.as_deref());
    let export_query: String = urlencode(&kept);
    let export_base: String = format!("{}/logs/export", state.prefix);
    let separator: &str = if export_query.is_empty() { "" } else { "&" };
    let refresh_url: String = if export_query.is_empty() {
        format!("{}/logs", state.prefix)
    } else {
        format!("{}/logs?{export_query}", state.prefix)
    };
    let mut context = state.user_context(&session, &principal);
    context.extend([
        ("entries", Value::from(Serde(window))),
        ("log_sources", Value::from(LOG_SOURCES.to_vec())),
        ("current_source", Value::from(parsed.source.as_str())),
        ("query", Value::from(parsed.q.clone().unwrap_or_default())),
        ("available", Value::from(logs_available(&state.log_dir))),
        ("pagination", pagination(page, entries.len(), kept)),
        (
            "export_md_url",
            Value::from(format!("{export_base}?{export_query}{separator}format=md")),
        ),
        (
            "export_json_url",
            Value::from(format!(
                "{export_base}?{export_query}{separator}format=json"
            )),
        ),
        ("export_max", Value::from(LOGS_EXPORT_MAX)),
        ("refresh_url", Value::from(refresh_url)),
        (
            "read_at",
            Value::from(state.now().format("%Y-%m-%d %H:%M:%S UTC").to_string()),
        ),
        ("context_keys", Value::from(CONTEXT_KEYS.to_vec())),
    ]);
    state.render(&incoming, "logs.html", context, StatusCode::OK, Some(&nav))
}

/// `GET /logs/export`: the current selection as markdown or JSON, at most
/// [`LOGS_EXPORT_MAX`] records.
async fn logs_export<B: AdminAuthBackend>(
    state: Arc<AdminState<B>>,
    incoming: Incoming,
    _params: Params,
) -> AdminResult {
    let session: AdminSession = state.require_session(&incoming.headers).await?;
    let parsed: ExportQuery = query(&incoming)?;
    let (_, nav) = state.resolve_principal(&session).await?;
    require_surface(&nav, AdminSurface::Logs)?;
    let entries: Vec<Map<String, Json>> = collect(&state, parsed.source, parsed.q.clone()).await?;
    let total: usize = entries.len();
    let window: &[Map<String, Json>] = &entries[..total.min(LOGS_EXPORT_MAX)];
    let stamp: String = state.now().format("%Y%m%dT%H%M%SZ").to_string();
    let (body, media_type, suffix): (String, &str, &str) = match parsed.format {
        ExportFormat::Json => (render_entries_json(window), "application/json", "json"),
        ExportFormat::Md => (
            render_entries_markdown(
                window,
                &RenderMarkdownOptions {
                    source: parsed.source.as_str().to_owned(),
                    query: parsed.q,
                    truncated_from: (total > window.len()).then_some(total),
                },
            ),
            "text/markdown; charset=utf-8",
            "md",
        ),
    };
    let filename: String = format!("logs-{}-{stamp}.{suffix}", parsed.source.as_str());
    let mut response: Response = Response::new(Body::from(body));
    let headers = response.headers_mut();
    headers.insert(CONTENT_TYPE, HeaderValue::from_static(media_type));
    if let Ok(value) = HeaderValue::from_str(&format!("attachment; filename=\"{filename}\"")) {
        headers.insert(CONTENT_DISPOSITION, value);
    }
    Ok(response)
}

/// The logs routes, mounted only with `show_logs`.
pub(super) fn routes<B: AdminAuthBackend>(prefix: &str, state: &Arc<AdminState<B>>) -> Router {
    if !state.show_logs {
        return Router::new();
    }
    Router::new()
        .route(
            &format!("{prefix}/logs/export"),
            get(endpoint(state, logs_export::<B>)),
        )
        .route(
            &format!("{prefix}/logs"),
            get(endpoint(state, logs_view::<B>)),
        )
}
