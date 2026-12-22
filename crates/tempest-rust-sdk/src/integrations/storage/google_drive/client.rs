//! An async client for the Drive API v3 calls an upload backend needs:
//! `files.list`, `files.get`, `files.delete`, and `files.create` /
//! `files.update` through the **resumable** upload protocol
//! (<https://developers.google.com/workspace/drive/api/guides/manage-uploads#resumable>).
//!
//! The upload streams in pieces of a multiple of 256 KiB. Each piece that is
//! not the last says `Content-Range: bytes <first>-<last>/*`; the server
//! answers `308` with a `Range: bytes=0-<n>` header naming what it kept, and
//! the next piece starts right after it. The client reads one piece ahead,
//! so the last `PUT` always carries bytes **and** the total: an empty
//! `bytes */<total>` is also the protocol's status query. The only empty
//! closing `PUT` is the zero-byte file's `bytes */0`.
//!
//! A `429`/`5xx`, a rate-limit `403` or a transport error is retried with
//! exponential backoff, or after the `Retry-After` seconds of a
//! `429`/`503`, up to `max_retries` times. On a piece, the client first asks
//! the session how much it holds; the stream already sent is never replayed.

use std::fmt;
use std::pin::Pin;
use std::sync::Arc;

use axum::body::Bytes;
use axum::http::{HeaderMap, Method};
use indexmap::IndexMap;
use serde_json::{Map, Value};

use super::auth::{AccessTokenProvider, REDACTION};
use super::error::{GoogleDriveConfigError, GoogleDriveError};
use crate::core::BoxError;
use crate::exceptions::GoogleDriveException;
use crate::http_client::{
    HttpClient, HttpClientError, HttpResponse, RequestBody, RequestContent, RequestOptions,
};
use crate::python::{parse_float, quote, str_value, strip};
use crate::retry::{Sleep, seconds, tokio_sleep};

/// Base URL of the Drive API v3 metadata endpoints.
pub const DRIVE_API_BASE_URL: &str = "https://www.googleapis.com/drive/v3";

/// Base URL of the Drive API v3 media upload endpoints.
pub const DRIVE_UPLOAD_BASE_URL: &str = "https://www.googleapis.com/upload/drive/v3";

/// Every piece but the last must be a multiple of this (256 KiB).
pub const UPLOAD_CHUNK_GRANULARITY: usize = 256 * 1024;

/// Default piece size of a resumable upload: 8 MiB.
pub const DEFAULT_UPLOAD_CHUNK_SIZE: usize = 32 * UPLOAD_CHUNK_GRANULARITY;

/// How many times one request or one piece is retried on a transient error.
pub const DEFAULT_MAX_RETRIES: u32 = 5;

/// Statuses retried with backoff; every other error but a rate-limit `403`
/// is final.
pub const RETRYABLE_STATUSES: [u16; 5] = [429, 500, 502, 503, 504];

/// `error.errors[].reason` values that make a `403` retryable: how Drive
/// reports per-user and per-project quota.
pub const RATE_LIMIT_REASONS: [&str; 2] = ["rateLimitExceeded", "userRateLimitExceeded"];

/// Statuses whose `Retry-After` (in seconds) replaces the backoff delay.
pub const RETRY_AFTER_STATUSES: [u16; 2] = [429, 503];

/// `reason` of the error raised when a resumable session answers `404`.
pub const UPLOAD_SESSION_NOT_FOUND_REASON: &str = "upload_session_not_found";

/// The `fields` mask requested for every file resource.
pub const FILE_FIELDS: &str = "id,name,mimeType,size,webViewLink,appProperties";

/// Status of a resumable session that has not received the whole file yet.
pub const RESUME_INCOMPLETE: u16 = 308;

/// Escape a value for a single-quoted string in a Drive `q` query: `\` and
/// `'` take a backslash.
///
/// ```
/// use tempest_rust_sdk::integrations::storage::google_drive::escape_query_value;
///
/// assert_eq!(escape_query_value(r"it's a\b"), r"it\'s a\\b");
/// ```
#[must_use]
pub fn escape_query_value(value: &str) -> String {
    value.replace('\\', "\\\\").replace('\'', "\\'")
}

/// A [`GoogleDriveException`] with a message of its own.
fn drive_error(status: Option<u16>, reason: &str, message: String) -> GoogleDriveException {
    GoogleDriveException {
        upstream_status: status,
        reason: Some(reason.to_owned()),
        message: Some(message),
    }
}

/// The `httpx` name of a transport failure. The error itself quotes the
/// URL, and a session URL is a capability, so only the name is ever shown.
pub(super) fn failure_label(error: &HttpClientError) -> &'static str {
    match error {
        HttpClientError::Connect(error) if error.is_timeout() => "ConnectTimeout",
        HttpClientError::Connect(_) => "ConnectError",
        HttpClientError::ReadTimeout => "ReadTimeout",
        HttpClientError::InvalidUrl(_) => "InvalidURL",
        HttpClientError::InvalidHeader(_) => "LocalProtocolError",
        HttpClientError::BlockedDestination(_) => "BlockedDestinationError",
        _ => "TransportError",
    }
}

/// Whether another attempt can end differently: not for a URL, a header or
/// a destination the client itself refused.
fn is_transient(error: &HttpClientError) -> bool {
    matches!(
        error,
        HttpClientError::Connect(_) | HttpClientError::ReadTimeout | HttpClientError::Transport(_)
    )
}

/// The parts of a Drive `File` resource this client reads.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GoogleDriveFile {
    /// The file id.
    pub id: String,
    /// The display name.
    pub name: String,
    /// The stored MIME type.
    pub mime_type: Option<String>,
    /// Size in bytes; Drive omits it for Google Docs-type files.
    pub size: Option<u64>,
    /// The link that opens the file in Drive, for someone with access to
    /// it. Not a download URL and not temporary.
    pub web_view_link: Option<String>,
    /// Private properties set by this app.
    pub app_properties: IndexMap<String, String>,
}

impl GoogleDriveFile {
    /// Parse a `File` resource as returned by the API.
    ///
    /// # Errors
    ///
    /// Reason `malformed_response` when the resource has no `id`.
    pub fn from_resource(resource: &Map<String, Value>) -> Result<Self, GoogleDriveException> {
        let field = |name: &str| {
            resource
                .get(name)
                .and_then(Value::as_str)
                .map(str::to_owned)
        };
        let size: Option<u64> = resource.get("size").and_then(|size| match size {
            Value::String(digits) if digits.bytes().all(|byte| byte.is_ascii_digit()) => {
                digits.parse().ok()
            }
            other => other.as_u64(),
        });
        Ok(Self {
            id: field("id").filter(|id| !id.is_empty()).ok_or_else(|| {
                drive_error(
                    None,
                    "malformed_response",
                    "Google Drive answered a file resource without an id.".to_owned(),
                )
            })?,
            name: field("name").unwrap_or_default(),
            mime_type: field("mimeType"),
            size,
            web_view_link: field("webViewLink"),
            app_properties: resource
                .get("appProperties")
                .and_then(Value::as_object)
                .map(|properties| {
                    properties
                        .iter()
                        .map(|(name, value)| (name.clone(), str_value(value)))
                        .collect()
                })
                .unwrap_or_default(),
        })
    }

    /// The file of a success answer.
    fn from_response(response: &HttpResponse) -> Result<Self, GoogleDriveException> {
        Self::from_resource(json_body(response)?.as_object().unwrap_or(&Map::new()))
    }
}

/// The JSON of a success answer.
fn json_body(response: &HttpResponse) -> Result<Value, GoogleDriveException> {
    response.json().map_err(|_| {
        drive_error(
            Some(response.status),
            "malformed_response",
            "Google Drive answered a body that is not JSON.".to_owned(),
        )
    })
}

/// Map a Drive error answer, its message redacted before it is quoted.
fn error_from_response(response: &HttpResponse) -> GoogleDriveException {
    let body: Value = response.json().unwrap_or_default();
    let error: &Value = &body["error"];
    let reason: Option<&str> = error["errors"][0]["reason"]
        .as_str()
        .or_else(|| error["status"].as_str());
    let mut message: String = format!(
        "Google Drive answered {} {}",
        response.status,
        reason
            .filter(|reason| !reason.is_empty())
            .unwrap_or("error")
    );
    if let Some(upstream) = error["message"].as_str().filter(|text| !text.is_empty()) {
        message = format!("{message}: {upstream}");
    }
    GoogleDriveException {
        upstream_status: Some(response.status),
        reason: reason.map(str::to_owned),
        message: Some(REDACTION.redact_text(&message)),
    }
}

/// Whether an error answer is worth retrying: a status of
/// [`RETRYABLE_STATUSES`], or a `403` with one of [`RATE_LIMIT_REASONS`].
fn is_retryable(response: &HttpResponse) -> bool {
    RETRYABLE_STATUSES.contains(&response.status)
        || (response.status == 403
            && response
                .json::<Value>()
                .unwrap_or_default()
                .pointer("/error/errors")
                .and_then(Value::as_array)
                .is_some_and(|errors| {
                    errors.iter().any(|item| {
                        item["reason"]
                            .as_str()
                            .is_some_and(|reason| RATE_LIMIT_REASONS.contains(&reason))
                    })
                }))
}

/// `Retry-After` in seconds, of a status that carries one. The HTTP-date
/// form is not parsed: the caller falls back to its backoff.
fn retry_after(response: &HttpResponse) -> Option<f64> {
    RETRY_AFTER_STATUSES
        .contains(&response.status)
        .then(|| header(&response.headers, "retry-after"))
        .flatten()
        .and_then(parse_float)
        .filter(|seconds| *seconds >= 0.0)
}

fn header<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers.get(name).and_then(|value| value.to_str().ok())
}

/// The error of a resumable session that answered `404`.
fn session_not_found() -> GoogleDriveException {
    drive_error(
        Some(404),
        UPLOAD_SESSION_NOT_FOUND_REASON,
        "The Google Drive resumable upload session was not found: it expired or was lost. Nothing was created; upload the file again.".to_owned(),
    )
}

/// How many bytes a `308` says the session holds: `last + 1` of
/// `Range: bytes=0-<last>`, `0` without the header.
fn committed_bytes(response: &HttpResponse) -> Result<u64, GoogleDriveException> {
    let Some(value) = response
        .headers
        .get("range")
        .filter(|value| !value.is_empty())
    else {
        return Ok(0);
    };
    value
        .to_str()
        .ok()
        .and_then(|range| range.split_once('='))
        .and_then(|(_, span)| span.split_once('-'))
        .and_then(|(_, last)| strip(last).parse::<u64>().ok())
        .and_then(|last| last.checked_add(1))
        .ok_or_else(|| {
            drive_error(
                Some(response.status),
                "malformed_range",
                "Google Drive answered an unparsable Range header.".to_owned(),
            )
        })
}

/// What a session says after a piece or a status query.
enum Progress {
    /// The upload is complete.
    Done(GoogleDriveFile),
    /// The session holds this many bytes.
    Held(u64),
}

/// What an answered `PUT` means.
enum PutOutcome {
    Progress(Progress),
    /// A transient refusal, with its answer.
    Transient(HttpResponse),
}

fn put_outcome(response: HttpResponse) -> Result<PutOutcome, GoogleDriveException> {
    Ok(match response.status {
        200 | 201 => {
            PutOutcome::Progress(Progress::Done(GoogleDriveFile::from_response(&response)?))
        }
        RESUME_INCOMPLETE => PutOutcome::Progress(Progress::Held(committed_bytes(&response)?)),
        404 => return Err(session_not_found()),
        _ if is_retryable(&response) => PutOutcome::Transient(response),
        _ => return Err(error_from_response(&response)),
    })
}

/// The caller's stream, read one piece ahead, each chunk shown to `inspect`
/// first.
struct Pieces<B, F> {
    body: Pin<Box<B>>,
    inspect: F,
    buffer: Vec<u8>,
    exhausted: bool,
}

impl<B, F> Pieces<B, F>
where
    B: http_body::Body<Data = Bytes>,
    B::Error: Into<BoxError>,
    F: FnMut(&Bytes) -> Result<(), GoogleDriveError>,
{
    /// Read until more than `size` bytes are buffered or the stream ends.
    async fn fill(&mut self, size: usize) -> Result<(), GoogleDriveError> {
        while !self.exhausted && self.buffer.len() <= size {
            match std::future::poll_fn(|context| self.body.as_mut().poll_frame(context)).await {
                None => self.exhausted = true,
                Some(Err(error)) => return Err(GoogleDriveError::Source(error.into())),
                Some(Ok(frame)) => {
                    if let Ok(chunk) = frame.into_data() {
                        (self.inspect)(&chunk)?;
                        self.buffer.extend_from_slice(&chunk);
                    }
                }
            }
        }
        Ok(())
    }
}

/// The options of [`GoogleDriveClient`].
#[derive(Clone)]
pub struct GoogleDriveClientOptions {
    /// The account the token belongs to, named in folder-not-found
    /// messages.
    pub principal_email: Option<String>,
    /// Piece size of a resumable upload; a positive multiple of
    /// [`UPLOAD_CHUNK_GRANULARITY`]. One piece must go out within the HTTP
    /// client's timeout.
    pub chunk_size: usize,
    /// Retries per request or piece; also how many no-progress `308`
    /// answers in a row a piece survives.
    pub max_retries: u32,
    /// First backoff delay, in seconds; doubles per attempt.
    pub backoff_base_seconds: f64,
    /// Ceiling of one delay, in seconds.
    pub backoff_max_seconds: f64,
    /// Awaited between attempts.
    pub sleep: Sleep,
    /// Metadata endpoint root.
    pub api_base_url: String,
    /// Upload endpoint root.
    pub upload_base_url: String,
}

impl Default for GoogleDriveClientOptions {
    fn default() -> Self {
        Self {
            principal_email: None,
            chunk_size: DEFAULT_UPLOAD_CHUNK_SIZE,
            max_retries: DEFAULT_MAX_RETRIES,
            backoff_base_seconds: 0.5,
            backoff_max_seconds: 16.0,
            sleep: tokio_sleep(),
            api_base_url: DRIVE_API_BASE_URL.to_owned(),
            upload_base_url: DRIVE_UPLOAD_BASE_URL.to_owned(),
        }
    }
}

impl fmt::Debug for GoogleDriveClientOptions {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("GoogleDriveClientOptions")
            .field("principal_email", &self.principal_email)
            .field("chunk_size", &self.chunk_size)
            .field("max_retries", &self.max_retries)
            .field("backoff_base_seconds", &self.backoff_base_seconds)
            .field("backoff_max_seconds", &self.backoff_max_seconds)
            .field("api_base_url", &self.api_base_url)
            .field("upload_base_url", &self.upload_base_url)
            .finish_non_exhaustive()
    }
}

/// The options of [`GoogleDriveClient::list_files`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GoogleDriveListOptions {
    /// Restrict the search to this Shared Drive (`corpora=drive`). `None`
    /// or empty searches every drive the account can see.
    pub drive_id: Option<String>,
    /// Page size requested. Default `100`.
    pub page_size: u32,
}

impl Default for GoogleDriveListOptions {
    fn default() -> Self {
        Self {
            drive_id: None,
            page_size: 100,
        }
    }
}

/// What [`GoogleDriveClient::upload`] writes besides the bytes.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct GoogleDriveUploadOptions {
    /// The `File` metadata (`name`, `parents`, `appProperties`...).
    pub metadata: Map<String, Value>,
    /// MIME type of the payload, sent as `X-Upload-Content-Type`.
    pub content_type: String,
    /// Replace the content of this existing file instead of creating one.
    pub file_id: Option<String>,
}

/// Async Drive API v3 client over an [`HttpClient`].
///
/// Cheap to clone and safe to share. Every request goes out once through
/// the [`HttpClient`], whose own retry policy and breaker are bypassed: a
/// piece may only be sent again after asking the session what it holds.
#[derive(Clone)]
pub struct GoogleDriveClient {
    token_provider: Arc<dyn AccessTokenProvider>,
    http: HttpClient,
    options: GoogleDriveClientOptions,
}

impl fmt::Debug for GoogleDriveClient {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("GoogleDriveClient")
            .field("options", &self.options)
            .finish_non_exhaustive()
    }
}

impl GoogleDriveClient {
    /// A client asking `token_provider` for bearer tokens.
    ///
    /// # Errors
    ///
    /// [`GoogleDriveConfigError::Invalid`] when `chunk_size` is not a
    /// positive multiple of 256 KiB.
    pub fn new(
        token_provider: Arc<dyn AccessTokenProvider>,
        http_client: HttpClient,
        mut options: GoogleDriveClientOptions,
    ) -> Result<Self, GoogleDriveConfigError> {
        if options.chunk_size == 0 || !options.chunk_size.is_multiple_of(UPLOAD_CHUNK_GRANULARITY) {
            return Err(GoogleDriveConfigError::Invalid(format!(
                "chunk_size must be a positive multiple of 256 KiB ({UPLOAD_CHUNK_GRANULARITY} bytes)."
            )));
        }
        for url in [&mut options.api_base_url, &mut options.upload_base_url] {
            url.truncate(url.trim_end_matches('/').len());
        }
        Ok(Self {
            token_provider,
            http: http_client,
            options,
        })
    }

    /// The account the token belongs to, when known.
    #[must_use]
    pub fn principal_email(&self) -> Option<&str> {
        self.options.principal_email.as_deref()
    }

    /// Piece size of a resumable upload.
    #[must_use]
    pub const fn chunk_size(&self) -> usize {
        self.options.chunk_size
    }

    /// Retries per request or piece.
    #[must_use]
    pub const fn max_retries(&self) -> u32 {
        self.options.max_retries
    }

    /// Seconds before retry number `attempt` (from 1): the `Retry-After` of
    /// `failed`, else the exponential backoff, both capped.
    fn delay(&self, attempt: u32, failed: Option<&HttpResponse>) -> f64 {
        let wanted: f64 = failed.and_then(retry_after).unwrap_or_else(|| {
            self.options.backoff_base_seconds
                * 2.0_f64.powi(i32::try_from(attempt.saturating_sub(1)).unwrap_or(i32::MAX))
        });
        wanted.min(self.options.backoff_max_seconds)
    }

    async fn pause(&self, delay: f64) {
        (self.options.sleep)(seconds(delay)).await;
    }

    async fn authorization(&self) -> Result<(String, String), GoogleDriveException> {
        let token: String = self.token_provider.access_token().await?;
        Ok(("Authorization".to_owned(), format!("Bearer {token}")))
    }

    /// Send one API request, retrying transient errors; the first
    /// non-retryable answer, success or not.
    async fn request(
        &self,
        method: Method,
        url: &str,
        params: &[(&str, &str)],
        json: Option<&Value>,
        extra: Option<(&str, &str)>,
    ) -> Result<HttpResponse, GoogleDriveException> {
        let mut attempt: u32 = 0;
        loop {
            let mut headers: Vec<(String, String)> = extra
                .iter()
                .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
                .collect();
            headers.push(self.authorization().await?);
            let sent: Result<HttpResponse, HttpClientError> = self
                .http
                .request_once(
                    method.clone(),
                    url,
                    RequestOptions {
                        params: Some(
                            params
                                .iter()
                                .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
                                .collect(),
                        ),
                        body: json.cloned().map(RequestBody::Json),
                        headers,
                        timeout: None,
                    },
                )
                .await;
            let last: bool = attempt >= self.options.max_retries;
            let (label, failed): (String, Option<HttpResponse>) = match sent {
                Ok(response) if !is_retryable(&response) => return Ok(response),
                Ok(response) if last => return Err(error_from_response(&response)),
                Ok(response) => (response.status.to_string(), Some(response)),
                Err(error) => {
                    let label: &str = failure_label(&error);
                    if last || !is_transient(&error) {
                        return Err(drive_error(
                            None,
                            "transport_error",
                            format!("Could not reach Google Drive ({label})."),
                        ));
                    }
                    (label.to_owned(), None)
                }
            };
            attempt += 1;
            let delay: f64 = self.delay(attempt, failed.as_ref());
            tracing::warn!(
                "Google Drive {method} failed ({label}); retry {attempt}/{} in {delay:.1}s",
                self.options.max_retries
            );
            self.pause(delay).await;
        }
    }

    fn file_url(root: &str, file_id: &str) -> String {
        format!("{root}/files/{}", quote(file_id, b""))
    }

    /// Run `files.list` and follow every page; `[]` when nothing matches.
    ///
    /// `query` is a Drive `q` expression: escape its string values with
    /// [`escape_query_value`].
    ///
    /// # Errors
    ///
    /// [`GoogleDriveException`] on an error answer.
    pub async fn list_files(
        &self,
        query: &str,
        options: GoogleDriveListOptions,
    ) -> Result<Vec<GoogleDriveFile>, GoogleDriveException> {
        let url: String = format!("{}/files", self.options.api_base_url);
        let fields: String = format!("nextPageToken,files({FILE_FIELDS})");
        let page_size: String = options.page_size.to_string();
        let mut params: Vec<(&str, &str)> = vec![
            ("q", query),
            ("fields", &fields),
            ("pageSize", &page_size),
            ("supportsAllDrives", "true"),
            ("includeItemsFromAllDrives", "true"),
        ];
        match options.drive_id.as_deref().filter(|id| !id.is_empty()) {
            Some(drive_id) => params.extend([("corpora", "drive"), ("driveId", drive_id)]),
            None => params.push(("corpora", "allDrives")),
        }
        let mut found: Vec<GoogleDriveFile> = Vec::new();
        let mut page: Option<String> = None;
        loop {
            let mut params: Vec<(&str, &str)> = params.clone();
            params.extend(page.as_deref().map(|token| ("pageToken", token)));
            let response: HttpResponse =
                self.request(Method::GET, &url, &params, None, None).await?;
            if response.status != 200 {
                return Err(error_from_response(&response));
            }
            let body: Value = json_body(&response)?;
            for item in body["files"].as_array().into_iter().flatten() {
                if let Some(resource) = item.as_object() {
                    found.push(GoogleDriveFile::from_resource(resource)?);
                }
            }
            page = body["nextPageToken"]
                .as_str()
                .filter(|token| !token.is_empty())
                .map(str::to_owned);
            if page.is_none() {
                return Ok(found);
            }
        }
    }

    /// Run `files.get` for metadata.
    ///
    /// # Errors
    ///
    /// [`GoogleDriveException`] on an error answer (`404` included).
    pub async fn get_file(&self, file_id: &str) -> Result<GoogleDriveFile, GoogleDriveException> {
        let response: HttpResponse = self
            .request(
                Method::GET,
                &Self::file_url(&self.options.api_base_url, file_id),
                &[("fields", FILE_FIELDS), ("supportsAllDrives", "true")],
                None,
                None,
            )
            .await?;
        if response.status != 200 {
            return Err(error_from_response(&response));
        }
        GoogleDriveFile::from_response(&response)
    }

    /// Run `files.delete`: permanent, the file skips the trash. `false`
    /// when Drive answered `404` (already gone).
    ///
    /// # Errors
    ///
    /// [`GoogleDriveException`] on any other error answer.
    pub async fn delete_file(&self, file_id: &str) -> Result<bool, GoogleDriveException> {
        let response: HttpResponse = self
            .request(
                Method::DELETE,
                &Self::file_url(&self.options.api_base_url, file_id),
                &[("supportsAllDrives", "true")],
                None,
                None,
            )
            .await?;
        match response.status {
            200 | 204 => Ok(true),
            404 => Ok(false),
            _ => Err(error_from_response(&response)),
        }
    }

    /// Stream `chunks` through a resumable session: the created or updated
    /// file.
    ///
    /// The first piece is read **before** the session is opened, so a stream
    /// that fails on its first chunk leaves nothing behind on Drive. A `308`
    /// naming fewer bytes than were sent re-sends the missing ones; one that
    /// names no progress waits the backoff first, and gives up as
    /// `upload_stalled` after `max_retries` such answers in a row. A `308`
    /// naming fewer bytes than were already acknowledged is
    /// `upload_range_regressed`, one naming more than were sent is
    /// `upload_range_overrun`; neither can be recovered.
    ///
    /// The stream is dropped when the call ends, however it ends.
    ///
    /// # Errors
    ///
    /// [`GoogleDriveError::Drive`] on an error answer, when retries run out,
    /// or when the session is lost (reason
    /// [`UPLOAD_SESSION_NOT_FOUND_REASON`]); [`GoogleDriveError::Source`]
    /// when `chunks` fails.
    pub async fn upload<B>(
        &self,
        chunks: B,
        options: GoogleDriveUploadOptions,
    ) -> Result<GoogleDriveFile, GoogleDriveError>
    where
        B: http_body::Body<Data = Bytes> + Send,
        B::Error: Into<BoxError>,
    {
        self.upload_inspected(chunks, options, |_| Ok(())).await
    }

    /// [`upload`](Self::upload), with every chunk shown to `inspect` before
    /// it is buffered.
    pub(super) async fn upload_inspected<B, F>(
        &self,
        chunks: B,
        options: GoogleDriveUploadOptions,
        inspect: F,
    ) -> Result<GoogleDriveFile, GoogleDriveError>
    where
        B: http_body::Body<Data = Bytes> + Send,
        B::Error: Into<BoxError>,
        F: FnMut(&Bytes) -> Result<(), GoogleDriveError> + Send,
    {
        let size: usize = self.options.chunk_size;
        let mut pieces: Pieces<B, F> = Pieces {
            body: Box::pin(chunks),
            inspect,
            buffer: Vec::new(),
            exhausted: false,
        };
        pieces.fill(size).await?;
        let session: String = self.start_session(options).await?;
        let mut offset: u64 = 0;
        let mut stalled: u32 = 0;
        loop {
            pieces.fill(size).await?;
            let last: bool = pieces.exhausted && pieces.buffer.len() <= size;
            let piece: Bytes =
                Bytes::copy_from_slice(&pieces.buffer[..size.min(pieces.buffer.len())]);
            let sent: u64 = offset + piece.len() as u64;
            let held: u64 = match self
                .send_piece(&session, piece, offset, last.then_some(sent))
                .await?
            {
                Progress::Done(file) => return Ok(file),
                Progress::Held(held) => held,
            };
            if held < offset {
                return Err(drive_error(
                    Some(RESUME_INCOMPLETE),
                    "upload_range_regressed",
                    format!("Google Drive reports holding {held} bytes of an upload already acknowledged up to {offset}; the bytes in between are no longer buffered. Upload the file again."),
                )
                .into());
            }
            if held > sent {
                return Err(drive_error(
                    Some(RESUME_INCOMPLETE),
                    "upload_range_overrun",
                    format!("Google Drive reports holding {held} bytes of an upload that sent {sent}. Upload the file again."),
                )
                .into());
            }
            if held == offset {
                stalled += 1;
                if stalled > self.options.max_retries {
                    return Err(drive_error(
                        Some(RESUME_INCOMPLETE),
                        "upload_stalled",
                        "Google Drive stopped accepting upload bytes.".to_owned(),
                    )
                    .into());
                }
                let delay: f64 = self.delay(stalled, None);
                tracing::warn!(
                    "Google Drive kept no bytes of the piece at byte {offset}; retry {stalled}/{} in {delay:.1}s",
                    self.options.max_retries
                );
                self.pause(delay).await;
                continue;
            }
            stalled = 0;
            let kept: usize = usize::try_from(held - offset).unwrap_or(pieces.buffer.len());
            pieces.buffer.drain(..kept);
            offset = held;
        }
    }

    /// Open a resumable session. Its URI is a capability: it is never
    /// logged nor put in an error.
    async fn start_session(
        &self,
        options: GoogleDriveUploadOptions,
    ) -> Result<String, GoogleDriveException> {
        let root: &str = &self.options.upload_base_url;
        let (method, url): (Method, String) = match &options.file_id {
            None => (Method::POST, format!("{root}/files")),
            Some(file_id) => (Method::PATCH, Self::file_url(root, file_id)),
        };
        let response: HttpResponse = self
            .request(
                method,
                &url,
                &[
                    ("uploadType", "resumable"),
                    ("supportsAllDrives", "true"),
                    ("fields", FILE_FIELDS),
                ],
                Some(&Value::Object(options.metadata)),
                Some(("X-Upload-Content-Type", &options.content_type)),
            )
            .await?;
        if response.status != 200 {
            return Err(error_from_response(&response));
        }
        header(&response.headers, "location")
            .filter(|location| !location.is_empty())
            .map(str::to_owned)
            .ok_or_else(|| {
                drive_error(
                    Some(response.status),
                    "no_upload_session",
                    "Google Drive opened no resumable session (no Location).".to_owned(),
                )
            })
    }

    /// One `PUT` to the session. The inner error is the transport's. An
    /// empty body states its length, which `reqwest` leaves out and Google
    /// requires (`411`).
    async fn put(
        &self,
        session: &str,
        content: Bytes,
        content_range: &str,
    ) -> Result<Result<HttpResponse, HttpClientError>, GoogleDriveException> {
        let mut headers: Vec<(String, String)> = vec![
            self.authorization().await?,
            ("Content-Range".to_owned(), content_range.to_owned()),
        ];
        if content.is_empty() {
            headers.push(("Content-Length".to_owned(), "0".to_owned()));
        }
        Ok(self
            .http
            .request_once(
                Method::PUT,
                session,
                RequestOptions {
                    body: Some(RequestBody::Content(RequestContent::Bytes(content))),
                    headers,
                    ..RequestOptions::default()
                },
            )
            .await)
    }

    /// `PUT` one piece starting at `offset`, retrying it on transient
    /// errors. `total` is the file size when this is the last piece.
    async fn send_piece(
        &self,
        session: &str,
        piece: Bytes,
        offset: u64,
        total: Option<u64>,
    ) -> Result<Progress, GoogleDriveException> {
        let size: String = total.map_or_else(|| "*".to_owned(), |total| total.to_string());
        let status_query: String = format!("bytes */{size}");
        let content_range: String = if piece.is_empty() {
            status_query.clone()
        } else {
            format!("bytes {offset}-{}/{size}", offset + piece.len() as u64 - 1)
        };
        let mut attempt: u32 = 0;
        loop {
            let last: bool = attempt >= self.options.max_retries;
            let (label, failed): (String, Option<HttpResponse>) =
                match self.put(session, piece.clone(), &content_range).await? {
                    Ok(response) => match put_outcome(response)? {
                        PutOutcome::Progress(progress) => return Ok(progress),
                        PutOutcome::Transient(response) if last => {
                            return Err(error_from_response(&response));
                        }
                        PutOutcome::Transient(response) => {
                            (response.status.to_string(), Some(response))
                        }
                    },
                    Err(error) => {
                        let label: &str = failure_label(&error);
                        if last || !is_transient(&error) {
                            return Err(drive_error(
                                None,
                                "transport_error",
                                format!("Could not reach Google Drive while uploading ({label})."),
                            ));
                        }
                        (label.to_owned(), None)
                    }
                };
            attempt += 1;
            let delay: f64 = self.delay(attempt, failed.as_ref());
            tracing::warn!(
                "Google Drive upload piece at byte {offset} failed ({label}); retry {attempt}/{} in {delay:.1}s",
                self.options.max_retries
            );
            self.pause(delay).await;
            match self.query_session(session, &status_query).await? {
                Some(Progress::Held(held)) if held == offset => {}
                Some(progress) => return Ok(progress),
                None => {}
            }
        }
    }

    /// Ask an interrupted session how much it holds; `None` when the query
    /// itself failed transiently and the caller re-sends the piece.
    async fn query_session(
        &self,
        session: &str,
        status_query: &str,
    ) -> Result<Option<Progress>, GoogleDriveException> {
        let Ok(response) = self.put(session, Bytes::new(), status_query).await? else {
            return Ok(None);
        };
        Ok(match put_outcome(response)? {
            PutOutcome::Progress(progress) => Some(progress),
            PutOutcome::Transient(_) => None,
        })
    }
}
