//! The storage browser: Python's `install_storage_routes` in
//! `admin/_routes_storage.py`.

use std::collections::BTreeMap;
use std::fmt;
use std::sync::Arc;

use axum::Router;
use axum::http::StatusCode;
use axum::response::Response;
use axum::routing::{get, post};
use chrono::{DateTime, Utc};
use minijinja::value::{Object, ObjectRepr};
use minijinja::{Error, ErrorKind, State, Value};
use serde_json::Value as Json;

use super::logs::query;
use super::multipart::UploadedFile;
use super::surfaces::require_surface;
use super::{
    AdminError, AdminResult, AdminState, Context, Incoming, Nav, Params, endpoint, none, redirect,
};
use crate::admin::auth::AdminAuthBackend;
use crate::admin::session::AdminSession;
use crate::admin::site::AdminSurface;
use crate::admin::storage::{
    StorageBrowserError, StorageBrowserService, StorageCrumb, StorageEntry, StorageListing,
    StorageObjectView, check_storage_key,
};
use crate::admin::value::AdminValue;
use crate::schemas::Loc;
use crate::schemas::input::parse_input;
use crate::schemas::link_headers::urlencode;
use crate::storage::{DownloadOptions, object_download_response};

/// The listing's query: Python's `prefix`, `page`, `flash` and
/// `flash_cat` parameters.
#[derive(Debug, crate::Schema)]
struct ListQuery {
    prefix: Option<String>,
    #[schema(default = 1)]
    page: i64,
    flash: Option<String>,
    flash_cat: Option<String>,
}

/// The object page's query: Python's `key`, `flash` and `flash_cat`.
#[derive(Debug, crate::Schema)]
struct ObjectQuery {
    key: Option<String>,
    flash: Option<String>,
    flash_cat: Option<String>,
}

/// The raw route's query: Python's `key` and `download`.
#[derive(Debug, crate::Schema)]
struct RawQuery {
    key: Option<String>,
    #[schema(default = false)]
    download: bool,
}

/// An aware `datetime` inside a template: prints as `str()` and answers
/// `strftime`.
#[derive(Debug)]
struct DateTimeObject(DateTime<Utc>);

impl Object for DateTimeObject {
    fn repr(self: &Arc<Self>) -> ObjectRepr {
        ObjectRepr::Plain
    }

    fn render(self: &Arc<Self>, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&AdminValue::DateTime(self.0).python_str())
    }

    fn call_method(
        self: &Arc<Self>,
        _state: &mut State<'_, '_>,
        method: &str,
        args: &[Value],
    ) -> Result<Value, Error> {
        if method != "strftime" {
            return Err(Error::new(
                ErrorKind::UnknownMethod,
                format!("no method {method}"),
            ));
        }
        let pattern: String = args.first().map(ToString::to_string).unwrap_or_default();
        Ok(Value::from(self.0.format(&pattern).to_string()))
    }
}

/// A Python object's attributes as a template map.
fn object<const N: usize>(pairs: [(&'static str, Value); N]) -> Value {
    Value::from(BTreeMap::from(pairs))
}

fn instant(value: Option<DateTime<Utc>>) -> Value {
    value.map_or_else(none, |value| Value::from_object(DateTimeObject(value)))
}

fn optional<T: Into<Value>>(value: Option<T>) -> Value {
    value.map_or_else(none, Into::into)
}

fn crumb_value(crumb: &StorageCrumb) -> Value {
    object([
        ("name", Value::from(crumb.name.clone())),
        ("prefix", Value::from(crumb.prefix.clone())),
    ])
}

fn crumbs_value(crumbs: &[StorageCrumb]) -> Value {
    Value::from(crumbs.iter().map(crumb_value).collect::<Vec<Value>>())
}

fn entry_value(entry: &StorageEntry) -> Value {
    object([
        ("key", Value::from(entry.key.clone())),
        ("name", Value::from(entry.name.clone())),
        ("is_folder", Value::from(entry.is_folder)),
        ("size", optional(entry.size)),
        ("content_type", optional(entry.content_type.clone())),
        ("last_modified", instant(entry.last_modified)),
    ])
}

/// A listing as `storage.html` reads it.
fn listing_value(listing: &StorageListing) -> Value {
    object([
        ("prefix", Value::from(listing.prefix.clone())),
        (
            "entries",
            Value::from(
                listing
                    .entries
                    .iter()
                    .map(entry_value)
                    .collect::<Vec<Value>>(),
            ),
        ),
        ("crumbs", crumbs_value(&listing.crumbs)),
        ("page", Value::from(listing.page)),
        ("pages", Value::from(listing.pages)),
        ("total", Value::from(listing.total)),
    ])
}

/// An object as `storage_object.html` reads it.
fn view_value(view: &StorageObjectView) -> Value {
    object([
        ("key", Value::from(view.key.clone())),
        ("name", Value::from(view.name.clone())),
        ("folder", Value::from(view.folder.clone())),
        ("size", Value::from(view.size)),
        ("content_type", Value::from(view.content_type.clone())),
        ("etag", optional(view.etag.clone())),
        ("last_modified", instant(view.last_modified)),
        (
            "metadata",
            Value::from(
                view.metadata
                    .iter()
                    .map(|(name, value)| (name.clone(), Value::from(value.clone())))
                    .collect::<BTreeMap<String, Value>>(),
            ),
        ),
        ("preview", Value::from(view.preview.as_str())),
        ("text", optional(view.text.clone())),
        ("editable", Value::from(view.editable)),
        ("crumbs", crumbs_value(&view.crumbs)),
    ])
}

/// The service as the templates read it: `browser.read_only` and the
/// limits.
fn browser_value(browser: &StorageBrowserService) -> Value {
    object([
        ("read_only", Value::from(browser.read_only())),
        ("max_upload_bytes", Value::from(browser.max_upload_bytes())),
        ("max_text_bytes", Value::from(browser.max_text_bytes())),
    ])
}

fn storage_url<B: AdminAuthBackend>(state: &AdminState<B>) -> String {
    format!("{}/storage", state.prefix)
}

/// The browser, the principal and the sidebar of a storage route; `403`
/// when the principal may not open the browser.
async fn open<B: AdminAuthBackend>(
    state: &AdminState<B>,
    session: &AdminSession,
) -> Result<(B::Principal, Nav, StorageBrowserService), AdminError> {
    let (principal, nav) = state.resolve_principal(session).await?;
    require_surface(&nav, AdminSurface::Storage)?;
    let browser: StorageBrowserService = state.storage.clone().ok_or(AdminError::Internal)?;
    Ok((principal, nav, browser))
}

/// The context shared by both pages: Python's `chrome`.
fn chrome<B: AdminAuthBackend>(
    state: &AdminState<B>,
    session: &AdminSession,
    principal: &B::Principal,
    browser: &StorageBrowserService,
    flash: Option<String>,
    flash_cat: Option<&str>,
) -> Context {
    let mut context: Context = state.user_context(session, principal);
    context.extend([
        ("storage_url", Value::from(storage_url(state))),
        ("browser", browser_value(browser)),
        ("flash", Value::from(flash.unwrap_or_default())),
        (
            "flash_cat",
            Value::from(if flash_cat == Some("error") {
                "error"
            } else {
                "success"
            }),
        ),
    ]);
    context
}

/// A store failure that is not the operator's to fix: Python lets it
/// propagate as a `500`.
fn unexpected(error: &StorageBrowserError) -> AdminError {
    tracing::error!(%error, "admin storage browser failed");
    AdminError::Internal
}

/// `GET /storage`: one folder of the bucket, with the upload form.
async fn storage_list<B: AdminAuthBackend>(
    state: Arc<AdminState<B>>,
    incoming: Incoming,
    _params: Params,
) -> AdminResult {
    let session: AdminSession = state.require_session(&incoming.headers).await?;
    let params: ListQuery = query(&incoming)?;
    let (principal, nav, browser) = open(&state, &session).await?;
    let mut context: Context = chrome(
        &state,
        &session,
        &principal,
        &browser,
        params.flash,
        params.flash_cat.as_deref(),
    );
    match browser
        .browse(params.prefix.as_deref().unwrap_or_default(), params.page)
        .await
    {
        Ok(listing) => {
            context.insert("listing", listing_value(&listing));
            state.render(
                &incoming,
                "storage.html",
                context,
                StatusCode::OK,
                Some(&nav),
            )
        }
        Err(error) if error.is_refusal() => {
            context.extend([
                ("listing", none()),
                ("error", Value::from(error.to_string())),
            ]);
            state.render(
                &incoming,
                "storage.html",
                context,
                StatusCode::BAD_REQUEST,
                Some(&nav),
            )
        }
        Err(error) => Err(unexpected(&error)),
    }
}

/// `GET /storage/object`: one object's metadata, preview and edit forms.
async fn storage_object<B: AdminAuthBackend>(
    state: Arc<AdminState<B>>,
    incoming: Incoming,
    _params: Params,
) -> AdminResult {
    let session: AdminSession = state.require_session(&incoming.headers).await?;
    let params: ObjectQuery = query(&incoming)?;
    let (principal, nav, browser) = open(&state, &session).await?;
    let key: String = params.key.unwrap_or_default();
    let mut context: Context = chrome(
        &state,
        &session,
        &principal,
        &browser,
        params.flash,
        params.flash_cat.as_deref(),
    );
    context.insert("key", Value::from(key.clone()));
    let (status, item): (StatusCode, Result<StorageObjectView, String>) = match browser
        .describe(&key)
        .await
    {
        Ok(view) => (StatusCode::OK, Ok(view)),
        Err(StorageBrowserError::ObjectMissing(message)) => (StatusCode::NOT_FOUND, Err(message)),
        Err(StorageBrowserError::Refused(message)) => (StatusCode::BAD_REQUEST, Err(message)),
        Err(error) => return Err(unexpected(&error)),
    };
    match item {
        Ok(view) => context.insert("item", view_value(&view)),
        Err(message) => {
            context.insert("error", Value::from(message));
            context.insert("item", none())
        }
    };
    state.render(
        &incoming,
        "storage_object.html",
        context,
        status,
        Some(&nav),
    )
}

/// `GET /storage/raw`: an object's bytes for the preview or a download,
/// `inline` only for inline-safe types, `Range` honoured.
async fn storage_raw<B: AdminAuthBackend>(
    state: Arc<AdminState<B>>,
    incoming: Incoming,
    _params: Params,
) -> AdminResult {
    let session: AdminSession = state.require_session(&incoming.headers).await?;
    let params: RawQuery = query(&incoming)?;
    let (_, _, browser) = open(&state, &session).await?;
    let key: String = params.key.unwrap_or_default();
    check_storage_key(&key)
        .map_err(|error| AdminError::http(StatusCode::BAD_REQUEST, &error.to_string()))?;
    if !browser
        .exists(&key)
        .await
        .map_err(|error| unexpected(&error))?
    {
        return Err(AdminError::http(StatusCode::NOT_FOUND, "object not found"));
    }
    let options: DownloadOptions = DownloadOptions {
        request: Some(incoming.headers.clone()),
        bucket: browser.bucket().map(ToOwned::to_owned),
        filename: Some(key.rsplit('/').next().unwrap_or_default().to_owned()),
        as_attachment: params.download,
        cache_control: Some("private, no-store".to_owned()),
        ..DownloadOptions::default()
    };
    let response: Response = object_download_response(&**browser.client(), &key, options)
        .await
        .map_err(|error| {
            tracing::error!(%error, "admin storage download failed");
            AdminError::Internal
        })?;
    Ok(response)
}

/// A `303` back to a storage page carrying the query `params`.
fn storage_redirect<B: AdminAuthBackend>(
    state: &AdminState<B>,
    path: &str,
    params: &[(&str, String)],
) -> Response {
    let pairs: Vec<(String, String)> = params
        .iter()
        .map(|(name, value)| ((*name).to_owned(), value.clone()))
        .collect();
    redirect(&format!(
        "{}{path}?{}",
        storage_url(state),
        urlencode(&pairs)
    ))
}

/// The folder holding `key`: `""` for the root, else with a trailing `/`.
fn folder_of(key: &str) -> String {
    key.rsplit_once('/')
        .map(|(folder, _)| folder)
        .filter(|folder| !folder.is_empty())
        .map_or_else(String::new, |folder| format!("{folder}/"))
}

/// The `file` part of the form.
fn upload_file(incoming: &Incoming) -> Option<&UploadedFile> {
    incoming.files.iter().rev().find(|file| file.name == "file")
}

/// The form's `file` part (when `file`), its `overwrite` flag (when
/// `overwrite`) and its required text fields, else FastAPI's `422` listing
/// the problems in declaration order.
fn read_form(
    incoming: &Incoming,
    file: bool,
    overwrite: bool,
    names: &[&str],
) -> Result<(Option<UploadedFile>, bool, Vec<String>), AdminError> {
    let mut problems: Vec<Json> = Vec::new();
    let uploaded: Option<UploadedFile> = upload_file(incoming).cloned();
    if file && uploaded.is_none() {
        problems.push(AdminError::missing("body", "file"));
    }
    let mut flag: bool = false;
    if let Some(raw) = incoming.form_field("overwrite").filter(|_| overwrite) {
        match parse_input::<bool>(
            &Json::from(raw),
            &[Loc::from("body"), Loc::from("overwrite")],
        ) {
            Ok(value) => flag = value,
            Err(crate::ValidateError::Fields(items)) => problems.extend(
                items
                    .iter()
                    .map(|item| serde_json::to_value(item).unwrap_or(Json::Null)),
            ),
            Err(crate::ValidateError::App(_)) => return Err(AdminError::Internal),
        }
    }
    let values: Vec<String> = match incoming.require_form(names) {
        Ok(values) => values,
        Err(AdminError::Validation(items)) => {
            problems.extend(items);
            Vec::new()
        }
        Err(error) => return Err(error),
    };
    if problems.is_empty() {
        Ok((uploaded, flag, values))
    } else {
        Err(AdminError::Validation(problems))
    }
}

/// The checks every write makes before touching the store, in Python's
/// order: the principal and its surface, the CSRF token, then `403` on a
/// read-only browser.
async fn open_write<B: AdminAuthBackend>(
    state: &AdminState<B>,
    session: &AdminSession,
    csrf_token: &str,
) -> Result<StorageBrowserService, AdminError> {
    let (_, _, browser) = open(state, session).await?;
    AdminState::<B>::check_csrf(session, csrf_token)?;
    if browser.read_only() {
        return Err(AdminError::http(
            StatusCode::FORBIDDEN,
            "storage browser is read-only",
        ));
    }
    Ok(browser)
}

/// The redirect of a refused write, or the `500` of a store failure.
fn refused<B: AdminAuthBackend>(
    state: &AdminState<B>,
    error: &StorageBrowserError,
    path: &str,
    mut params: Vec<(&str, String)>,
) -> AdminResult {
    if !error.is_refusal() {
        return Err(unexpected(error));
    }
    params.extend([
        ("flash", error.to_string()),
        ("flash_cat", "error".to_owned()),
    ]);
    Ok(storage_redirect(state, path, &params))
}

/// Python's `_t(key, **params)`.
fn flash_text<B: AdminAuthBackend>(
    state: &AdminState<B>,
    key: &str,
    params: &[(&str, String)],
) -> String {
    crate::admin::i18n::admin_text(state.locale(), key, params)
}

/// `POST /storage/upload`: store an uploaded file in the current folder.
async fn storage_upload<B: AdminAuthBackend>(
    state: Arc<AdminState<B>>,
    incoming: Incoming,
    _params: Params,
) -> AdminResult {
    let session: AdminSession = state.require_session(&incoming.headers).await?;
    let (file, overwrite, mut values) = read_form(&incoming, true, true, &["csrf_token"])?;
    let file: UploadedFile = file.ok_or(AdminError::Internal)?;
    let browser: StorageBrowserService = open_write(&state, &session, &values.remove(0)).await?;
    let prefix: String = incoming.form_field("prefix").unwrap_or_default().to_owned();
    let typed: &str = crate::python::strip(incoming.form_field("name").unwrap_or_default());
    let name: &str = if typed.is_empty() {
        &file.filename
    } else {
        typed
    };
    match browser
        .upload(
            &prefix,
            name,
            file.bytes.clone(),
            file.content_type.as_deref(),
            overwrite,
        )
        .await
    {
        Ok(key) => {
            let flash: String =
                flash_text(&state, "storage.flash.uploaded", &[("key", key.clone())]);
            Ok(storage_redirect(
                &state,
                "/object",
                &[("key", key), ("flash", flash)],
            ))
        }
        Err(error) => refused(&state, &error, "", vec![("prefix", prefix)]),
    }
}

/// `POST /storage/object/replace`: overwrite an object with an uploaded
/// file.
async fn storage_replace<B: AdminAuthBackend>(
    state: Arc<AdminState<B>>,
    incoming: Incoming,
    _params: Params,
) -> AdminResult {
    let session: AdminSession = state.require_session(&incoming.headers).await?;
    let (file, _, values) = read_form(&incoming, true, false, &["key", "csrf_token"])?;
    let file: UploadedFile = file.ok_or(AdminError::Internal)?;
    let [key, csrf_token]: [String; 2] = values.try_into().map_err(|_| AdminError::Internal)?;
    let browser: StorageBrowserService = open_write(&state, &session, &csrf_token).await?;
    match browser
        .replace(
            &key,
            file.bytes.clone(),
            file.content_type.as_deref(),
            Some(file.filename.as_str()),
        )
        .await
    {
        Ok(()) => {
            let flash: String =
                flash_text(&state, "storage.flash.replaced", &[("key", key.clone())]);
            Ok(storage_redirect(
                &state,
                "/object",
                &[("key", key), ("flash", flash)],
            ))
        }
        Err(error) => refused(&state, &error, "/object", vec![("key", key)]),
    }
}

/// `POST /storage/object/edit`: save the text editor back to the object.
async fn storage_edit<B: AdminAuthBackend>(
    state: Arc<AdminState<B>>,
    incoming: Incoming,
    _params: Params,
) -> AdminResult {
    let session: AdminSession = state.require_session(&incoming.headers).await?;
    let (_, _, values) = read_form(&incoming, false, false, &["key", "csrf_token"])?;
    let [key, csrf_token]: [String; 2] = values.try_into().map_err(|_| AdminError::Internal)?;
    let browser: StorageBrowserService = open_write(&state, &session, &csrf_token).await?;
    let text: &str = incoming.form_field("text").unwrap_or_default();
    let etag: Option<&str> = incoming.form_field("etag").filter(|etag| !etag.is_empty());
    match browser.save_text(&key, text, etag).await {
        Ok(()) => {
            let flash: String = flash_text(&state, "storage.flash.saved", &[("key", key.clone())]);
            Ok(storage_redirect(
                &state,
                "/object",
                &[("key", key), ("flash", flash)],
            ))
        }
        Err(error) => refused(&state, &error, "/object", vec![("key", key)]),
    }
}

/// `POST /storage/object/rename`: move an object to another key.
async fn storage_rename<B: AdminAuthBackend>(
    state: Arc<AdminState<B>>,
    incoming: Incoming,
    _params: Params,
) -> AdminResult {
    let session: AdminSession = state.require_session(&incoming.headers).await?;
    let (_, _, values) = read_form(&incoming, false, false, &["key", "new_key", "csrf_token"])?;
    let [key, new_key, csrf_token]: [String; 3] =
        values.try_into().map_err(|_| AdminError::Internal)?;
    let browser: StorageBrowserService = open_write(&state, &session, &csrf_token).await?;
    match browser.rename(&key, &new_key).await {
        Ok(target) => {
            let flash: String = flash_text(
                &state,
                "storage.flash.moved",
                &[("key", key), ("target", target.clone())],
            );
            Ok(storage_redirect(
                &state,
                "/object",
                &[("key", target), ("flash", flash)],
            ))
        }
        Err(error) => refused(&state, &error, "/object", vec![("key", key)]),
    }
}

/// `POST /storage/object/delete`: delete an object and return to its
/// folder.
async fn storage_delete<B: AdminAuthBackend>(
    state: Arc<AdminState<B>>,
    incoming: Incoming,
    _params: Params,
) -> AdminResult {
    let session: AdminSession = state.require_session(&incoming.headers).await?;
    let (_, _, values) = read_form(&incoming, false, false, &["key", "csrf_token"])?;
    let [key, csrf_token]: [String; 2] = values.try_into().map_err(|_| AdminError::Internal)?;
    let browser: StorageBrowserService = open_write(&state, &session, &csrf_token).await?;
    let folder: String = folder_of(&key);
    match browser.delete(&key).await {
        Ok(()) => {
            let flash: String = flash_text(&state, "storage.flash.deleted", &[("key", key)]);
            Ok(storage_redirect(
                &state,
                "",
                &[("prefix", folder), ("flash", flash)],
            ))
        }
        Err(error) => refused(&state, &error, "", vec![("prefix", folder)]),
    }
}

/// The storage routes, mounted only when the router has a browser.
pub(super) fn routes<B: AdminAuthBackend>(prefix: &str, state: &Arc<AdminState<B>>) -> Router {
    if state.storage.is_none() {
        return Router::new();
    }
    Router::new()
        .route(
            &format!("{prefix}/storage"),
            get(endpoint(state, storage_list::<B>)),
        )
        .route(
            &format!("{prefix}/storage/object"),
            get(endpoint(state, storage_object::<B>)),
        )
        .route(
            &format!("{prefix}/storage/raw"),
            get(endpoint(state, storage_raw::<B>)),
        )
        .route(
            &format!("{prefix}/storage/upload"),
            post(endpoint(state, storage_upload::<B>)),
        )
        .route(
            &format!("{prefix}/storage/object/replace"),
            post(endpoint(state, storage_replace::<B>)),
        )
        .route(
            &format!("{prefix}/storage/object/edit"),
            post(endpoint(state, storage_edit::<B>)),
        )
        .route(
            &format!("{prefix}/storage/object/rename"),
            post(endpoint(state, storage_rename::<B>)),
        )
        .route(
            &format!("{prefix}/storage/object/delete"),
            post(endpoint(state, storage_delete::<B>)),
        )
}
