//! The HTTP layer: error envelopes, request id, access log, client IP, CORS, body size,
//! CSRF, honeypot bans, graceful shutdown, idempotency, signed URLs, cookies, rate
//! limit, health routes and the server, behind the `api` feature.
//!
//! The usual stack, innermost first:
//!
//! ```
//! use axum::Router;
//! use tempest_rust_sdk::api::{
//!     ExceptionHandlerOptions, HealthRouterOptions, RequestIdMiddleware, make_health_router,
//!     register_exception_handlers,
//! };
//!
//! let routes: Router = Router::new().merge(make_health_router(HealthRouterOptions::default()).unwrap());
//! let app: Router = register_exception_handlers(routes, ExceptionHandlerOptions::default())
//!     .layer(RequestIdMiddleware::default());
//! ```

mod access_log;
mod body_size;
mod client_ip;
mod cookies;
mod cors;
mod csrf;
mod exempt;
pub(crate) mod extract;
mod graceful;
mod handlers;
mod health;
mod honeypot;
#[cfg(any(feature = "storage", feature = "share"))]
pub(crate) mod http_cache;
mod idempotency;
#[cfg(feature = "db")]
mod inject;
pub(crate) mod locale;
mod logs;
#[cfg(feature = "prometheus")]
mod metrics;
#[cfg(feature = "http")]
pub mod oauth;
#[cfg(feature = "otel")]
mod otel;
mod rate_limit;
#[cfg(feature = "cache")]
mod redis_stores;
mod request_id;
mod server;
mod signed_url;
mod x_token;

pub use access_log::{
    AccessLogMiddleware, AccessLogOptions, AccessLogService, DEFAULT_ACCESS_LOGGER, Redactor,
};
pub use body_size::{
    BodySizeLimitMiddleware, BodySizeLimitService, REQUEST_BODY_TOO_LARGE_MESSAGE,
};
pub use client_ip::{IPV4_MAPPED_PREFIX, get_client_ip_from_scope, parse_client_ip};
pub use cookies::{
    ClearCookieOptions, CookieError, SameSite, SetCookieOptions, clear_cookie, set_cookie,
};
pub use cors::{
    ALL_METHODS, CorsLayer, CorsOptions, CorsService, InvalidOriginRegex, SAFELISTED_HEADERS,
};
pub use csrf::{
    CSRF_COOKIE_NAME, CSRF_HEADER_NAME, CSRF_TOKEN_BYTES, CSRF_VALIDATION_FAILED, CsrfMiddleware,
    CsrfService, CsrfToken, CsrfTokenOptions, generate_csrf_token,
};
pub use extract::{RequestValidationError, ValidJson, ValidQuery};
pub use graceful::{
    GracefulShutdownMiddleware, GracefulShutdownOptions, GracefulShutdownService,
    SHUTTING_DOWN_BODY,
};
#[cfg(any(
    feature = "storage",
    all(feature = "sessions", feature = "email", feature = "db")
))]
pub(crate) use handlers::DeliberateStatus;
pub use handlers::{
    ExceptionHandlerLayer, ExceptionHandlerOptions, ExceptionHandlerService, STATUS_ERROR_CODES,
    ServerError, ServerErrorCallback, client_error_code, register_exception_handlers,
};
pub use health::{
    HealthCheck, HealthConfigError, HealthRouterOptions, health_check, make_health_router,
};
pub use honeypot::{
    BanStore, BanStoreError, DEFAULT_BAN_SECONDS, DEFAULT_HONEYPOT_PATTERNS,
    DEFAULT_HONEYPOT_QUERY_PATTERNS, HoneypotBanMiddleware, HoneypotBanService,
    InvalidHoneypotPattern, MemoryBanStore,
};
pub use idempotency::{
    CachedResponse, DEFAULT_CREDENTIAL_HEADERS, IDEMPOTENCY_HEADER, IdempotencyConfigError,
    IdempotencyMiddleware, IdempotencyOptions, IdempotencyService, IdempotencyStore,
    MemoryIdempotencyStore, PrincipalResolver, StoreFuture, UNBUFFERED_MEDIA_TYPES,
};
#[cfg(feature = "db")]
pub use inject::{Db, FromConnection, Inject};
pub use locale::{LocaleResolver, LocaleResolverOptions, RequestLocale, make_locale_resolver};
pub use logs::{
    LogsRouterError, LogsRouterOptions, RouteDependency, make_logs_router, route_dependency,
};
#[cfg(feature = "prometheus")]
pub use metrics::{
    BusinessMetrics, BusinessMetricsOptions, CONTENT_TYPE_LATEST, CollectorRegistry, Counter,
    DEFAULT_BUCKETS, DEFAULT_LATENCY_BUCKETS, Gauge, Histogram, MetricError, OTHER_METHOD_LABEL,
    PrometheusMiddleware, PrometheusMiddlewareOptions, PrometheusRouterOptions, PrometheusService,
    UNMATCHED_ROUTE_LABEL, make_prometheus_registry, make_prometheus_router,
};
#[cfg(feature = "otel")]
pub use opentelemetry;
#[cfg(feature = "otel")]
pub use opentelemetry_sdk;
#[cfg(feature = "otel")]
pub use otel::{
    ConsoleSpanExporter, OpenTelemetryMiddleware, OpenTelemetryService, ProviderHook,
    REQUEST_TRACER, TracingConfigError, TracingOptions, extract_traceparent, setup_tracing,
};
pub use rate_limit::{
    BodyKeysFn, FailOpenRateLimitStore, HeadKeysFn, JwtDecoder, KeyByBodyFieldOptions,
    KeyByHeaderOptions, KeyByJwtClaimOptions, KeyByJwtSubjectOptions, MemoryQuotaStore,
    MemoryRateLimitStore, PlanRateLimitPolicy, PlanResolver, QuotaResult, QuotaStore,
    RateLimitConfigError, RateLimitDependency, RateLimitDependencyOptions,
    RateLimitDependencyService, RateLimitKeyFn, RateLimitKeyFunc, RateLimitMiddleware,
    RateLimitOptions, RateLimitPolicy, RateLimitResult, RateLimitRule, RateLimitService,
    RateLimitStore, StaticRateLimitPolicy, key_by_body_field, key_by_header, key_by_ip,
    key_by_jwt_claim, key_by_jwt_subject, key_by_plan_principal, make_rate_limit_dependency,
    plan_by_header, plan_by_jwt_claim,
};
#[cfg(feature = "cache")]
pub use redis_stores::{
    RedisBanStore, RedisBanStoreOptions, RedisIdempotencyStore, RedisIdempotencyStoreOptions,
    RedisQuotaStore, RedisQuotaStoreOptions, RedisRateLimitStore, RedisRateLimitStoreOptions,
};
pub use request_id::{
    MAX_REQUEST_ID_LENGTH, REQUEST_ID_HEADER, RequestId, RequestIdMiddleware, RequestIdService,
    get_request_id, is_valid_request_id,
};
pub use server::{DEFAULT_HOST, DEFAULT_PORT, ServerAddress, ServerOptions, run_server};
pub use signed_url::{
    SIGNED_URL_EXPIRES_PARAM, SIGNED_URL_SIGNATURE_PARAM, SignedPath, SignedPathAuth,
    SignedUrlError, VerifyPathError, sign_path, sign_path_at, verify_path, verify_path_at,
};
pub use x_token::{
    EmptySecretError, INVALID_X_TOKEN_MESSAGE, RequireXTokenError, RequireXTokenOptions, TokenAuth,
    TokenAuthService, TokenOptions, require_x_token,
};
