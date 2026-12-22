//! Stream a stored object as an HTTP download: Python's `storage/_download.py`
//! and the header helpers of `utils/download.py`.
//!
//! Every download answers on the API's own origin, so it carries
//! [`DEFAULT_STATIC_SECURITY_HEADERS`], and `inline` is granted only to a
//! type of [`INLINE_SAFE_MEDIA_TYPES`].

use std::fmt::Write;

use axum::body::Body;
use axum::http::{HeaderMap, HeaderName, HeaderValue, StatusCode};
use axum::response::Response;
use chrono::{DateTime, Utc};
use indexmap::IndexMap;

use super::error::StorageError;
use super::local::is_bare_media_type;
use super::stream::ObjectStream;
use crate::api::DeliberateStatus;
use crate::api::http_cache::{
    ByteRange, format_http_date, if_range_allows, is_not_modified, resolve_byte_range,
};
use crate::core::BoxFuture;
use crate::python::repr_str;

/// Headers stamped on every response that serves a stored file: Python's
/// `DEFAULT_STATIC_SECURITY_HEADERS`.
pub const DEFAULT_STATIC_SECURITY_HEADERS: [(&str, &str); 3] = [
    ("X-Content-Type-Options", "nosniff"),
    ("Content-Security-Policy", "default-src 'none'; sandbox"),
    ("Cross-Origin-Resource-Policy", "same-site"),
];

/// Media types a download may serve `inline`. SVG and HTML are left out on
/// purpose: they run script as a document of the API's origin.
pub const INLINE_SAFE_MEDIA_TYPES: [&str; 19] = [
    "application/pdf",
    "audio/aac",
    "audio/flac",
    "audio/mp4",
    "audio/mpeg",
    "audio/ogg",
    "audio/wav",
    "audio/webm",
    "audio/x-wav",
    "image/avif",
    "image/gif",
    "image/jpeg",
    "image/png",
    "image/webp",
    "text/plain",
    "video/mp4",
    "video/ogg",
    "video/quicktime",
    "video/webm",
];

/// Extension to media type for what Python's compiled `mimetypes` table
/// lacks. Ported from the `media-types` 10.1.0 package's `/etc/mime.types`,
/// as Python's `_KNOWN_MEDIA_TYPES`.
const KNOWN_MEDIA_TYPES: [(&str, &str); 7] = [
    (
        ".xlsx",
        "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
    ),
    (
        ".docx",
        "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
    ),
    (
        ".pptx",
        "application/vnd.openxmlformats-officedocument.presentationml.presentation",
    ),
    (".ods", "application/vnd.oasis.opendocument.spreadsheet"),
    (".odt", "application/vnd.oasis.opendocument.text"),
    (".ogg", "audio/ogg"),
    (".webp", "image/webp"),
];

/// Guess a file's media type from its name: the SDK's table first, then
/// Python's `mimetypes.guess_type` on its built-in table, whose compression
/// suffix is dropped (`a.tar.gz` is `application/x-tar`). `None` when
/// neither knows it.
#[must_use]
pub fn guess_media_type(filename: &str) -> Option<String> {
    let name: &str = filename.rsplit('/').next().unwrap_or(filename);
    let suffix: String = name
        .rfind('.')
        .filter(|index| name[..*index].chars().any(|character| character != '.'))
        .map(|index| name[index..].to_lowercase())
        .unwrap_or_default();
    KNOWN_MEDIA_TYPES
        .iter()
        .find(|(extension, _)| *extension == suffix)
        .map(|(_, media_type)| (*media_type).to_owned())
        .or_else(|| crate::mimetypes::guess_type(filename).0)
}

/// Whether `media_type` may be served `inline`: in the allowlist, compared
/// without parameters and case, and holding no comma or line break.
fn is_inline_safe(media_type: Option<&str>) -> bool {
    let Some(media_type) = media_type else {
        return false;
    };
    if media_type.contains([',', '\r', '\n']) {
        return false;
    }
    let essence: String = media_type
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_lowercase();
    INLINE_SAFE_MEDIA_TYPES.contains(&essence.as_str())
}

/// Python's `urllib.parse.quote(value, safe="")`.
fn quote_all(value: &str) -> String {
    let mut quoted: String = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || b"_.-~".contains(&byte) {
            quoted.push(char::from(byte));
        } else {
            let _ = write!(quoted, "%{byte:02X}");
        }
    }
    quoted
}

/// `PurePosixPath(value).name`.
fn path_name(value: &str) -> &str {
    value
        .split('/')
        .rfind(|part| !part.is_empty() && *part != ".")
        .unwrap_or_default()
}

/// Build an RFC 6266 `Content-Disposition`: Python's
/// `build_content_disposition`.
///
/// The name is untrusted: control characters are dropped and only its
/// basename is kept, with an ASCII `filename` fallback and a UTF-8
/// `filename*`. `as_attachment: false` yields `inline` only for an
/// inline-safe `media_type`.
///
/// ```
/// use tempest_rust_sdk::storage::build_content_disposition;
///
/// assert_eq!(
///     build_content_disposition("../relatório.pdf", false, Some("application/pdf")),
///     "inline; filename=\"relatrio.pdf\"; filename*=UTF-8''relat%C3%B3rio.pdf",
/// );
/// assert!(build_content_disposition("x.html", false, Some("text/html")).starts_with("attachment;"));
/// ```
#[must_use]
pub fn build_content_disposition(
    filename: &str,
    as_attachment: bool,
    media_type: Option<&str>,
) -> String {
    let disposition: &str = if !as_attachment && is_inline_safe(media_type) {
        "inline"
    } else {
        "attachment"
    };
    let sanitized: String = filename
        .chars()
        .filter(|character| {
            let code: u32 = u32::from(*character);
            !(code < 0x20 || (0x7F..=0x9F).contains(&code))
        })
        .collect();
    let safe_name: &str = match path_name(&sanitized) {
        "" => "download",
        name => name,
    };
    let mut fallback: String = safe_name
        .chars()
        .filter(char::is_ascii)
        .map(|character| match character {
            '\\' | '"' => '_',
            other => other,
        })
        .collect();
    if fallback.is_empty() {
        "download".clone_into(&mut fallback);
    }
    format!(
        "{disposition}; filename=\"{fallback}\"; filename*=UTF-8''{}",
        quote_all(safe_name)
    )
}

/// Build the S3 `response-*` overrides a download link signs: Python's
/// `download_overrides`.
///
/// Nothing is overridden unless asked. `Content-Disposition` is signed when
/// `filename` or `as_attachment` is given (`inline` only for an
/// inline-safe `media_type`; the name defaults to the key's basename).
///
/// ```
/// use tempest_rust_sdk::storage::download_overrides;
///
/// let overrides = download_overrides("docs/a.pdf", None, Some("application/pdf"), Some(false))?;
/// assert_eq!(
///     overrides["response-content-disposition"],
///     "inline; filename=\"a.pdf\"; filename*=UTF-8''a.pdf",
/// );
/// assert_eq!(overrides["response-content-type"], "application/pdf");
/// assert!(download_overrides("a", None, None, None)?.is_empty());
/// # Ok::<(), tempest_rust_sdk::storage::StorageError>(())
/// ```
///
/// # Errors
///
/// [`StorageError::Invalid`] when `media_type` is not a bare
/// `type/subtype`.
pub fn download_overrides(
    key: &str,
    filename: Option<&str>,
    media_type: Option<&str>,
    as_attachment: Option<bool>,
) -> Result<IndexMap<String, String>, StorageError> {
    if let Some(media_type) = media_type
        && !is_bare_media_type(media_type)
    {
        return Err(StorageError::Invalid(format!(
            "media_type must be type/subtype, got {}",
            repr_str(media_type)
        )));
    }
    let mut overrides: IndexMap<String, String> = IndexMap::new();
    if filename.is_some() || as_attachment.is_some() {
        let name: &str = filename
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| key.rsplit('/').next().unwrap_or(key));
        overrides.insert(
            "response-content-disposition".to_owned(),
            build_content_disposition(name, as_attachment.unwrap_or(true), media_type),
        );
    }
    if let Some(media_type) = media_type {
        overrides.insert("response-content-type".to_owned(), media_type.to_owned());
    }
    Ok(overrides)
}

/// What a store answers about one object without reading it: Python's
/// `ObjectStat`, without the `raw` `minio` object.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ObjectStat {
    /// Bucket the object lives in.
    pub bucket: String,
    /// Object key.
    pub key: String,
    /// Size in bytes (plaintext bytes for an encrypted object).
    pub size: u64,
    /// The `ETag`, quotes stripped.
    pub etag: Option<String>,
    /// MIME type recorded at upload.
    pub content_type: Option<String>,
    /// Last modification, in UTC.
    pub last_modified: Option<DateTime<Utc>>,
    /// User metadata.
    pub metadata: IndexMap<String, String>,
}

/// The options of [`DownloadableStore::stream_object`]: Python's keyword
/// arguments of `stream_object`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StreamOptions {
    /// Source bucket; `None` for the default.
    pub bucket: Option<String>,
    /// Bytes per chunk. Default 64 KiB.
    pub chunk_size: usize,
    /// First byte to read.
    pub offset: u64,
    /// Bytes to read from `offset`; `None` reads to the end.
    pub length: Option<u64>,
}

impl Default for StreamOptions {
    fn default() -> Self {
        Self {
            bucket: None,
            chunk_size: 64 * 1024,
            offset: 0,
            length: None,
        }
    }
}

/// The two reads [`object_download_response`] makes on a store: Python's
/// `DownloadableStore` protocol.
pub trait DownloadableStore: Send + Sync {
    /// Describe an object without reading it.
    fn stat_object<'a>(
        &'a self,
        key: &'a str,
        bucket: Option<&'a str>,
    ) -> BoxFuture<'a, Result<ObjectStat, StorageError>>;

    /// Open an object, or one byte range of it, as a chunk stream.
    fn stream_object<'a>(
        &'a self,
        key: &'a str,
        options: StreamOptions,
    ) -> BoxFuture<'a, Result<ObjectStream, StorageError>>;
}

/// The options of [`object_download_response`]: Python's keyword arguments.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DownloadOptions {
    /// The incoming request's headers: `Range`, `If-Range`,
    /// `If-None-Match` and `If-Modified-Since` are honoured. `None` always
    /// serves the whole object.
    pub request: Option<HeaderMap>,
    /// Source bucket; `None` for the default.
    pub bucket: Option<String>,
    /// Name presented to the client; default the key's basename.
    pub filename: Option<String>,
    /// Content type; default the stored one, then a guess from the name,
    /// then `application/octet-stream`.
    pub media_type: Option<String>,
    /// `true` (default) forces a download; `false` asks for `inline`,
    /// granted only for inline-safe types.
    pub as_attachment: bool,
    /// Bytes per streamed chunk. Default 64 KiB.
    pub chunk_size: usize,
    /// `Cache-Control` value, or none.
    pub cache_control: Option<String>,
    /// Extra response headers, in order.
    pub headers: Vec<(String, String)>,
}

impl Default for DownloadOptions {
    fn default() -> Self {
        Self {
            request: None,
            bucket: None,
            filename: None,
            media_type: None,
            as_attachment: true,
            chunk_size: 64 * 1024,
            cache_control: None,
            headers: Vec::new(),
        }
    }
}

/// Starlette's `media_type` on a response: a `text/*` type without a
/// charset gets `; charset=utf-8`.
fn content_type_header(media_type: &str) -> String {
    if media_type.starts_with("text/") && !media_type.to_lowercase().contains("charset=") {
        format!("{media_type}; charset=utf-8")
    } else {
        media_type.to_owned()
    }
}

fn set(headers: &mut HeaderMap, name: &str, value: &str) {
    if let (Ok(name), Ok(value)) = (
        HeaderName::try_from(name),
        HeaderValue::from_bytes(value.as_bytes()),
    ) {
        headers.insert(name, value);
    }
}

fn empty(status: StatusCode, headers: HeaderMap) -> Response {
    let mut response: Response = Response::new(Body::empty());
    *response.status_mut() = status;
    *response.headers_mut() = headers;
    response.extensions_mut().insert(DeliberateStatus);
    response
}

fn header<'h>(request: Option<&'h HeaderMap>, name: &str) -> Option<&'h str> {
    request?.get(name).and_then(|value| value.to_str().ok())
}

/// The headers every download answer carries: the caller's, the security
/// defaults, `Accept-Ranges`, the validators and `Cache-Control`.
fn base_headers(
    options: &DownloadOptions,
    etag: Option<&str>,
    last_modified: Option<DateTime<Utc>>,
) -> HeaderMap {
    let mut headers: HeaderMap = HeaderMap::new();
    for (name, value) in &options.headers {
        set(&mut headers, name, value);
    }
    for (name, value) in DEFAULT_STATIC_SECURITY_HEADERS {
        if !headers.contains_key(name) {
            set(&mut headers, name, value);
        }
    }
    set(&mut headers, "accept-ranges", "bytes");
    if let Some(etag) = etag {
        set(&mut headers, "etag", etag);
    }
    if let Some(last_modified) = last_modified {
        set(
            &mut headers,
            "last-modified",
            &format_http_date(last_modified),
        );
    }
    if let Some(cache_control) = &options.cache_control {
        set(&mut headers, "cache-control", cache_control);
    }
    headers
}

/// Stream `key` from `store` as a download: Python's
/// `object_download_response`, behind both stores' `download_response`.
///
/// Answers `304` when the validators match, `206` with `Content-Range` for
/// a satisfiable single range, `416` for one past the end, `200` otherwise;
/// always with the security headers, `Accept-Ranges`, the `ETag` and
/// `Last-Modified`.
///
/// # Errors
///
/// The [`StorageError`] of `stat_object` or of opening the stream: a
/// missing object, or an encrypted one whose first served block fails.
pub async fn object_download_response<S: DownloadableStore + ?Sized>(
    store: &S,
    key: &str,
    options: DownloadOptions,
) -> Result<Response, StorageError> {
    let stat: ObjectStat = store.stat_object(key, options.bucket.as_deref()).await?;
    let download_name: String = options
        .filename
        .clone()
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| key.rsplit('/').next().unwrap_or(key).to_owned());
    let media_type: String = options
        .media_type
        .clone()
        .filter(|media_type| !media_type.is_empty())
        .or_else(|| {
            stat.content_type
                .clone()
                .filter(|media_type| !media_type.is_empty())
        })
        .or_else(|| guess_media_type(&download_name))
        .unwrap_or_else(|| "application/octet-stream".to_owned());
    let etag: Option<String> = stat
        .etag
        .as_deref()
        .filter(|etag| !etag.is_empty())
        .map(|etag| format!("\"{etag}\""));
    let mut headers: HeaderMap = base_headers(&options, etag.as_deref(), stat.last_modified);
    let request: Option<&HeaderMap> = options.request.as_ref();
    let mut byte_range: Option<ByteRange> = None;
    if request.is_some() {
        if is_not_modified(
            header(request, "if-none-match"),
            header(request, "if-modified-since"),
            etag.as_deref(),
            stat.last_modified,
        ) {
            return Ok(empty(StatusCode::NOT_MODIFIED, headers));
        }
        if if_range_allows(
            header(request, "if-range"),
            etag.as_deref(),
            stat.last_modified,
        ) {
            match resolve_byte_range(header(request, "range"), stat.size) {
                Ok(range) => byte_range = range,
                Err(unsatisfiable) => {
                    set(
                        &mut headers,
                        "content-range",
                        &unsatisfiable.content_range(),
                    );
                    return Ok(empty(StatusCode::RANGE_NOT_SATISFIABLE, headers));
                }
            }
        }
    }
    set(
        &mut headers,
        "content-disposition",
        &build_content_disposition(&download_name, options.as_attachment, Some(&media_type)),
    );
    let mut stream_options: StreamOptions = StreamOptions {
        bucket: options.bucket.clone(),
        chunk_size: options.chunk_size,
        ..StreamOptions::default()
    };
    let status: StatusCode = if let Some(range) = byte_range {
        set(&mut headers, "content-range", &range.content_range());
        set(&mut headers, "content-length", &range.length().to_string());
        stream_options.offset = range.start;
        stream_options.length = Some(range.length());
        StatusCode::PARTIAL_CONTENT
    } else {
        if stat.size > 0 {
            set(&mut headers, "content-length", &stat.size.to_string());
        }
        StatusCode::OK
    };
    let body: ObjectStream = store.stream_object(key, stream_options).await?;
    set(
        &mut headers,
        "content-type",
        &content_type_header(&media_type),
    );
    let mut response: Response = Response::new(body.into_body());
    *response.status_mut() = status;
    *response.headers_mut() = headers;
    Ok(response)
}
