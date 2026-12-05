//! A rate limit on one route, Python's `make_rate_limit_dependency`.

use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};

use axum::body::{Body, Bytes, to_bytes};
use axum::extract::{MatchedPath, Request};
use axum::http::request::Parts;
use axum::response::{IntoResponse, Response};
use tower::{Layer, Service};

use super::keys::{RateLimitKeyFunc, key_by_ip};
use super::middleware::insert_headers;
use super::store::{
    HeaderSwitches, RateLimitConfigError, RateLimitResult, RateLimitStore, rate_limit_details,
    rate_limit_headers, validate_window,
};
use crate::api::RequestValidationError;
use crate::exceptions::{AppError, AppException, TooManyRequestsException};

/// The optional keyword arguments of [`make_rate_limit_dependency`], with
/// Python's defaults.
#[derive(Debug, Clone)]
pub struct RateLimitDependencyOptions {
    /// The key functions; each request counts against every key they
    /// produce. `None` keys on the client IP resolved with
    /// `trusted_ip_header`. `Some(vec![])` produces no key, so nothing is
    /// limited.
    pub key: Option<Vec<RateLimitKeyFunc>>,
    /// The single edge-set header holding the real client IP, for the
    /// default key only. With `key`, pass it to
    /// [`key_by_ip`] inside `key` instead.
    pub trusted_ip_header: Option<String>,
    /// Prefix of every bucket. `None` uses the route's
    /// `"<METHOD> <path template>"`, so each route gets its own budget;
    /// the same string on several routes makes them share one.
    pub scope: Option<String>,
    /// Emit `RateLimit-*`. Default `true`.
    pub limit_headers: bool,
    /// Emit `Retry-After` on the `429`. Default `true`.
    pub retry_after_header: bool,
    /// `detail` of the `429` envelope. Default `"Too many requests"`.
    pub error_message: String,
    /// `code` of the `429` envelope. Default `"TOO_MANY_REQUESTS"`.
    pub error_code: String,
}

impl Default for RateLimitDependencyOptions {
    fn default() -> Self {
        Self {
            key: None,
            trusted_ip_header: None,
            scope: None,
            limit_headers: true,
            retry_after_header: true,
            error_message: TooManyRequestsException::MESSAGE.to_owned(),
            error_code: TooManyRequestsException::CODE.to_owned(),
        }
    }
}

struct Config {
    store: Arc<dyn RateLimitStore>,
    max_requests: u64,
    window_seconds: f64,
    funcs: Vec<RateLimitKeyFunc>,
    reads_body: bool,
    scope: Option<String>,
    switches: HeaderSwitches,
    error_message: String,
    error_code: String,
}

/// Rate-limit the route it is attached to; built by
/// [`make_rate_limit_dependency`].
///
/// A `tower::Layer` for `.route_layer`, not an extractor: an accepted
/// request gets `RateLimit-Limit` / `RateLimit-Remaining` on its response,
/// which an extractor cannot write.
#[derive(Clone)]
pub struct RateLimitDependency {
    config: Arc<Config>,
}

impl fmt::Debug for RateLimitDependency {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("RateLimitDependency")
            .field("max_requests", &self.config.max_requests)
            .field("window_seconds", &self.config.window_seconds)
            .field("scope", &self.config.scope)
            .finish_non_exhaustive()
    }
}

/// Build a rate limit for one route (or a router), attached with
/// `.route_layer(limit)`.
///
/// Each request is counted against every key the `key` functions produce,
/// in order; the first key over `max_requests` inside `window_seconds`
/// refuses it with `429`, and the keys after it are not spent. The refusal
/// is a [`TooManyRequestsException`] (code `error_code`) with the same
/// `details` and headers [`RateLimitMiddleware`](super::RateLimitMiddleware)
/// writes, as an [`AppError`]: the exception handlers localize its
/// `detail`, which the middleware's answer is not.
///
/// An accepted request gets `RateLimit-Limit` and the lowest
/// `RateLimit-Remaining` across its keys. A response that is an error
/// envelope ([`AppError`] or the `422`) does not, as in Python, where the
/// exception handlers build a new response.
///
/// ```
/// use std::sync::Arc;
/// use axum::{Router, routing::post};
/// use tempest_rust_sdk::api::{
///     KeyByBodyFieldOptions, MemoryRateLimitStore, RateLimitDependencyOptions, RateLimitStore,
///     key_by_body_field, key_by_ip, make_rate_limit_dependency,
/// };
///
/// let store: Arc<dyn RateLimitStore> = Arc::new(MemoryRateLimitStore::new());
/// let limit = make_rate_limit_dependency(store, 5, 3600.0, RateLimitDependencyOptions {
///     key: Some(vec![
///         key_by_ip(Some("x-real-ip")).into(),
///         key_by_body_field("email", KeyByBodyFieldOptions::default()),
///     ]),
///     ..RateLimitDependencyOptions::default()
/// })
/// .unwrap();
/// let app: Router = Router::new()
///     .route("/api/invites", post(|| async { "sent" }))
///     .route_layer(limit);
/// ```
///
/// # Errors
///
/// [`RateLimitConfigError`] when `max_requests < 1`, `window_seconds <= 0`,
/// or both `key` and `trusted_ip_header` are set (the header would be
/// ignored), with Python's messages.
pub fn make_rate_limit_dependency(
    store: Arc<dyn RateLimitStore>,
    max_requests: u64,
    window_seconds: f64,
    options: RateLimitDependencyOptions,
) -> Result<RateLimitDependency, RateLimitConfigError> {
    validate_window(max_requests, window_seconds)?;
    if options.key.is_some() && options.trusted_ip_header.is_some() {
        return Err(RateLimitConfigError(
            "trusted_ip_header only shapes the default key; with key= pass it to \
             key_by_ip(trusted_header=...) inside key instead"
                .to_owned(),
        ));
    }
    let funcs: Vec<RateLimitKeyFunc> = options
        .key
        .unwrap_or_else(|| vec![key_by_ip(options.trusted_ip_header.as_deref()).into()]);
    Ok(RateLimitDependency {
        config: Arc::new(Config {
            store,
            max_requests,
            window_seconds,
            reads_body: funcs.iter().any(RateLimitKeyFunc::reads_body),
            funcs,
            scope: options.scope,
            switches: HeaderSwitches {
                limit_headers: options.limit_headers,
                retry_after_header: options.retry_after_header,
            },
            error_message: options.error_message,
            error_code: options.error_code,
        }),
    })
}

impl<S> Layer<S> for RateLimitDependency {
    type Service = RateLimitDependencyService<S>;

    fn layer(&self, inner: S) -> Self::Service {
        RateLimitDependencyService {
            inner,
            config: Arc::clone(&self.config),
        }
    }
}

/// The service [`RateLimitDependency`] wraps around a route.
#[derive(Clone)]
pub struct RateLimitDependencyService<S> {
    inner: S,
    config: Arc<Config>,
}

impl<S: fmt::Debug> fmt::Debug for RateLimitDependencyService<S> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("RateLimitDependencyService")
            .field("inner", &self.inner)
            .finish_non_exhaustive()
    }
}

/// `"<METHOD> <path template>"`, the literal path when no route matched.
fn route_scope(parts: &Parts) -> String {
    let path: &str = parts
        .extensions
        .get::<MatchedPath>()
        .map_or_else(|| parts.uri.path(), MatchedPath::as_str);
    format!("{} {path}", parts.method)
}

/// The outcome of counting a request against its keys.
enum Verdict {
    Unlimited,
    Accepted(Vec<(String, String)>),
    Refused(Response),
}

impl Config {
    async fn judge(&self, parts: &Parts, body: &[u8]) -> Result<Verdict, AppError> {
        let keys: Vec<String> = self
            .funcs
            .iter()
            .flat_map(|func| func.keys(parts, body))
            .collect();
        if keys.is_empty() {
            return Ok(Verdict::Unlimited);
        }
        let prefix: String = self.scope.clone().unwrap_or_else(|| route_scope(parts));
        let mut remaining: u64 = self.max_requests;
        for bucket in keys {
            let result: RateLimitResult = self
                .store
                .hit(
                    &format!("{prefix}:{bucket}"),
                    self.max_requests,
                    self.window_seconds,
                )
                .await
                .map_err(|error| {
                    tracing::error!(error = %error, "rate limit store failed");
                    AppError::default()
                })?;
            if !result.allowed {
                let mut refusal: AppError = TooManyRequestsException {
                    message: Some(self.error_message.clone()),
                    details: rate_limit_details(result.retry_after, self.max_requests),
                    headers: rate_limit_headers(
                        self.max_requests,
                        0,
                        Some(result.retry_after),
                        Some(result.retry_after),
                        self.switches,
                    ),
                    ..TooManyRequestsException::default()
                }
                .into();
                refusal.code.clone_from(&self.error_code);
                return Ok(Verdict::Refused(refusal.into_response()));
            }
            remaining = remaining.min(result.remaining);
        }
        Ok(Verdict::Accepted(rate_limit_headers(
            self.max_requests,
            remaining,
            None,
            None,
            self.switches,
        )))
    }
}

type BoxFuture<T, E> = Pin<Box<dyn Future<Output = Result<T, E>> + Send>>;

impl<S> Service<Request> for RateLimitDependencyService<S>
where
    S: Service<Request, Response = Response> + Clone + Send + 'static,
    S::Future: Send + 'static,
{
    type Response = Response;
    type Error = S::Error;
    type Future = BoxFuture<Response, S::Error>;

    fn poll_ready(&mut self, context: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        self.inner.poll_ready(context)
    }

    fn call(&mut self, request: Request) -> Self::Future {
        let clone: S = self.inner.clone();
        let mut inner: S = std::mem::replace(&mut self.inner, clone);
        let config: Arc<Config> = Arc::clone(&self.config);
        Box::pin(async move {
            let (parts, body) = request.into_parts();
            let (body, bytes): (Body, Bytes) = if config.reads_body {
                match to_bytes(body, usize::MAX).await {
                    Ok(bytes) => (Body::from(bytes.clone()), bytes),
                    Err(error) => {
                        tracing::warn!(error = %error, "rate limit could not read the body");
                        return Ok(AppError::default().into_response());
                    }
                }
            } else {
                (body, Bytes::new())
            };
            let verdict: Verdict = match config.judge(&parts, &bytes).await {
                Ok(verdict) => verdict,
                Err(error) => return Ok(error.into_response()),
            };
            let headers: Vec<(String, String)> = match verdict {
                Verdict::Refused(response) => return Ok(response),
                Verdict::Unlimited => Vec::new(),
                Verdict::Accepted(headers) => headers,
            };
            let mut response: Response = inner.call(Request::from_parts(parts, body)).await?;
            let is_error_envelope: bool = response.extensions().get::<AppError>().is_some()
                || response
                    .extensions()
                    .get::<RequestValidationError>()
                    .is_some();
            if !is_error_envelope {
                insert_headers(&mut response, &headers);
            }
            Ok(response)
        })
    }
}
