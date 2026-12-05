//! `Idempotency-Key` middleware for safe mutation retries, the Python
//! `IdempotencyMiddleware`.

use std::collections::HashMap;
use std::fmt::{self, Write};
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError};
use std::task::{Context, Poll};
use std::time::Duration;

use axum::body::{Body, Bytes, to_bytes};
use axum::extract::Request;
use axum::http::header::{CONTENT_LENGTH, CONTENT_TYPE, SET_COOKIE};
use axum::http::request::Parts;
use axum::http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use http_body::Body as _;
use sha2::{Digest, Sha256};
use tokio::time::Instant;
use tower::{Layer, Service};

use crate::exceptions::AppError;
use crate::python::strip;
use crate::schemas::link_headers::unquote;

/// The header canonical to the industry: Stripe, AWS and GitHub all use it.
pub const IDEMPOTENCY_HEADER: &str = "Idempotency-Key";

/// Request headers digested into the caller identity when nothing else is
/// configured: bearer tokens, sessions, the `X-Token` of the token
/// dependency and the conventional API-key header.
pub const DEFAULT_CREDENTIAL_HEADERS: [&str; 4] =
    ["authorization", "cookie", "x-token", "x-api-key"];

/// Media types whose bodies are produced until the client goes away, so
/// they are never buffered.
pub const UNBUFFERED_MEDIA_TYPES: [&str; 2] = ["text/event-stream", "multipart/x-mixed-replace"];

const KEY_REUSED_CODE: &str = "IDEMPOTENCY_KEY_REUSED";

/// A response stored under an idempotency key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CachedResponse {
    /// HTTP status of the original response.
    pub status_code: u16,
    /// Response headers as `(name, value)` pairs, Latin-1 decoded, without
    /// `Set-Cookie`; duplicates kept in order.
    pub headers: Vec<(String, String)>,
    /// The raw response body.
    pub body: Bytes,
    /// Digest of the request that produced the response (method, path,
    /// query and body). A replay needs the same one.
    pub fingerprint: String,
}

/// The future an [`IdempotencyStore`] method returns.
pub type StoreFuture<'a, T> = Pin<Box<dyn Future<Output = Result<T, AppError>> + Send + 'a>>;

/// Backend that caches responses by key, Python's `IdempotencyStore`.
///
/// An error fails the request with that error's envelope, as an exception
/// from the Python store reaches the catch-all handler. A multi-replica
/// deployment needs a shared store (Redis); implement the two methods over
/// its client.
pub trait IdempotencyStore: Send + Sync + 'static {
    /// The cached response for `key`, or `None` on a miss.
    fn get<'a>(&'a self, key: &'a str) -> StoreFuture<'a, Option<CachedResponse>>;

    /// Store `response` under `key` for `ttl_seconds`.
    fn set<'a>(
        &'a self,
        key: &'a str,
        response: CachedResponse,
        ttl_seconds: u64,
    ) -> StoreFuture<'a, ()>;
}

/// In-process [`IdempotencyStore`] with TTL eviction, Python's
/// `MemoryIdempotencyStore`.
///
/// Single replica only. Expiry is checked on access, on tokio's clock (so a
/// test can pause and advance it); no background task cleans the map, so set
/// a sensible TTL. An entry stays valid at its expiry instant and is gone
/// right after.
#[derive(Debug, Default)]
pub struct MemoryIdempotencyStore {
    entries: Mutex<HashMap<String, (Option<Instant>, CachedResponse)>>,
}

impl MemoryIdempotencyStore {
    /// An empty store.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }
}

impl IdempotencyStore for MemoryIdempotencyStore {
    fn get<'a>(&'a self, key: &'a str) -> StoreFuture<'a, Option<CachedResponse>> {
        let mut entries = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
        let found: Option<CachedResponse> = match entries.get(key) {
            Some((Some(expires_at), _)) if *expires_at < Instant::now() => {
                entries.remove(key);
                None
            }
            Some((_, response)) => Some(response.clone()),
            None => None,
        };
        Box::pin(async move { Ok(found) })
    }

    fn set<'a>(
        &'a self,
        key: &'a str,
        response: CachedResponse,
        ttl_seconds: u64,
    ) -> StoreFuture<'a, ()> {
        let expires_at: Option<Instant> =
            Instant::now().checked_add(Duration::from_secs(ttl_seconds));
        self.entries
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(key.to_owned(), (expires_at, response));
        Box::pin(async { Ok(()) })
    }
}

/// Returns the caller identity folded into the cache key; `""` is
/// anonymous.
pub type PrincipalResolver = Arc<dyn Fn(&Parts) -> String + Send + Sync>;

/// Options of [`IdempotencyMiddleware`], the keyword arguments of the
/// Python constructor.
#[derive(Clone)]
pub struct IdempotencyOptions {
    /// How long a response stays replayable. Stripe's 24 hours by default.
    pub ttl_seconds: u64,
    /// Header carrying the key.
    pub header_name: String,
    /// Caller identity; `None` digests [`credential_headers`](Self::credential_headers).
    /// Derive it from a credential the resolver **verifies**: the middleware
    /// runs before any extractor, so a plain client header isolates nothing.
    pub principal_resolver: Option<PrincipalResolver>,
    /// Whether a `5xx` is stored and replayed. `false` lets the retry reach
    /// the handler.
    pub cache_server_errors: bool,
    /// Request headers digested into the identity; case and surrounding
    /// whitespace are ignored, duplicates and blanks dropped.
    pub credential_headers: Vec<String>,
    /// Whether requests without identity share one cached scope. `false`
    /// passes them to the handler uncached: login carries the secret in the
    /// body, and a shared scope would replay one caller's tokens to another.
    pub allow_anonymous: bool,
}

impl Default for IdempotencyOptions {
    fn default() -> Self {
        Self {
            ttl_seconds: 24 * 3600,
            header_name: IDEMPOTENCY_HEADER.to_owned(),
            principal_resolver: None,
            cache_server_errors: false,
            credential_headers: DEFAULT_CREDENTIAL_HEADERS
                .iter()
                .map(|name| (*name).to_owned())
                .collect(),
            allow_anonymous: false,
        }
    }
}

impl fmt::Debug for IdempotencyOptions {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("IdempotencyOptions")
            .field("ttl_seconds", &self.ttl_seconds)
            .field("header_name", &self.header_name)
            .field("principal_resolver", &self.principal_resolver.is_some())
            .field("cache_server_errors", &self.cache_server_errors)
            .field("credential_headers", &self.credential_headers)
            .field("allow_anonymous", &self.allow_anonymous)
            .finish()
    }
}

/// [`IdempotencyOptions::credential_headers`] names no header: every
/// request would look anonymous. Python's `ValueError`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IdempotencyConfigError;

impl fmt::Display for IdempotencyConfigError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("credential_headers must name at least one header")
    }
}

impl std::error::Error for IdempotencyConfigError {}

type LockMap = Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>;

struct IdempotencyConfig {
    store: Arc<dyn IdempotencyStore>,
    options: IdempotencyOptions,
    locks: LockMap,
}

/// Cache responses by `Idempotency-Key` and replay them to retries.
///
/// Only `POST`, `PUT`, `PATCH` and `DELETE` with a non-empty key are
/// eligible. The entry is scoped per `(caller, method, path, key)`, the
/// caller being a digest of the credential headers; a request without
/// credentials passes through uncached unless
/// [`allow_anonymous`](IdempotencyOptions::allow_anonymous). A hit replays
/// only when method, path, query and body match the request that created
/// it; otherwise it is answered `422`
/// `{"detail":"Idempotency-Key was already used for a different request","code":"IDEMPOTENCY_KEY_REUSED","details":{}}`.
/// Concurrent requests with one key are serialized in this process, so the
/// second replays the first instead of running the handler again.
///
/// `Set-Cookie` is never replayed, a `5xx` is not stored by default, and a
/// body that may never end (an event stream, or one without a known length)
/// passes through without being buffered or stored.
///
/// Add it **after** [`register_exception_handlers`](super::register_exception_handlers),
/// so the stored error envelopes are the final ones, as the Python
/// middleware wraps the exception handlers.
///
/// ```
/// use std::sync::Arc;
/// use axum::{Router, routing::post};
/// use tempest_rust_sdk::api::{IdempotencyMiddleware, IdempotencyOptions, MemoryIdempotencyStore};
///
/// let idempotency: IdempotencyMiddleware =
///     IdempotencyMiddleware::new(Arc::new(MemoryIdempotencyStore::new()), IdempotencyOptions::default())
///         .unwrap();
/// let app: Router = Router::new()
///     .route("/api/orders", post(|| async { "created" }))
///     .layer(idempotency);
/// ```
#[derive(Clone)]
pub struct IdempotencyMiddleware {
    config: Arc<IdempotencyConfig>,
}

impl fmt::Debug for IdempotencyMiddleware {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("IdempotencyMiddleware")
            .field("options", &self.config.options)
            .finish_non_exhaustive()
    }
}

impl IdempotencyMiddleware {
    /// Cache in `store`, configured by `options`.
    ///
    /// # Errors
    ///
    /// [`IdempotencyConfigError`] when `credential_headers` is empty after
    /// dropping blanks.
    pub fn new(
        store: Arc<dyn IdempotencyStore>,
        mut options: IdempotencyOptions,
    ) -> Result<Self, IdempotencyConfigError> {
        let mut normalized: Vec<String> = Vec::new();
        for name in &options.credential_headers {
            let name: String = strip(name).to_lowercase();
            if !name.is_empty() && !normalized.contains(&name) {
                normalized.push(name);
            }
        }
        if normalized.is_empty() {
            return Err(IdempotencyConfigError);
        }
        options.credential_headers = normalized;
        Ok(Self {
            config: Arc::new(IdempotencyConfig {
                store,
                options,
                locks: Mutex::new(HashMap::new()),
            }),
        })
    }
}

impl<S> Layer<S> for IdempotencyMiddleware {
    type Service = IdempotencyService<S>;

    fn layer(&self, inner: S) -> Self::Service {
        IdempotencyService {
            inner,
            config: Arc::clone(&self.config),
        }
    }
}

/// The service [`IdempotencyMiddleware`] wraps around the app.
#[derive(Clone)]
pub struct IdempotencyService<S> {
    inner: S,
    config: Arc<IdempotencyConfig>,
}

impl<S> fmt::Debug for IdempotencyService<S> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("IdempotencyService")
            .finish_non_exhaustive()
    }
}

fn latin1(bytes: &[u8]) -> String {
    bytes.iter().copied().map(char::from).collect()
}

fn latin1_bytes(text: &str) -> Vec<u8> {
    text.chars()
        .map(|character| u8::try_from(u32::from(character)).unwrap_or(b'?'))
        .collect()
}

fn header(headers: &HeaderMap, name: &str) -> String {
    headers
        .get(name)
        .map(|value| latin1(value.as_bytes()))
        .unwrap_or_default()
}

/// Python's `credential_digest(...)[:32]`, `""` when no credential header
/// is present.
fn credential_principal(headers: &HeaderMap, names: &[String]) -> String {
    let values: Vec<String> = names.iter().map(|name| header(headers, name)).collect();
    if values.iter().all(String::is_empty) {
        return String::new();
    }
    let raw: String = names
        .iter()
        .zip(&values)
        .map(|(name, value)| format!("{name}={value}"))
        .collect::<Vec<String>>()
        .join("|");
    let mut digest: String = hex(&Sha256::digest(raw.as_bytes()));
    digest.truncate(32);
    digest
}

fn hex(bytes: &[u8]) -> String {
    bytes
        .iter()
        .fold(String::with_capacity(bytes.len() * 2), |mut text, byte| {
            let _ = write!(text, "{byte:02x}");
            text
        })
}

/// Digest of method, path, query and body, each length-prefixed (8 bytes,
/// big-endian) so two requests can never concatenate into the same input.
fn request_fingerprint(method: &str, path: &str, query: &str, body: &[u8]) -> String {
    let mut digest: Sha256 = Sha256::new();
    for part in [method.as_bytes(), path.as_bytes(), query.as_bytes(), body] {
        digest.update(u64::try_from(part.len()).unwrap_or(u64::MAX).to_be_bytes());
        digest.update(part);
    }
    hex(&digest.finalize())
}

fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
    left.len() == right.len()
        && left
            .iter()
            .zip(right)
            .fold(0_u8, |difference, (a, b)| difference | (a ^ b))
            == 0
}

/// Whether draining `response` could block until the client leaves: an
/// unbuffered media type, or no `Content-Length` and no exact body size.
fn is_unbounded_stream(response: &Response) -> bool {
    let media_type: String = response
        .headers()
        .get(CONTENT_TYPE)
        .map(|value| latin1(value.as_bytes()))
        .unwrap_or_default()
        .split(';')
        .next()
        .map(|media| strip(media).to_lowercase())
        .unwrap_or_default();
    UNBUFFERED_MEDIA_TYPES.contains(&media_type.as_str())
        || (!response.headers().contains_key(CONTENT_LENGTH)
            && response.body().size_hint().exact().is_none())
}

fn key_reused(header_name: &str) -> Response {
    let body: String = serde_json::json!({
        "detail": format!("{header_name} was already used for a different request"),
        "code": KEY_REUSED_CODE,
        "details": {},
    })
    .to_string();
    let mut response: Response = Response::new(Body::from(body));
    *response.status_mut() = StatusCode::UNPROCESSABLE_ENTITY;
    response
        .headers_mut()
        .insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    response
}

fn replay(cached: CachedResponse) -> Response {
    let mut response: Response = Response::new(Body::from(cached.body));
    *response.status_mut() =
        StatusCode::from_u16(cached.status_code).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    for (name, value) in &cached.headers {
        if let (Ok(name), Ok(value)) = (
            HeaderName::from_bytes(name.as_bytes()),
            HeaderValue::from_bytes(&latin1_bytes(value)),
        ) {
            response.headers_mut().append(name, value);
        }
    }
    response
}

impl IdempotencyConfig {
    fn principal(&self, parts: &Parts) -> String {
        self.options.principal_resolver.as_ref().map_or_else(
            || credential_principal(&parts.headers, &self.options.credential_headers),
            |resolve| resolve(parts),
        )
    }

    fn lock_for(&self, cache_key: &str) -> Arc<tokio::sync::Mutex<()>> {
        let mut locks = self.locks.lock().unwrap_or_else(PoisonError::into_inner);
        Arc::clone(locks.entry(cache_key.to_owned()).or_default())
    }

    /// Drop the lock of `cache_key` once nobody else holds or awaits it, so
    /// the map does not grow once per key seen.
    fn release(&self, cache_key: &str, lock: &Arc<tokio::sync::Mutex<()>>) {
        let mut locks = self.locks.lock().unwrap_or_else(PoisonError::into_inner);
        if Arc::strong_count(lock) == 2 {
            locks.remove(cache_key);
        }
    }

    async fn store_get(&self, key: &str) -> Result<Option<CachedResponse>, AppError> {
        self.store.get(key).await
    }

    async fn dispatch_locked<S>(
        &self,
        mut inner: S,
        parts: Parts,
        body: Bytes,
        cache_key: &str,
        fingerprint: String,
    ) -> Result<Response, S::Error>
    where
        S: Service<Request, Response = Response>,
    {
        match self.store_get(cache_key).await {
            Err(error) => return Ok(error.into_response()),
            Ok(Some(cached)) => {
                if !constant_time_eq(cached.fingerprint.as_bytes(), fingerprint.as_bytes()) {
                    return Ok(key_reused(&self.options.header_name));
                }
                return Ok(replay(cached));
            }
            Ok(None) => {}
        }
        let response: Response = inner
            .call(Request::from_parts(parts, Body::from(body)))
            .await?;
        if is_unbounded_stream(&response) {
            return Ok(response);
        }
        let (parts, body) = response.into_parts();
        let Ok(body) = to_bytes(body, usize::MAX).await else {
            return Ok(AppError::default().into_response());
        };
        if self.options.cache_server_errors || parts.status.as_u16() < 500 {
            let cached: CachedResponse = CachedResponse {
                status_code: parts.status.as_u16(),
                headers: parts
                    .headers
                    .iter()
                    .filter(|(name, _)| *name != SET_COOKIE)
                    .map(|(name, value)| (name.as_str().to_owned(), latin1(value.as_bytes())))
                    .collect(),
                body: body.clone(),
                fingerprint,
            };
            if let Err(error) = self
                .store
                .set(cache_key, cached, self.options.ttl_seconds)
                .await
            {
                return Ok(error.into_response());
            }
        }
        Ok(Response::from_parts(parts, Body::from(body)))
    }
}

type BoxFuture<T, E> = Pin<Box<dyn Future<Output = Result<T, E>> + Send>>;

fn is_mutating(method: &Method) -> bool {
    [Method::POST, Method::PUT, Method::PATCH, Method::DELETE].contains(method)
}

impl<S> Service<Request> for IdempotencyService<S>
where
    S: Service<Request, Response = Response> + Clone + Send + 'static,
    S::Future: Send + 'static,
    S::Error: Send + 'static,
{
    type Response = Response;
    type Error = S::Error;
    type Future = BoxFuture<Response, S::Error>;

    fn poll_ready(&mut self, context: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        self.inner.poll_ready(context)
    }

    fn call(&mut self, request: Request) -> Self::Future {
        let config: Arc<IdempotencyConfig> = Arc::clone(&self.config);
        let key: String = header(request.headers(), &config.options.header_name);
        if !is_mutating(request.method()) || key.is_empty() {
            return Box::pin(self.inner.call(request));
        }
        let (parts, body) = request.into_parts();
        let principal: String = config.principal(&parts);
        if principal.is_empty() && !config.options.allow_anonymous {
            return Box::pin(self.inner.call(Request::from_parts(parts, body)));
        }
        let clone: S = self.inner.clone();
        let inner: S = std::mem::replace(&mut self.inner, clone);
        Box::pin(async move {
            let path: String = unquote(parts.uri.path());
            let method: String = parts.method.as_str().to_owned();
            let cache_key: String = format!("{principal}:{method}:{path}:{key}");
            let Ok(body) = to_bytes(body, usize::MAX).await else {
                return Ok(
                    (StatusCode::BAD_REQUEST, "Failed to read the request body").into_response()
                );
            };
            let fingerprint: String =
                request_fingerprint(&method, &path, parts.uri.query().unwrap_or(""), &body);
            let lock: Arc<tokio::sync::Mutex<()>> = config.lock_for(&cache_key);
            let outcome: Result<Response, S::Error> = {
                let _guard = lock.lock().await;
                config
                    .dispatch_locked(inner, parts, body, &cache_key, fingerprint)
                    .await
            };
            config.release(&cache_key, &lock);
            outcome
        })
    }
}

#[cfg(test)]
mod tests {
    use super::{credential_principal, request_fingerprint};
    use axum::http::HeaderMap;

    #[test]
    fn the_digests_are_the_python_ones() {
        assert_eq!(
            request_fingerprint("POST", "/items", "a=1", b"{}"),
            "2b2d4e4aaec47744bb8a1207fae5d54059fad66d0d01b1423eea155d0c93fdbd"
        );
        let mut headers: HeaderMap = HeaderMap::new();
        headers.insert("authorization", "Bearer token-a".parse().unwrap());
        assert_eq!(
            credential_principal(&headers, &["authorization".to_owned(), "cookie".to_owned()]),
            "415bad81397753b262452842e31b40a4"
        );
    }
}
