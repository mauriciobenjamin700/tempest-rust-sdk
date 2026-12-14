//! The files of `upload_fields`: storing a submission's uploads and the
//! download route. Python's `_save_uploads`, `_upload_refusal`,
//! `_uploaded_keys`, `_discard_uploads` (`_router_records.py`) and
//! `upload_download` (`_routes_detail.py`).

use std::path::Path;
use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::http::header::{ACCEPT_RANGES, CONTENT_DISPOSITION, CONTENT_LENGTH, CONTENT_TYPE};
use axum::http::{HeaderValue, StatusCode};
use axum::response::Response;
use axum::routing::get;
use chrono::TimeDelta;
use indexmap::IndexMap;

use super::{AdminError, AdminResult, AdminState, Incoming, Params, endpoint, param, redirect};
use crate::admin::auth::AdminAuthBackend;
use crate::admin::config::AdminModel;
use crate::admin::entity::{AdminRow, identity_value};
use crate::admin::i18n::admin_text;
use crate::admin::session::AdminSession;
use crate::admin::site::AdminPermission;
use crate::admin::upload::{SNIFFABLE_MIMETYPES, UploadStorage, sniff_mime};
use crate::admin::value::AdminValue;

/// Bytes of an upload the type check reads: Python's `_UPLOAD_CHUNK_BYTES`.
const UPLOAD_CHUNK_BYTES: usize = 1024 * 1024;

/// Python's `Path(filename).suffix`: the last `.ext` of the final
/// component, empty for a dotfile or a trailing dot.
fn suffix(filename: &str) -> &str {
    let name: &str = filename.rsplit('/').next().unwrap_or_default();
    match name.rfind('.') {
        Some(index) if index > 0 && index < name.len() - 1 => &name[index..],
        _ => "",
    }
}

/// Why `accept` refuses a file declared as `content_type` whose first
/// bytes are `head`, or `None` when it takes it: Python's
/// `_upload_refusal`.
fn upload_refusal(
    accept: Option<&Vec<String>>,
    content_type: &str,
    head: &[u8],
    locale: &str,
) -> Option<String> {
    let accept: &Vec<String> = accept?;
    let message = || {
        admin_text(
            locale,
            "form.error.upload_type",
            &[("types", accept.join(", "))],
        )
    };
    let declared: String = content_type
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_lowercase();
    if !accept.contains(&declared) {
        return Some(message());
    }
    let sniffable: bool = accept
        .iter()
        .any(|kind| SNIFFABLE_MIMETYPES.contains(&kind.as_str()));
    if sniffable
        && !sniff_mime(head).is_some_and(|sniffed| accept.iter().any(|kind| kind == sniffed))
    {
        return Some(message());
    }
    None
}

/// The storage of an admin with `upload_fields`, which the config
/// guarantees.
fn storage(admin: &AdminModel) -> Result<&Arc<dyn UploadStorage>, AdminError> {
    admin
        .options
        .upload_storage
        .as_ref()
        .ok_or(AdminError::Internal)
}

/// Store each posted upload, write its key into `data` and its errors
/// into `errors`, and answer the keys stored: Python's `_save_uploads`
/// followed by `_uploaded_keys`.
///
/// An edit stores nothing once `errors` holds anything, as Python's edit
/// route calls `_save_uploads` only then; a create always runs it.
/// A field with no file keeps its value (an edit keeps the stored key);
/// on create a missing file for a `NOT NULL` column is a required-field
/// error. A field in `upload_accept` is checked before anything is
/// written; a refused file is a field error and is never stored. The key
/// is `{slug}/{field}/{uuid hex}{suffix}`, the uuid drawn from the
/// router's `uuid_factory`.
pub(super) async fn save_uploads<B: AdminAuthBackend>(
    state: &AdminState<B>,
    admin: &AdminModel,
    incoming: &Incoming,
    data: &mut Vec<(String, AdminValue)>,
    errors: &mut IndexMap<String, String>,
    creating: bool,
) -> Result<Vec<String>, AdminError> {
    if !creating && !errors.is_empty() {
        return Ok(uploaded_keys(admin, data));
    }
    let mut found: IndexMap<String, String> = IndexMap::new();
    for name in &admin.options.upload_fields {
        let upload = incoming
            .files
            .iter()
            .rev()
            .find(|file| &file.name == name)
            .filter(|file| !file.filename.is_empty());
        let Some(upload) = upload else {
            if creating && admin.column(name).is_some_and(|column| !column.nullable) {
                found.insert(
                    name.clone(),
                    admin_text(state.locale(), "form.error.required", &[]),
                );
            }
            continue;
        };
        let content_type: &str = upload
            .content_type
            .as_deref()
            .filter(|kind| !kind.is_empty())
            .unwrap_or("application/octet-stream");
        let head: &[u8] = &upload.bytes[..upload.bytes.len().min(UPLOAD_CHUNK_BYTES)];
        if let Some(refusal) = upload_refusal(
            admin.options.upload_accept.get(name),
            content_type,
            head,
            state.locale(),
        ) {
            found.insert(name.clone(), refusal);
            continue;
        }
        let key: String = format!(
            "{}/{name}/{}{}",
            admin.get_slug(),
            (state.uuid_factory)().simple(),
            suffix(&upload.filename)
        );
        let stored = storage(admin)?
            .write_stream(&key, upload.bytes.clone(), content_type)
            .await
            .map_err(|error| {
                tracing::error!(%error, key, "admin could not store an upload");
                AdminError::Internal
            })?;
        data.retain(|(field, _)| field != name);
        data.push((name.clone(), AdminValue::Text(stored.key)));
    }
    errors.extend(found);
    Ok(uploaded_keys(admin, data))
}

/// The keys [`save_uploads`] just wrote into `data`: Python's
/// `_uploaded_keys`.
fn uploaded_keys(admin: &AdminModel, data: &[(String, AdminValue)]) -> Vec<String> {
    admin
        .options
        .upload_fields
        .iter()
        .filter_map(|name| {
            data.iter()
                .find(|(field, value)| field == name && value.is_truthy())
                .map(|(_, value)| value.python_str())
        })
        .collect()
}

/// Delete the files of a submission that was then refused: Python's
/// `_discard_uploads`. Best effort; a failed delete is logged.
pub(super) async fn discard_uploads(admin: &AdminModel, keys: &[String]) {
    let Some(storage) = admin.options.upload_storage.as_ref() else {
        return;
    };
    for key in keys {
        if let Err(error) = storage.delete(key).await {
            tracing::error!(%error, key, "admin could not delete orphan upload");
        }
    }
}

/// Python's `FileResponse(path, filename=path.name)` with `nosniff`: the
/// file as an attachment, typed from its name. Starlette's `etag` and
/// `last-modified` are left out.
async fn file_response(path: &Path) -> Result<Response, AdminError> {
    let bytes: Vec<u8> = tokio::fs::read(path)
        .await
        .map_err(|_| AdminError::Internal)?;
    let filename: String = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let mut media_type: String = crate::mimetypes::guess_type(&filename)
        .0
        .unwrap_or_else(|| "text/plain".to_owned());
    if media_type.starts_with("text/") {
        media_type.push_str("; charset=utf-8");
    }
    let quoted: String = crate::python::quote(&filename, b"/");
    let disposition: String = if quoted == filename {
        format!("attachment; filename=\"{filename}\"")
    } else {
        format!("attachment; filename*=utf-8''{quoted}")
    };
    let length: usize = bytes.len();
    let mut response: Response = Response::new(Body::from(bytes));
    let headers = response.headers_mut();
    for (name, value) in [
        (CONTENT_TYPE, media_type),
        (CONTENT_DISPOSITION, disposition),
        (CONTENT_LENGTH, length.to_string()),
        (ACCEPT_RANGES, "bytes".to_owned()),
    ] {
        if let Ok(value) = HeaderValue::from_str(&value) {
            headers.insert(name, value);
        }
    }
    headers.insert(
        "x-content-type-options",
        HeaderValue::from_static("nosniff"),
    );
    Ok(response)
}

/// `GET {prefix}/m/{slug}/{identity}/upload/{field}`: the file an upload
/// field of one row points at. Python's `upload_download`.
///
/// A temporary URL (S3) or else a permanent link answers `303` to it; a
/// disk backend streams the file. `404` for an unknown admin or field, a
/// row out of reach or with no file, and a backend that serves neither.
async fn upload_download<B: AdminAuthBackend>(
    state: Arc<AdminState<B>>,
    incoming: Incoming,
    params: Params,
) -> AdminResult {
    let session: AdminSession = state.require_session(&incoming.headers).await?;
    let slug: &str = param(&params, "slug");
    let identity: &str = param(&params, "identity");
    let field: &str = param(&params, "field");
    let admin: &AdminModel = state
        .site
        .get(slug)
        .filter(|admin| admin.options.upload_fields.iter().any(|name| name == field))
        .ok_or_else(|| AdminError::http(StatusCode::NOT_FOUND, "unknown upload field"))?;
    let (principal, _) = state.resolve_principal(&session).await?;
    state.require_access(&principal, admin, AdminPermission::View)?;
    let row: Option<AdminRow> = admin
        .entity()
        .find(
            &state.db,
            &admin.options.identity_field,
            identity_value(identity),
            state.scope_for(&principal, admin),
        )
        .await?;
    let key: String = row
        .as_ref()
        .and_then(|row| row.get(field))
        .filter(|value| value.is_truthy())
        .map(AdminValue::python_str)
        .ok_or_else(|| AdminError::http(StatusCode::NOT_FOUND, "no file"))?;
    let storage: &Arc<dyn UploadStorage> = storage(admin)?;
    let failed = |error: crate::core::BoxError| {
        tracing::error!(%error, key, "admin could not link an upload");
        AdminError::Internal
    };
    let mut url: Option<String> = storage
        .presigned_url(&key, TimeDelta::hours(1))
        .await
        .map_err(failed)?
        .filter(|url| !url.is_empty());
    if url.is_none() {
        url = storage
            .web_view_link(&key)
            .await
            .map_err(failed)?
            .filter(|url| !url.is_empty());
    }
    if let Some(url) = url {
        return Ok(redirect(&url));
    }
    if let Some(path) = storage.local_path(&key)
        && tokio::fs::metadata(&path)
            .await
            .is_ok_and(|meta| meta.is_file())
    {
        return file_response(&path).await;
    }
    Err(AdminError::http(
        StatusCode::NOT_FOUND,
        "file not available",
    ))
}

/// The upload routes.
pub(super) fn routes<B: AdminAuthBackend>(prefix: &str, state: &Arc<AdminState<B>>) -> Router {
    Router::new().route(
        &format!("{prefix}/m/{{slug}}/{{identity}}/upload/{{field}}"),
        get(endpoint(state, upload_download::<B>)),
    )
}

#[cfg(test)]
mod tests {
    use axum::body::to_bytes;

    use super::{file_response, suffix, upload_refusal};

    #[tokio::test]
    async fn a_local_file_is_an_attachment() {
        let dir: std::path::PathBuf =
            std::env::temp_dir().join(format!("tempest-download-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).expect("dir");
        let path: std::path::PathBuf = dir.join("note one.txt");
        std::fs::write(&path, b"hello").expect("file");
        let Ok(response) = file_response(&path).await else {
            panic!("the file is served");
        };
        let headers = response.headers();
        assert_eq!(headers["content-type"], "text/plain; charset=utf-8");
        assert_eq!(
            headers["content-disposition"],
            "attachment; filename*=utf-8''note%20one.txt"
        );
        assert_eq!(headers["x-content-type-options"], "nosniff");
        let body = to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("body");
        assert_eq!(&body[..], b"hello");
        std::fs::remove_dir_all(dir).expect("cleanup");
    }

    #[test]
    fn the_suffix_is_python_path_suffix() {
        assert_eq!(suffix("receipt.pdf"), ".pdf");
        assert_eq!(suffix("a.tar.gz"), ".gz");
        assert_eq!(suffix(".bashrc"), "");
        assert_eq!(suffix("dir/name"), "");
    }

    #[test]
    fn a_sniffable_type_must_match_the_bytes() {
        let pdf: Vec<String> = vec!["application/pdf".to_owned()];
        assert_eq!(
            upload_refusal(Some(&pdf), "application/pdf", b"%PDF-1.4", "en"),
            None
        );
        assert!(upload_refusal(Some(&pdf), "application/pdf", b"hello", "en").is_some());
        assert!(upload_refusal(Some(&pdf), "text/plain", b"%PDF-1.4", "en").is_some());
        assert_eq!(upload_refusal(None, "text/plain", b"x", "en"), None);
    }
}
