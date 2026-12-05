//! The HTTP layer: error envelopes, request id, access log, client IP, CORS, body size,
//! CSRF, honeypot bans, graceful shutdown, health routes and the server, behind the `api`
//! feature.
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
mod cors;
mod csrf;
mod exempt;
mod extract;
mod graceful;
mod handlers;
mod health;
#[cfg(feature = "db")]
mod inject;
mod honeypot;
mod locale;
mod request_id;
mod server;

pub use access_log::{
    AccessLogMiddleware, AccessLogOptions, AccessLogService, DEFAULT_ACCESS_LOGGER, Redactor,
};
pub use body_size::{
    BodySizeLimitMiddleware, BodySizeLimitService, REQUEST_BODY_TOO_LARGE_MESSAGE,
};
pub use client_ip::{IPV4_MAPPED_PREFIX, get_client_ip_from_scope, parse_client_ip};
pub use cors::{
    ALL_METHODS, CorsLayer, CorsOptions, CorsService, InvalidOriginRegex, SAFELISTED_HEADERS,
};
pub use csrf::{
    CSRF_COOKIE_NAME, CSRF_HEADER_NAME, CSRF_TOKEN_BYTES, CSRF_VALIDATION_FAILED, CsrfMiddleware,
    CsrfService, CsrfToken, CsrfTokenOptions, SameSite, generate_csrf_token,
};
pub use extract::{RequestValidationError, ValidJson, ValidQuery};
pub use graceful::{
    GracefulShutdownMiddleware, GracefulShutdownOptions, GracefulShutdownService,
    SHUTTING_DOWN_BODY,
};
pub use handlers::{
    ExceptionHandlerLayer, ExceptionHandlerOptions, ExceptionHandlerService, STATUS_ERROR_CODES,
    client_error_code, register_exception_handlers,
};
pub use health::{
    HealthCheck, HealthConfigError, HealthRouterOptions, health_check, make_health_router,
};
#[cfg(feature = "db")]
pub use inject::{Db, FromConnection, Inject};
pub use honeypot::{
    BanStore, BanStoreError, DEFAULT_BAN_SECONDS, DEFAULT_HONEYPOT_PATTERNS,
    DEFAULT_HONEYPOT_QUERY_PATTERNS, HoneypotBanMiddleware, HoneypotBanService,
    InvalidHoneypotPattern, MemoryBanStore,
};
pub use locale::{LocaleResolver, LocaleResolverOptions, RequestLocale, make_locale_resolver};
pub use request_id::{
    MAX_REQUEST_ID_LENGTH, REQUEST_ID_HEADER, RequestId, RequestIdMiddleware, RequestIdService,
    get_request_id, is_valid_request_id,
};
pub use server::{DEFAULT_HOST, DEFAULT_PORT, ServerOptions, run_server};
