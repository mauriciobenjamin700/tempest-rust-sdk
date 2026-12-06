//! The tus 1.0.0 routes `tempest-react-sdk`'s resumable upload speaks:
//! Python's `storage/tus/router.py`.
//!
//! Core plus the *creation*, *termination* and *expiration* extensions,
//! with the creation `Idempotency-Key` the client attaches. Not
//! implemented, because the client never sends them: `OPTIONS` discovery,
//! `Upload-Defer-Length`, *creation-with-upload*, *checksum*,
//! *concatenation* and `X-HTTP-Method-Override`.

use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::body::{Body, Bytes};
use axum::extract::{OriginalUri, Path, Request};
use axum::http::request::Parts;
use axum::http::{HeaderMap, HeaderName, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use chrono::{DateTime, TimeDelta, Utc};
use indexmap::IndexMap;

use super::models::{
    TUS_VERSION, TusUpload, encode_upload_metadata, http_date, parse_upload_metadata,
};
use super::spool::{Spool, SpoolReader};
use super::store::TusStore;
use crate::api::DeliberateStatus;
use crate::core::{BoxError, BoxFuture};
use crate::encoding::{encode_base64, sha256_hex};
use crate::exceptions::{
    AppError, TusBodyTimeoutException, TusChunkTooSmallException, TusContentTypeException,
    TusIdempotencyKeyReusedException, TusInvalidHeaderException, TusOffsetMismatchException,
    TusQuotaExceededException, TusUploadCompletedException, TusUploadExpiredException,
    TusUploadLockedException, TusUploadNotFoundException, TusUploadTooLargeException,
    TusVersionException,
};
use crate::python::{latin1, strip};
use crate::storage::error::StorageError;
use crate::storage::local::WallClock;

/// Default longest wait for the next piece of a `PATCH` body: 30 s.
///
/// A phone that loses signal mid-chunk leaves a half-open connection;
/// without a limit the request, and the upload's lock with it, lives until
/// TCP gives up, and every retry meanwhile answers `409 TUS_UPLOAD_LOCKED`.
pub const DEFAULT_TUS_BODY_READ_TIMEOUT: Duration = Duration::from_secs(30);

/// Most digits `Upload-Length` / `Upload-Offset` may carry; past it the
/// header is refused with `400`.
pub const TUS_MAX_INTEGER_HEADER_DIGITS: usize = 20;

/// Default largest `Upload-Length` the router accepts: 1 GiB.
pub const DEFAULT_TUS_MAX_SIZE: u64 = 1024 * 1024 * 1024;

/// Default largest `PATCH` body: 64 MiB, past the client's 5 MiB default.
pub const DEFAULT_TUS_MAX_CHUNK_SIZE: u64 = 64 * 1024 * 1024;

/// Default time an incomplete upload stays resumable after its last write.
pub const DEFAULT_TUS_EXPIRATION: TimeDelta = TimeDelta::hours(24);

/// The only `Content-Type` a `PATCH` may carry.
pub const TUS_CHUNK_CONTENT_TYPE: &str = "application/offset+octet-stream";

/// Bytes of a `PATCH` body held in memory before spooling to disk (1 MiB).
pub const TUS_CHUNK_SPOOL_BYTES: usize = 1024 * 1024;

/// Response headers a cross-origin client must be allowed to read: pass
/// them to the CORS layer's `expose_headers`. Without `Location` and
/// `Upload-Offset` a browser on another origin cannot find the upload it
/// created.
pub const TUS_CORS_EXPOSE_HEADERS: [&str; 8] = [
    "Location",
    "Tus-Max-Size",
    "Tus-Resumable",
    "Tus-Version",
    "Upload-Expires",
    "Upload-Length",
    "Upload-Metadata",
    "Upload-Offset",
];

/// Request headers `createResumableUpload` sends: pass them to the CORS
/// layer's `allow_headers`.
pub const TUS_CORS_ALLOW_HEADERS: [&str; 8] = [
    "Authorization",
    "Content-Type",
    "Idempotency-Key",
    "Tus-Resumable",
    "Upload-Length",
    "Upload-Metadata",
    "Upload-Offset",
    "X-CSRF-Token",
];

/// Resolves the caller of a tus request: Python's `current_user_id`
/// dependency.
///
/// `Ok(Some(id))` stores `id` as the upload's owner, and only the same id
/// can probe, continue or delete it; anyone else gets `404`. `Ok(None)` is
/// an anonymous caller. An `Err` is answered as is, with `Tus-Resumable`
/// (a `401` from an expired token, say). Clone what the future needs out of
/// the request parts: it must be `'static`.
pub type TusCurrentUserId =
    Arc<dyn Fn(&Parts) -> BoxFuture<'static, Result<Option<String>, AppError>> + Send + Sync>;

/// Called exactly once per upload, after its last byte is stored and
/// finalized: Python's `TusCompleteCallback`.
///
/// Receives the upload and the store, so it can read the file with
/// [`TusStore::stream`] and register, move or delete it. It runs inside
/// the request that sent the last chunk, under the upload's lock, before
/// the `204`. An [`AppError`] it returns is answered as is (with
/// `Tus-Resumable`); any other error answers a bare `500`. Either way the
/// upload stays complete with `notified` false, and the client, whose next
/// `HEAD` sees every byte, does not retry: find those with
/// [`TusStore::list_uploads`].
pub type TusCompleteCallback = Arc<
    dyn Fn(TusUpload, Arc<dyn TusStore>) -> BoxFuture<'static, Result<(), BoxError>> + Send + Sync,
>;

/// Options of [`make_tus_router`]: Python's keyword arguments.
#[derive(Clone)]
pub struct TusRouterOptions {
    /// The creation endpoint; uploads live under `{prefix}/{id}`. Default
    /// `"/api/uploads"`, the path the `tempest-react-sdk` examples post to.
    pub prefix: String,
    /// Largest `Upload-Length`; past it the creation answers `413` with
    /// `Tus-Max-Size`. Default [`DEFAULT_TUS_MAX_SIZE`].
    pub max_size: u64,
    /// Largest `PATCH` body. Default [`DEFAULT_TUS_MAX_CHUNK_SIZE`].
    pub max_chunk_size: u64,
    /// How long an incomplete upload stays resumable after creation or its
    /// last `PATCH` that stored bytes, sent as `Upload-Expires`. `None`
    /// never expires uploads. Expired ones answer `410` and are deleted by
    /// [`TusStore::purge_expired`]. Default 24 hours.
    pub expiration: Option<TimeDelta>,
    /// Resolves the caller; `None` makes uploads anonymous: the unguessable
    /// URL is then the only capability, and `Idempotency-Key` is ignored.
    pub current_user_id: Option<TusCurrentUserId>,
    /// Awaited once per upload when its last byte is stored.
    pub on_complete: Option<TusCompleteCallback>,
    /// Most unfinished, unexpired uploads one owner may hold; past it the
    /// creation answers `403 TUS_QUOTA_EXCEEDED`. Anonymous callers and
    /// empty uploads are never counted. Each check reads every record, so
    /// keep the store swept with `purge_expired`. Default `None`.
    pub max_uploads_per_owner: Option<usize>,
    /// Most declared bytes one owner's unfinished uploads may add up to;
    /// same answer and same cost. Default `None`.
    pub max_bytes_per_owner: Option<u64>,
    /// Longest wait for the next piece of a `PATCH` body; past it the
    /// request answers `408 TUS_BODY_READ_TIMEOUT`, the chunk is discarded
    /// whole and the lock released. Default [`DEFAULT_TUS_BODY_READ_TIMEOUT`].
    pub body_read_timeout: Duration,
    /// The "now" of creation times and expiries; tests pass a fixed one.
    /// Default the system clock.
    pub clock: WallClock,
}

impl Default for TusRouterOptions {
    fn default() -> Self {
        Self {
            prefix: "/api/uploads".to_owned(),
            max_size: DEFAULT_TUS_MAX_SIZE,
            max_chunk_size: DEFAULT_TUS_MAX_CHUNK_SIZE,
            expiration: Some(DEFAULT_TUS_EXPIRATION),
            current_user_id: None,
            on_complete: None,
            max_uploads_per_owner: None,
            max_bytes_per_owner: None,
            body_read_timeout: DEFAULT_TUS_BODY_READ_TIMEOUT,
            clock: Arc::new(Utc::now),
        }
    }
}

impl std::fmt::Debug for TusRouterOptions {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("TusRouterOptions")
            .field("prefix", &self.prefix)
            .field("max_size", &self.max_size)
            .field("max_chunk_size", &self.max_chunk_size)
            .field("expiration", &self.expiration)
            .field("current_user_id", &self.current_user_id.is_some())
            .field("on_complete", &self.on_complete.is_some())
            .field("max_uploads_per_owner", &self.max_uploads_per_owner)
            .field("max_bytes_per_owner", &self.max_bytes_per_owner)
            .field("body_read_timeout", &self.body_read_timeout)
            .finish_non_exhaustive()
    }
}

/// Why a tus request was not answered with success.
enum Refusal {
    /// An HTTP refusal: answered as is, with `Tus-Resumable`.
    Http(Box<AppError>),
    /// An unhandled failure: the bare `500`, as Python's app answers an
    /// exception outside the route.
    Server(BoxError),
}

impl<E: Into<AppError>> From<E> for Refusal {
    fn from(error: E) -> Self {
        Self::Http(Box::new(error.into()))
    }
}

fn storage(error: StorageError) -> Refusal {
    match error {
        StorageError::Disabled(_) | StorageError::Integrity(_) | StorageError::TooLarge(_) => {
            Refusal::Http(Box::new(error.into()))
        }
        other => Refusal::Server(Box::new(other)),
    }
}

trait StoreResult<T> {
    fn or_refuse(self) -> Result<T, Refusal>;
}

impl<T> StoreResult<T> for Result<T, StorageError> {
    fn or_refuse(self) -> Result<T, Refusal> {
        self.map_err(storage)
    }
}

fn with_header(mut error: AppError, name: &str, value: String) -> AppError {
    error
        .headers
        .retain(|(existing, _)| !existing.eq_ignore_ascii_case(name));
    error.headers.push((name.to_owned(), value));
    error
}

/// Answer a handler's outcome, `Tus-Resumable` on every response but the
/// bare `500`.
fn answer(outcome: Result<Response, Refusal>) -> Response {
    match outcome {
        Ok(mut response) => {
            response
                .headers_mut()
                .entry(HeaderName::from_static("tus-resumable"))
                .or_insert(HeaderValue::from_static(TUS_VERSION));
            response
        }
        Err(Refusal::Http(error)) => {
            with_header(*error, "Tus-Resumable", TUS_VERSION.to_owned()).into_response()
        }
        Err(Refusal::Server(error)) => {
            tracing::error!(error = %error, "tus request failed");
            AppError::default().into_response()
        }
    }
}

fn tus_response(status: StatusCode, headers: Vec<(&'static str, String)>) -> Response {
    let mut response: Response = Response::new(Body::empty());
    *response.status_mut() = status;
    response.headers_mut().insert(
        HeaderName::from_static("tus-resumable"),
        HeaderValue::from_static(TUS_VERSION),
    );
    for (name, value) in headers {
        if let Ok(value) = HeaderValue::from_str(&value) {
            response
                .headers_mut()
                .insert(HeaderName::from_static(name), value);
        }
    }
    response
}

/// A header as Starlette reads it: the first value, Latin-1.
fn header(headers: &HeaderMap, name: &str) -> Option<String> {
    headers.get(name).map(|value| latin1(value.as_bytes()))
}

fn require_version(headers: &HeaderMap) -> Result<(), Refusal> {
    if header(headers, "tus-resumable").as_deref() == Some(TUS_VERSION) {
        return Ok(());
    }
    let error: AppError = TusVersionException {
        supported: vec![TUS_VERSION.to_owned()],
    }
    .into();
    Err(Refusal::from(with_header(
        error,
        "Tus-Version",
        TUS_VERSION.to_owned(),
    )))
}

/// A non-negative integer header of at most twenty ASCII digits.
fn digits(raw: Option<&str>) -> Option<u128> {
    raw.filter(|raw| {
        !raw.is_empty()
            && raw.len() <= TUS_MAX_INTEGER_HEADER_DIGITS
            && raw.bytes().all(|byte| byte.is_ascii_digit())
    })
    .and_then(|raw| raw.parse().ok())
}

fn non_negative_header(headers: &HeaderMap, name: &str) -> Result<u128, Refusal> {
    digits(header(headers, name).as_deref()).ok_or_else(|| {
        Refusal::from(TusInvalidHeaderException {
            header: name.to_owned(),
        })
    })
}

fn new_upload_id() -> Result<String, Refusal> {
    let mut bytes: [u8; 24] = [0; 24];
    getrandom::fill(&mut bytes).map_err(|error| Refusal::Server(Box::new(error)))?;
    Ok(encode_base64(&bytes))
}

fn callback_refusal(error: BoxError) -> Refusal {
    match error.downcast::<AppError>() {
        Ok(error) => Refusal::Http(error),
        Err(error) => Refusal::Server(error),
    }
}

struct Tus {
    store: Arc<dyn TusStore>,
    options: TusRouterOptions,
}

impl Tus {
    fn now(&self) -> DateTime<Utc> {
        (self.options.clock)()
    }

    fn expiry_from_now(&self) -> Option<DateTime<Utc>> {
        self.options
            .expiration
            .map(|expiration| self.now() + expiration)
    }

    fn expiry_headers(upload: &TusUpload) -> Vec<(&'static str, String)> {
        match upload.expires_at {
            Some(expires_at) if !upload.completed() => {
                vec![("upload-expires", http_date(expires_at))]
            }
            _ => Vec::new(),
        }
    }

    async fn owner(&self, parts: &Parts) -> Result<Option<String>, Refusal> {
        match &self.options.current_user_id {
            None => Ok(None),
            Some(resolve) => Ok(resolve(parts).await?),
        }
    }

    async fn owned(
        &self,
        upload_id: &str,
        owner: Option<&str>,
        allow_expired: bool,
    ) -> Result<TusUpload, Refusal> {
        let upload: TusUpload = self
            .store
            .load(upload_id)
            .await
            .or_refuse()?
            .filter(|upload| upload.owner.as_deref() == owner)
            .ok_or(TusUploadNotFoundException)?;
        if !allow_expired && upload.is_expired(self.now()) {
            return Err(TusUploadExpiredException.into());
        }
        Ok(upload)
    }

    async fn complete(&self, upload: &mut TusUpload) -> Result<(), Refusal> {
        self.store.finalize(upload).await.or_refuse()?;
        upload.notified = self.options.on_complete.is_none();
        self.store.save(upload).await.or_refuse()?;
        if let Err(error) = self.store.discard_parts(upload).await {
            tracing::warn!(
                upload = %upload.id,
                error = %error,
                "tus upload is complete but its parts were not discarded"
            );
        }
        let Some(on_complete) = &self.options.on_complete else {
            return Ok(());
        };
        on_complete(upload.clone(), Arc::clone(&self.store))
            .await
            .map_err(callback_refusal)?;
        if let Some(mut current) = self.store.load(&upload.id).await.or_refuse()? {
            current.notified = true;
            self.store.save(&current).await.or_refuse()?;
        }
        Ok(())
    }

    async fn check_quota(&self, owner: Option<&str>, length: u64) -> Result<(), Refusal> {
        let Some(owner) = owner else { return Ok(()) };
        let (max_uploads, max_bytes) = (
            self.options.max_uploads_per_owner,
            self.options.max_bytes_per_owner,
        );
        if length == 0 || (max_uploads.is_none() && max_bytes.is_none()) {
            return Ok(());
        }
        let now: DateTime<Utc> = self.now();
        let active: Vec<TusUpload> = self
            .store
            .list_uploads()
            .await
            .or_refuse()?
            .into_iter()
            .filter(|upload| {
                upload.owner.as_deref() == Some(owner)
                    && !upload.completed()
                    && !upload.is_expired(now)
            })
            .collect();
        if let Some(max) = max_uploads
            && active.len() + 1 > max
        {
            return Err(TusQuotaExceededException {
                limit: "uploads".to_owned(),
                max: max as u64,
            }
            .into());
        }
        if let Some(max) = max_bytes
            && active
                .iter()
                .map(|upload| u128::from(upload.length))
                .sum::<u128>()
                + u128::from(length)
                > u128::from(max)
        {
            return Err(TusQuotaExceededException {
                limit: "bytes".to_owned(),
                max,
            }
            .into());
        }
        Ok(())
    }

    async fn new_upload(
        &self,
        length: u64,
        metadata: IndexMap<String, String>,
        owner: Option<&str>,
        digest: Option<String>,
    ) -> Result<TusUpload, Refusal> {
        self.check_quota(owner, length).await?;
        let mut upload: TusUpload = TusUpload {
            metadata,
            owner: owner.map(ToOwned::to_owned),
            expires_at: if length > 0 {
                self.expiry_from_now()
            } else {
                None
            },
            idempotency_digest: digest,
            ..TusUpload::new(new_upload_id()?, length, self.now())
        };
        self.store.create(&upload).await.or_refuse()?;
        if upload.completed() {
            let _guard = self.store.locks().hold(&upload.id).await;
            self.complete(&mut upload).await?;
        }
        Ok(upload)
    }

    fn created(path: &str, upload: &TusUpload) -> Response {
        let mut headers: Vec<(&'static str, String)> = vec![(
            "location",
            format!("{}/{}", path.trim_end_matches('/'), upload.id),
        )];
        headers.extend(Self::expiry_headers(upload));
        tus_response(StatusCode::CREATED, headers)
    }

    async fn create(&self, request: Request) -> Result<Response, Refusal> {
        let path: String = request
            .extensions()
            .get::<OriginalUri>()
            .map_or_else(|| request.uri().path(), |uri| uri.0.path())
            .to_owned();
        let (parts, _body) = request.into_parts();
        let owner: Option<String> = self.owner(&parts).await?;
        let headers: &HeaderMap = &parts.headers;
        require_version(headers)?;
        let length: u128 = non_negative_header(headers, "upload-length")?;
        let max_size: u64 = self.options.max_size;
        let length: u64 = match u64::try_from(length) {
            Ok(length) if length <= max_size => length,
            _ => {
                let error: AppError = TusUploadTooLargeException {
                    max_bytes: max_size,
                }
                .into();
                return Err(Refusal::from(with_header(
                    error,
                    "Tus-Max-Size",
                    max_size.to_string(),
                )));
            }
        };
        let metadata: IndexMap<String, String> =
            parse_upload_metadata(header(headers, "upload-metadata").as_deref())?;
        let key: Option<String> = owner
            .as_ref()
            .and(header(headers, "idempotency-key"))
            .filter(|key| !key.is_empty());
        let owner: Option<&str> = owner.as_deref();
        let _guard = self
            .store
            .locks()
            .hold(&format!("creation:{}", owner.unwrap_or_default()))
            .await;
        let Some(key) = key else {
            let upload: TusUpload = self.new_upload(length, metadata, owner, None).await?;
            return Ok(Self::created(&path, &upload));
        };
        let digest: String = sha256_hex(&format!("{}\0{key}", owner.unwrap_or_default()));
        let existing: Option<TusUpload> =
            match self.store.find_idempotent(&digest).await.or_refuse()? {
                Some(existing_id) => self.store.load(&existing_id).await.or_refuse()?,
                None => None,
            };
        if let Some(existing) = existing
            && existing.owner.as_deref() == owner
            && !existing.is_expired(self.now())
        {
            if existing.length != length {
                return Err(TusIdempotencyKeyReusedException.into());
            }
            return Ok(Self::created(&path, &existing));
        }
        let upload: TusUpload = self
            .new_upload(length, metadata, owner, Some(digest.clone()))
            .await?;
        self.store
            .remember_idempotent(&digest, &upload.id)
            .await
            .or_refuse()?;
        Ok(Self::created(&path, &upload))
    }

    async fn head(&self, upload_id: String, request: Request) -> Result<Response, Refusal> {
        let (parts, _body) = request.into_parts();
        let owner: Option<String> = self.owner(&parts).await?;
        require_version(&parts.headers)?;
        let upload: TusUpload = self.owned(&upload_id, owner.as_deref(), false).await?;
        let mut headers: Vec<(&'static str, String)> = vec![
            ("upload-offset", upload.offset.to_string()),
            ("upload-length", upload.length.to_string()),
            ("cache-control", "no-store".to_owned()),
        ];
        headers.extend(Self::expiry_headers(&upload));
        if !upload.metadata.is_empty() {
            headers.push(("upload-metadata", encode_upload_metadata(&upload.metadata)));
        }
        Ok(tus_response(StatusCode::OK, headers))
    }

    /// Read a `PATCH` body into a spool, refusing more than `limit` bytes;
    /// `None` when the client went away mid-body.
    async fn read_chunk(
        &self,
        parts: &Parts,
        body: Body,
        limit: u64,
    ) -> Result<Option<(SpoolReader, u64)>, Refusal> {
        let too_large = || Refusal::from(TusUploadTooLargeException { max_bytes: limit });
        if let Some(declared) = header(&parts.headers, "content-length")
            && (declared.len() > TUS_MAX_INTEGER_HEADER_DIGITS
                || digits(Some(&declared)).is_some_and(|declared| declared > u128::from(limit)))
        {
            return Err(too_large());
        }
        let timeout: Duration = self.options.body_read_timeout;
        let mut spool: Spool = Spool::new(TUS_CHUNK_SPOOL_BYTES);
        let mut body: Body = body;
        loop {
            let frame = std::future::poll_fn(|context| {
                http_body::Body::poll_frame(std::pin::Pin::new(&mut body), context)
            });
            let piece: Bytes = match tokio::time::timeout(timeout, frame).await {
                Err(_) => {
                    return Err(TusBodyTimeoutException {
                        timeout_seconds: timeout.as_secs_f64(),
                    }
                    .into());
                }
                Ok(None) => break,
                Ok(Some(Err(_))) => return Ok(None),
                Ok(Some(Ok(frame))) => match frame.into_data() {
                    Ok(piece) => piece,
                    Err(_) => continue,
                },
            };
            if spool.size() + piece.len() as u64 > limit {
                return Err(too_large());
            }
            spool
                .write(&piece)
                .await
                .map_err(|error| Refusal::Server(Box::new(error)))?;
        }
        let size: u64 = spool.size();
        let reader: SpoolReader = spool
            .into_reader()
            .await
            .map_err(|error| Refusal::Server(Box::new(error)))?;
        Ok(Some((reader, size)))
    }

    async fn patch(&self, upload_id: String, request: Request) -> Result<Response, Refusal> {
        let (parts, body) = request.into_parts();
        let owner: Option<String> = self.owner(&parts).await?;
        let owner: Option<&str> = owner.as_deref();
        require_version(&parts.headers)?;
        let content_type: String = header(&parts.headers, "content-type").unwrap_or_default();
        let media_type: String =
            strip(content_type.split(';').next().unwrap_or_default()).to_lowercase();
        if media_type != TUS_CHUNK_CONTENT_TYPE {
            return Err(TusContentTypeException.into());
        }
        let offset: u128 = non_negative_header(&parts.headers, "upload-offset")?;
        self.owned(&upload_id, owner, false).await?;
        let Some(_guard) = self.store.locks().try_hold(&upload_id) else {
            return Err(TusUploadLockedException.into());
        };
        let mut upload: TusUpload = self.owned(&upload_id, owner, false).await?;
        if upload.completed() {
            return Err(TusUploadCompletedException {
                offset: upload.offset,
            }
            .into());
        }
        if offset != u128::from(upload.offset) {
            return Err(TusOffsetMismatchException {
                offset: upload.offset,
            }
            .into());
        }
        let remaining: u64 = upload.length - upload.offset;
        let limit: u64 = remaining.min(self.options.max_chunk_size);
        let Some((mut chunk, size)) = self.read_chunk(&parts, body, limit).await? else {
            tracing::info!(
                upload = %upload_id,
                "tus upload: client disconnected mid-chunk; nothing stored"
            );
            let mut response: Response = tus_response(StatusCode::BAD_REQUEST, Vec::new());
            response.extensions_mut().insert(DeliberateStatus);
            return Ok(response);
        };
        let min_chunk_size: u64 = self.store.min_chunk_size();
        if size < min_chunk_size && size < remaining {
            return Err(TusChunkTooSmallException {
                min_bytes: min_chunk_size,
            }
            .into());
        }
        if size > 0 {
            self.store
                .write(&upload, &mut chunk, size)
                .await
                .or_refuse()?;
            upload.offset += size;
            if upload.completed() {
                self.complete(&mut upload).await?;
            } else {
                upload.expires_at = self.expiry_from_now();
                self.store.save(&upload).await.or_refuse()?;
            }
        }
        let mut headers: Vec<(&'static str, String)> =
            vec![("upload-offset", upload.offset.to_string())];
        headers.extend(Self::expiry_headers(&upload));
        Ok(tus_response(StatusCode::NO_CONTENT, headers))
    }

    async fn delete(&self, upload_id: String, request: Request) -> Result<Response, Refusal> {
        let (parts, _body) = request.into_parts();
        let owner: Option<String> = self.owner(&parts).await?;
        let owner: Option<&str> = owner.as_deref();
        require_version(&parts.headers)?;
        self.owned(&upload_id, owner, true).await?;
        let Some(_guard) = self.store.locks().try_hold(&upload_id) else {
            return Err(TusUploadLockedException.into());
        };
        self.owned(&upload_id, owner, true).await?;
        self.store.delete(&upload_id).await.or_refuse()?;
        Ok(tus_response(StatusCode::NO_CONTENT, Vec::new()))
    }
}

/// Build the tus routes `createResumableUpload` talks to: Python's
/// `make_tus_router`.
///
/// `POST {prefix}` creates an upload and answers `201` with a relative
/// `Location`; `HEAD {prefix}/{id}` answers the stored `Upload-Offset`;
/// `PATCH {prefix}/{id}` writes a chunk at `Upload-Offset`; `DELETE
/// {prefix}/{id}` discards the upload. Every response carries
/// `Tus-Resumable: 1.0.0`, and so does every refusal (the router's own and
/// one from `current_user_id`); an unhandled failure answers the bare
/// `500` without it. Errors use the SDK envelope, so wrap the app with
/// [`register_exception_handlers`](crate::api::register_exception_handlers).
///
/// A `PATCH` takes the upload's lock **before** reading its body; a second
/// `PATCH` or `DELETE` meanwhile answers `409 TUS_UPLOAD_LOCKED` at once.
/// Under the lock: owner (`404`), expiry (`410`), already complete (`409
/// TUS_UPLOAD_COMPLETED`), offset (`409`), size (`413`), the store's
/// `min_chunk_size` (`400`). The `PATCH` that stores the last byte
/// finalizes the upload and calls `on_complete`, exactly once. An empty
/// `PATCH` writes nothing and does not renew the expiry.
///
/// Merge the router at the app root: `prefix` is the full path.
///
/// ```
/// use std::sync::Arc;
/// use tempest_rust_sdk::storage::{
///     LocalTusStore, TusRouterOptions, TusStore, make_tus_router,
/// };
///
/// let store: Arc<dyn TusStore> = Arc::new(LocalTusStore::new("/var/lib/app/tus"));
/// let app: axum::Router = make_tus_router(store, TusRouterOptions::default());
/// # let _ = app;
/// ```
pub fn make_tus_router(store: Arc<dyn TusStore>, options: TusRouterOptions) -> Router {
    let prefix: String = options.prefix.clone();
    let tus: Arc<Tus> = Arc::new(Tus { store, options });
    let (create, head, patch, delete) = (Arc::clone(&tus), Arc::clone(&tus), Arc::clone(&tus), tus);
    Router::new()
        .route(
            &prefix,
            post(move |request: Request| async move { answer(create.create(request).await) }),
        )
        .route(
            &format!("{prefix}/{{upload_id}}"),
            axum::routing::head(
                move |Path(upload_id): Path<String>, request: Request| async move {
                    answer(head.head(upload_id, request).await)
                },
            )
            .patch(
                move |Path(upload_id): Path<String>, request: Request| async move {
                    answer(patch.patch(upload_id, request).await)
                },
            )
            .delete(
                move |Path(upload_id): Path<String>, request: Request| async move {
                    answer(delete.delete(upload_id, request).await)
                },
            ),
        )
}
