//! The routes that serve the signed links of a local store: Python's
//! `storage/local_router.py`.
//!
//! Neither route checks who the caller is: the code that handed out the
//! link already authorized them, and the signature is the capability. Merge
//! the router at the **app root**: the signature covers the path the app
//! sees, and the routes already carry the client's `route_prefix`.

use axum::Router;
use axum::body::{Body, Bytes};
use axum::extract::multipart::{Field, Multipart};
use axum::extract::{FromRequest, OriginalUri, Path, Request};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::Response;
use axum::routing::get;
use indexmap::IndexMap;

use super::download::DownloadOptions;
use super::error::StorageError;
use super::local::{
    LOCAL_GET_LINK_PARAMS, LOCAL_POST_LINK_PARAMS, LOCAL_STORAGE_GET_PURPOSE,
    LOCAL_STORAGE_POST_PURPOSE, LOCAL_STORAGE_PUT_PURPOSE, LocalObjectStorageClient,
    POST_FILE_FIELD, WriteStreamOptions,
};
use crate::api::client_error_code;
use crate::exceptions::{
    AppError, FileTooSmallException, InvalidSignedUrlException, NotFoundException,
};
use crate::schemas::input::query_pairs;

/// Room the multipart framing and form fields get on top of `max_bytes`:
/// a `Content-Length` above `max_bytes` plus this is refused before the form
/// is read.
pub const POST_FORM_OVERHEAD_BYTES: u64 = 64 * 1024;

/// Most non-file fields a form upload may carry.
pub const POST_FORM_MAX_FIELDS: usize = 32;

/// Options of [`make_local_storage_router`]: Python's keyword arguments.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalStorageRouterOptions {
    /// `true` makes downloads save as a file; `false` (default) shows
    /// inline-safe types (images, PDF) in the browser, what an `<img src>`
    /// needs.
    pub as_attachment: bool,
    /// `Cache-Control` of downloads. Default `"private, no-store"`: the link
    /// is a short-lived capability. `None` sends none.
    pub cache_control: Option<String>,
}

impl Default for LocalStorageRouterOptions {
    fn default() -> Self {
        Self {
            as_attachment: false,
            cache_control: Some("private, no-store".to_owned()),
        }
    }
}

fn object_not_found() -> AppError {
    NotFoundException {
        message: Some("Object not found".to_owned()),
        ..NotFoundException::default()
    }
    .into()
}

fn into_app_error(error: StorageError) -> AppError {
    match error {
        StorageError::NotFound(_) => object_not_found(),
        other => other.into(),
    }
}

/// Refuse, as `404`, a bucket or key the client would refuse.
fn validated(client: &LocalObjectStorageClient, bucket: &str, key: &str) -> Result<(), AppError> {
    client
        .object_path(key, Some(bucket))
        .map(|_| ())
        .map_err(|_| object_not_found())
}

/// A declared `Content-Length` above `limit`; Python's `isdigit()` check.
fn declared_above(headers: &HeaderMap, limit: u64) -> bool {
    headers
        .get(header::CONTENT_LENGTH)
        .and_then(|value| value.to_str().ok())
        .filter(|value| !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit()))
        .is_some_and(|value| {
            value
                .parse::<u64>()
                .map_or(true, |declared| declared > limit)
        })
}

/// An integer limit the signature vouched for.
fn bound_int(params: &IndexMap<String, String>, name: &str) -> Result<u64, AppError> {
    params
        .get(name)
        .filter(|raw| !raw.is_empty() && raw.bytes().all(|byte| byte.is_ascii_digit()))
        .and_then(|raw| raw.parse().ok())
        .ok_or_else(|| InvalidSignedUrlException.into())
}

fn header_text(headers: &HeaderMap, name: header::HeaderName) -> Option<&str> {
    headers.get(name).and_then(|value| value.to_str().ok())
}

fn etag_response(status: StatusCode, etag: &str, empty_length: bool) -> Response {
    let mut response: Response = Response::new(Body::empty());
    *response.status_mut() = status;
    if empty_length {
        response
            .headers_mut()
            .insert(header::CONTENT_LENGTH, HeaderValue::from_static("0"));
    }
    if let Ok(value) = HeaderValue::from_str(&format!("\"{etag}\"")) {
        response.headers_mut().insert(header::ETAG, value);
    }
    response
}

async fn download(
    client: LocalObjectStorageClient,
    options: LocalStorageRouterOptions,
    uri: OriginalUri,
    headers: HeaderMap,
    (bucket, key): (String, String),
) -> Result<Response, AppError> {
    let params: IndexMap<String, String> =
        client.verify_link(&uri.0, LOCAL_STORAGE_GET_PURPOSE, &LOCAL_GET_LINK_PARAMS)?;
    validated(&client, &bucket, &key)?;
    let as_attachment: bool = params
        .get("disposition")
        .map_or(options.as_attachment, |disposition| disposition != "inline");
    client
        .download_response(
            &key,
            DownloadOptions {
                request: Some(headers),
                bucket: Some(bucket),
                filename: params.get("filename").cloned(),
                media_type: params.get("media_type").cloned(),
                as_attachment,
                cache_control: options.cache_control,
                ..DownloadOptions::default()
            },
        )
        .await
        .map_err(into_app_error)
}

async fn upload(
    client: LocalObjectStorageClient,
    uri: OriginalUri,
    request: Request,
    (bucket, key): (String, String),
) -> Result<Response, AppError> {
    client.verify_link(&uri.0, LOCAL_STORAGE_PUT_PURPOSE, &[])?;
    validated(&client, &bucket, &key)?;
    let max_bytes: u64 = client.max_upload_bytes();
    if declared_above(request.headers(), max_bytes) {
        return Err(StorageError::too_large(max_bytes).into());
    }
    let content_type: String = header_text(request.headers(), header::CONTENT_TYPE)
        .unwrap_or("application/octet-stream")
        .to_owned();
    let etag: String = client
        .write_stream(
            &key,
            request.into_body(),
            WriteStreamOptions {
                bucket: Some(bucket),
                content_type,
                max_bytes: Some(max_bytes),
                ..WriteStreamOptions::default()
            },
        )
        .await
        .map_err(into_app_error)?;
    Ok(etag_response(StatusCode::OK, &etag, true))
}

/// One value of the posted form: Starlette's `str` or `UploadFile`.
enum FormValue {
    Text(String),
    File(PostedFile),
}

/// A file part: its size, its first bytes (up to the cap plus one) and its
/// content type.
struct PostedFile {
    size: u64,
    data: Vec<u8>,
    content_type: Option<String>,
}

/// The posted form, the last value of each name winning, as Starlette's
/// `FormData.get`.
type PostedForm = IndexMap<String, FormValue>;

fn bad_form(message: &str) -> AppError {
    AppError {
        status_code: 400,
        code: client_error_code(400),
        message: message.to_owned(),
        ..AppError::default()
    }
}

async fn read_file(mut field: Field<'_>, keep: u64) -> Result<PostedFile, AppError> {
    let content_type: Option<String> = field
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .map(ToOwned::to_owned);
    let mut file: PostedFile = PostedFile {
        size: 0,
        data: Vec::new(),
        content_type,
    };
    while let Some(chunk) = field
        .chunk()
        .await
        .map_err(|error| bad_form(&error.body_text()))?
    {
        file.size += chunk.len() as u64;
        let room: usize =
            usize::try_from(keep.saturating_sub(file.data.len() as u64)).unwrap_or(usize::MAX);
        file.data.extend_from_slice(&chunk[..chunk.len().min(room)]);
    }
    Ok(file)
}

/// Starlette's `request.form(max_files=1, max_fields=32)`: a
/// `multipart/form-data` or urlencoded body, any other type an empty form.
async fn read_form(request: Request, keep: u64) -> Result<PostedForm, AppError> {
    let content_type: String = header_text(request.headers(), header::CONTENT_TYPE)
        .unwrap_or_default()
        .to_ascii_lowercase();
    let mut form: PostedForm = PostedForm::new();
    if content_type.starts_with("application/x-www-form-urlencoded") {
        let body: Bytes = axum::body::to_bytes(request.into_body(), usize::MAX)
            .await
            .map_err(|_| bad_form("There was an error parsing the body"))?;
        for (name, value) in query_pairs(&String::from_utf8_lossy(&body)) {
            form.insert(name, FormValue::Text(value));
        }
        return Ok(form);
    }
    if !content_type.starts_with("multipart/form-data") {
        return Ok(form);
    }
    let mut multipart: Multipart = Multipart::from_request(request, &())
        .await
        .map_err(|error| bad_form(&error.body_text()))?;
    let (mut files, mut fields): (usize, usize) = (0, 0);
    while let Some(field) = multipart
        .next_field()
        .await
        .map_err(|error| bad_form(&error.body_text()))?
    {
        let name: String = field.name().unwrap_or_default().to_owned();
        let value: FormValue = if field.file_name().is_some() {
            files += 1;
            if files > 1 {
                return Err(bad_form("Too many files. Maximum number of files is 1."));
            }
            FormValue::File(read_file(field, keep).await?)
        } else {
            fields += 1;
            if fields > POST_FORM_MAX_FIELDS {
                return Err(bad_form(&format!(
                    "Too many fields. Maximum number of fields is {POST_FORM_MAX_FIELDS}."
                )));
            }
            FormValue::Text(
                field
                    .text()
                    .await
                    .map_err(|error| bad_form(&error.body_text()))?,
            )
        };
        form.insert(name, value);
    }
    Ok(form)
}

async fn post(
    client: LocalObjectStorageClient,
    uri: OriginalUri,
    request: Request,
    (bucket, key): (String, String),
) -> Result<Response, AppError> {
    let params: IndexMap<String, String> =
        client.verify_link(&uri.0, LOCAL_STORAGE_POST_PURPOSE, &LOCAL_POST_LINK_PARAMS)?;
    validated(&client, &bucket, &key)?;
    let max_bytes: u64 = bound_int(&params, "max_bytes")?;
    let min_bytes: u64 = bound_int(&params, "min_bytes")?;
    if declared_above(
        request.headers(),
        max_bytes.saturating_add(POST_FORM_OVERHEAD_BYTES),
    ) {
        return Err(StorageError::too_large(max_bytes).into());
    }
    let mut form: PostedForm = read_form(request, max_bytes.saturating_add(1)).await?;
    match form.get("key") {
        Some(FormValue::Text(sent)) if *sent == key => {}
        None => {}
        Some(_) => return Err(InvalidSignedUrlException.into()),
    }
    let sent_type: Option<String> = match form.get("Content-Type") {
        Some(FormValue::Text(sent)) => Some(sent.clone()),
        _ => None,
    };
    if let Some(expected) = params.get("content_type")
        && !matches!(form.get("Content-Type"), Some(FormValue::Text(sent)) if sent == expected)
    {
        return Err(InvalidSignedUrlException.into());
    }
    let Some(FormValue::File(file)) = form.shift_remove(POST_FILE_FIELD) else {
        return Err(InvalidSignedUrlException.into());
    };
    if file.size > max_bytes {
        return Err(StorageError::too_large(max_bytes).into());
    }
    if file.size < min_bytes {
        let mut exception: FileTooSmallException = FileTooSmallException::default();
        exception
            .details
            .insert("min_size_bytes".to_owned(), min_bytes.into());
        return Err(exception.into());
    }
    let content_type: String = sent_type
        .or(file.content_type)
        .filter(|content_type| !content_type.is_empty())
        .unwrap_or_else(|| "application/octet-stream".to_owned());
    let etag: String = client
        .write_stream(
            &key,
            Body::from(file.data),
            WriteStreamOptions {
                bucket: Some(bucket),
                content_type,
                max_bytes: Some(max_bytes),
                ..WriteStreamOptions::default()
            },
        )
        .await
        .map_err(into_app_error)?;
    Ok(etag_response(StatusCode::NO_CONTENT, &etag, false))
}

/// Build the `GET`/`PUT`/`POST` routes of a local store's signed links:
/// Python's `make_local_storage_router`.
///
/// - `GET {route_prefix}/{bucket}/{*key}` verifies a download signature and
///   streams the object with its stored type, honouring `Range` and the
///   validators (`206`/`304`/`416`); a missing object is `404 NOT_FOUND`.
/// - `PUT` verifies an upload signature and stores the raw body with the
///   request's `Content-Type`, capped at `max_upload_bytes`
///   (`413 FILE_TOO_LARGE`); success is `200` with the `ETag`.
/// - `POST` answers a `presigned_post_policy` form: the file must fit the
///   signed range (`413`/`400 FILE_TOO_SMALL`) and the `key` and
///   `Content-Type` fields must match (`403`); success is `204` with the
///   `ETag`.
///
/// A tampered or wrong-purpose link is `403 SIGNED_URL_INVALID`, an expired
/// one `403 SIGNED_URL_EXPIRED`. Wrap the app with the exception handlers
/// for the envelope.
///
/// ```
/// use axum::Router;
/// use tempest_rust_sdk::storage::{
///     LocalObjectStorageClient, LocalStorageOptions, LocalStorageRouterOptions,
///     make_local_storage_router,
/// };
///
/// let client = LocalObjectStorageClient::new(
///     std::env::temp_dir().join("tempest-doc-router"),
///     "https://api.example.com",
///     "s3cret",
///     LocalStorageOptions::default(),
/// )
/// .unwrap();
/// let app: Router = Router::new().merge(make_local_storage_router(&client, LocalStorageRouterOptions::default()));
/// ```
pub fn make_local_storage_router(
    client: &LocalObjectStorageClient,
    options: LocalStorageRouterOptions,
) -> Router {
    let route: String = format!("{}/{{bucket}}/{{*key}}", client.route_prefix());
    let (for_get, for_put, for_post): (
        LocalObjectStorageClient,
        LocalObjectStorageClient,
        LocalObjectStorageClient,
    ) = (client.clone(), client.clone(), client.clone());
    Router::new().route(
        &route,
        get(
            move |uri: OriginalUri, headers: HeaderMap, Path(path): Path<(String, String)>| {
                download(for_get.clone(), options.clone(), uri, headers, path)
            },
        )
        .put(
            move |uri: OriginalUri, Path(path): Path<(String, String)>, request: Request| {
                upload(for_put.clone(), uri, request, path)
            },
        )
        .post(
            move |uri: OriginalUri, Path(path): Path<(String, String)>, request: Request| {
                post(for_post.clone(), uri, request, path)
            },
        ),
    )
}
