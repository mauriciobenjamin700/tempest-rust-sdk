//! Sliding-window rate limit: stores, keys, the app-wide middleware and the
//! per-route layer.

mod dependency;
mod keys;
mod middleware;
mod store;

pub use dependency::{
    RateLimitDependency, RateLimitDependencyOptions, RateLimitDependencyService,
    make_rate_limit_dependency,
};
pub use keys::{
    BodyKeysFn, HeadKeysFn, JwtDecoder, KeyByBodyFieldOptions, KeyByHeaderOptions,
    KeyByJwtClaimOptions, KeyByJwtSubjectOptions, RateLimitKeyFn, RateLimitKeyFunc,
    key_by_body_field, key_by_header, key_by_ip, key_by_jwt_claim, key_by_jwt_subject,
};
pub use middleware::{RateLimitMiddleware, RateLimitOptions, RateLimitService};
pub use store::{
    FailOpenRateLimitStore, MemoryRateLimitStore, RateLimitConfigError, RateLimitResult,
    RateLimitStore,
};
