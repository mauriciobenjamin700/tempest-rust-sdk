//! Rate limit: sliding-window stores, token-bucket and per-plan quotas,
//! keys, the app-wide middleware and the per-route layer.

mod dependency;
mod keys;
mod middleware;
mod quota;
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
pub use quota::{
    MemoryQuotaStore, PlanRateLimitPolicy, PlanResolver, QuotaResult, QuotaStore, RateLimitPolicy,
    RateLimitRule, StaticRateLimitPolicy, key_by_plan_principal, plan_by_header, plan_by_jwt_claim,
};
#[cfg(feature = "cache")]
pub(crate) use quota::{ceil_u64, no_rules};
pub use store::{
    FailOpenRateLimitStore, MemoryRateLimitStore, RateLimitConfigError, RateLimitResult,
    RateLimitStore,
};
