//! The application-wide sliding-window rate limit.

use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};

use axum::body::Body;
use axum::extract::Request;
use axum::http::header::CONTENT_TYPE;
use axum::http::{HeaderName, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use tower::{Layer, Service};

use super::keys::RateLimitKeyFn;
use super::quota::{MemoryQuotaStore, QuotaResult, QuotaStore, RateLimitPolicy};
use super::store::{
    HeaderSwitches, MemoryRateLimitStore, RateLimitConfigError, RateLimitResult, RateLimitStore,
    rate_limit_details, rate_limit_headers, validate_window,
};
use crate::api::client_ip::get_client_ip_from_scope;
use crate::api::exempt::PathExemption;
use crate::exceptions::{AppError, AppException, TooManyRequestsException};

/// The keyword arguments of [`RateLimitMiddleware::new`], with Python's
/// defaults.
#[derive(Clone)]
pub struct RateLimitOptions {
    /// Requests allowed per key inside the window. Default `60`.
    pub max_requests: u64,
    /// Sliding-window length in seconds. Default `60.0`.
    pub window_seconds: f64,
    /// Builds the bucket key from the request; wins over
    /// `trusted_ip_header`. `None` keys on the client IP. See the
    /// `key_by_*` factories for per-user, per-tenant and per-API-key keys.
    pub key_func: Option<RateLimitKeyFn>,
    /// The single edge-set header holding the real client IP
    /// (`"x-real-ip"`), used when `key_func` is `None`. `None` keys on the
    /// transport peer, which is the proxy once one fronts the app: every
    /// client then shares one bucket.
    pub trusted_ip_header: Option<String>,
    /// The counter backend. `None` is an in-process
    /// [`MemoryRateLimitStore`].
    pub store: Option<Arc<dyn RateLimitStore>>,
    /// Policy mode: the rules (token buckets, per-plan quotas) resolved per
    /// request, in place of `max_requests` / `window_seconds`. See
    /// [`PlanRateLimitPolicy`](super::PlanRateLimitPolicy). Excludes `store`.
    pub policy: Option<Arc<dyn RateLimitPolicy>>,
    /// The counters of the policy mode. `None` is an in-process
    /// [`MemoryQuotaStore`]; use a
    /// [`RedisQuotaStore`](crate::api::RedisQuotaStore) across replicas.
    /// Ignored without `policy`.
    pub quota_store: Option<Arc<dyn QuotaStore>>,
    /// Paths skipped entirely, matched by equality.
    pub exempt_paths: Vec<String>,
    /// Path prefixes skipped entirely. Textual: `/api/sse` also covers
    /// `/api/sse-legacy`. Prefer `exempt_paths`: an exemption is a hole.
    pub exempt_prefixes: Vec<String>,
    /// Add `Retry-After` to the `429`. Default `true`.
    pub retry_after_header: bool,
    /// Advertise `RateLimit-Limit` / `RateLimit-Remaining`, plus
    /// `RateLimit-Reset` on the `429` (an accepted request has no known
    /// reset). Default `true`.
    pub limit_headers: bool,
    /// `detail` of the `429` envelope. Default `"Too many requests"`.
    pub error_message: String,
    /// `code` of the `429` envelope. Default `"TOO_MANY_REQUESTS"`, the
    /// code of [`TooManyRequestsException`].
    pub error_code: String,
}

impl Default for RateLimitOptions {
    fn default() -> Self {
        Self {
            max_requests: 60,
            window_seconds: 60.0,
            key_func: None,
            trusted_ip_header: None,
            store: None,
            policy: None,
            quota_store: None,
            exempt_paths: Vec::new(),
            exempt_prefixes: Vec::new(),
            retry_after_header: true,
            limit_headers: true,
            error_message: TooManyRequestsException::MESSAGE.to_owned(),
            error_code: TooManyRequestsException::CODE.to_owned(),
        }
    }
}

impl fmt::Debug for RateLimitOptions {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("RateLimitOptions")
            .field("max_requests", &self.max_requests)
            .field("window_seconds", &self.window_seconds)
            .field("trusted_ip_header", &self.trusted_ip_header)
            .field("policy", &self.policy.is_some())
            .field("exempt_paths", &self.exempt_paths)
            .field("exempt_prefixes", &self.exempt_prefixes)
            .field("retry_after_header", &self.retry_after_header)
            .field("limit_headers", &self.limit_headers)
            .field("error_message", &self.error_message)
            .field("error_code", &self.error_code)
            .finish_non_exhaustive()
    }
}

struct Config {
    max_requests: u64,
    window_seconds: f64,
    key_func: RateLimitKeyFn,
    store: Arc<dyn RateLimitStore>,
    policy: Option<Arc<dyn RateLimitPolicy>>,
    quota_store: Arc<dyn QuotaStore>,
    exemption: PathExemption,
    switches: HeaderSwitches,
    error_message: String,
    error_code: String,
}

/// Limit every request of the app, the Python `RateLimitMiddleware`.
///
/// Each key (the client IP by default) gets at most `max_requests` inside
/// every `window_seconds`; the excess is answered `429` with the SDK
/// envelope, `{"detail":"Too many requests","code":"TOO_MANY_REQUESTS",
/// "details":{"retry_after_seconds":N,"limit":M}}`, plus `Retry-After` and
/// `RateLimit-*`. A store that fails answers `500`; wrap it in
/// [`FailOpenRateLimitStore`](super::FailOpenRateLimitStore) to let
/// requests through instead.
///
/// Apply it with `.layer`, outside the routes: it counts unknown paths
/// too, as the Python middleware runs before routing.
///
/// ```
/// use axum::{Router, routing::get};
/// use tempest_rust_sdk::api::{RateLimitMiddleware, RateLimitOptions};
///
/// let limiter = RateLimitMiddleware::new(RateLimitOptions {
///     max_requests: 100,
///     trusted_ip_header: Some("x-real-ip".to_owned()),
///     exempt_paths: vec!["/health/liveness".to_owned()],
///     ..RateLimitOptions::default()
/// })
/// .unwrap();
/// let app: Router = Router::new().route("/items", get(|| async { "ok" })).layer(limiter);
/// ```
#[derive(Clone)]
pub struct RateLimitMiddleware {
    config: Arc<Config>,
}

impl fmt::Debug for RateLimitMiddleware {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("RateLimitMiddleware")
            .field("max_requests", &self.config.max_requests)
            .field("window_seconds", &self.config.window_seconds)
            .finish_non_exhaustive()
    }
}

impl RateLimitMiddleware {
    /// The middleware configured by `options`.
    ///
    /// # Errors
    ///
    /// [`RateLimitConfigError`] when `max_requests < 1`,
    /// `window_seconds <= 0`, or both `store` and `policy` are set, with
    /// Python's messages.
    pub fn new(options: RateLimitOptions) -> Result<Self, RateLimitConfigError> {
        validate_window(options.max_requests, options.window_seconds)?;
        if options.policy.is_some() && options.store.is_some() {
            return Err(RateLimitConfigError(
                "pass either store= (single-window mode) or policy= with quota_store= (policy \
                 mode), not both"
                    .to_owned(),
            ));
        }
        let key_func: RateLimitKeyFn = options.key_func.unwrap_or_else(|| {
            let trusted_header: Option<String> = options.trusted_ip_header;
            Arc::new(move |parts| {
                get_client_ip_from_scope(
                    &parts.headers,
                    &parts.extensions,
                    trusted_header.as_deref(),
                )
            })
        });
        Ok(Self {
            config: Arc::new(Config {
                max_requests: options.max_requests,
                window_seconds: options.window_seconds,
                key_func,
                store: options
                    .store
                    .unwrap_or_else(|| Arc::new(MemoryRateLimitStore::new())),
                policy: options.policy,
                quota_store: options
                    .quota_store
                    .unwrap_or_else(|| Arc::new(MemoryQuotaStore::new())),
                exemption: PathExemption::new(options.exempt_paths, options.exempt_prefixes),
                switches: HeaderSwitches {
                    limit_headers: options.limit_headers,
                    retry_after_header: options.retry_after_header,
                },
                error_message: options.error_message,
                error_code: options.error_code,
            }),
        })
    }
}

impl<S> Layer<S> for RateLimitMiddleware {
    type Service = RateLimitService<S>;

    fn layer(&self, inner: S) -> Self::Service {
        RateLimitService {
            inner,
            config: Arc::clone(&self.config),
        }
    }
}

/// The service [`RateLimitMiddleware`] wraps around the app.
#[derive(Clone)]
pub struct RateLimitService<S> {
    inner: S,
    config: Arc<Config>,
}

impl<S: fmt::Debug> fmt::Debug for RateLimitService<S> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("RateLimitService")
            .field("inner", &self.inner)
            .finish_non_exhaustive()
    }
}

/// Write `headers` on `response`, replacing any of the same name.
pub(crate) fn insert_headers(response: &mut Response, headers: &[(String, String)]) {
    for (name, value) in headers {
        if let (Ok(name), Ok(value)) = (
            HeaderName::try_from(name.as_str()),
            HeaderValue::try_from(value.as_str()),
        ) {
            response.headers_mut().insert(name, value);
        }
    }
}

fn refusal(
    config: &Config,
    limit: u64,
    retry_after: u64,
    headers: &[(String, String)],
) -> Response {
    let body: String = serde_json::json!({
        "detail": config.error_message,
        "code": config.error_code,
        "details": rate_limit_details(retry_after, limit),
    })
    .to_string();
    let mut response: Response = Response::new(Body::from(body));
    *response.status_mut() = StatusCode::TOO_MANY_REQUESTS;
    response
        .headers_mut()
        .insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    insert_headers(&mut response, headers);
    response
}

/// What the middleware advertises about one request, from either mode.
struct Decision {
    allowed: bool,
    limit: u64,
    remaining: u64,
    reset: Option<u64>,
    retry_after: u64,
}

/// Decide the request in policy mode or in single-window mode; `None` when
/// the store failed (logged, answered `500`).
async fn decide(
    config: &Config,
    key: &str,
    parts: &axum::http::request::Parts,
) -> Option<Decision> {
    if let Some(policy) = &config.policy {
        let rules = policy.rules_for(parts);
        let quota: QuotaResult = match config.quota_store.consume(key, &rules).await {
            Ok(quota) => quota,
            Err(error) => {
                tracing::error!(error = %error, "quota store failed");
                return None;
            }
        };
        return Some(Decision {
            allowed: quota.allowed,
            limit: quota.limit,
            remaining: quota.remaining,
            reset: Some(quota.reset_seconds),
            retry_after: quota.retry_after,
        });
    }
    let result: RateLimitResult = match config
        .store
        .hit(key, config.max_requests, config.window_seconds)
        .await
    {
        Ok(result) => result,
        Err(error) => {
            tracing::error!(error = %error, "rate limit store failed");
            return None;
        }
    };
    Some(Decision {
        allowed: result.allowed,
        limit: config.max_requests,
        remaining: result.remaining,
        reset: (!result.allowed).then_some(result.retry_after),
        retry_after: result.retry_after,
    })
}

type BoxFuture<T, E> = Pin<Box<dyn Future<Output = Result<T, E>> + Send>>;

impl<S> Service<Request> for RateLimitService<S>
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
        if self.config.exemption.matches(request.uri().path()) {
            return Box::pin(self.inner.call(request));
        }
        let clone: S = self.inner.clone();
        let mut inner: S = std::mem::replace(&mut self.inner, clone);
        let config: Arc<Config> = Arc::clone(&self.config);
        Box::pin(async move {
            let (parts, body) = request.into_parts();
            let key: String = (config.key_func)(&parts);
            let Some(decision) = decide(&config, &key, &parts).await else {
                return Ok(AppError::default().into_response());
            };
            let headers: Vec<(String, String)> = rate_limit_headers(
                decision.limit,
                decision.remaining,
                decision.reset,
                (!decision.allowed).then_some(decision.retry_after),
                config.switches,
            );
            if !decision.allowed {
                return Ok(refusal(
                    &config,
                    decision.limit,
                    decision.retry_after,
                    &headers,
                ));
            }
            let mut response: Response = inner.call(Request::from_parts(parts, body)).await?;
            insert_headers(&mut response, &headers);
            Ok(response)
        })
    }
}
