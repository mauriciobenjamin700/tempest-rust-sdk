//! Feature flags: Python's `tempest_fastapi_sdk.flags`.
//!
//! A flag is a boolean per name. [`FeatureFlags`] reads and toggles flags
//! over a [`FeatureFlagBackend`]: [`MemoryFeatureFlagBackend`] for tests,
//! [`EnvFeatureFlagBackend`] for static configuration,
//! `RedisFeatureFlagBackend` (feature `cache`) for runtime toggles shared
//! by every replica, and [`CompositeFeatureFlagBackend`] to layer them.
//! With the `api` feature, `make_flag_dependency` gates a route on a flag.
//!
//! As in Python, there is no percentage rollout and no per-user rule: a
//! flag is on or off for everyone. See D32 in `docs/internal/decisions.md`.

mod backends;
#[cfg(feature = "api")]
mod dependencies;
#[cfg(feature = "cache")]
mod redis_backend;
mod service;

pub use backends::{
    CompositeFeatureFlagBackend, EnvFeatureFlagBackend, EnvFeatureFlagBackendOptions,
    FeatureFlagBackend, FeatureFlagError, FlagFuture, MemoryFeatureFlagBackend, coerce_flag,
};
#[cfg(feature = "api")]
pub use dependencies::{
    FlagDependency, FlagDependencyOptions, FlagDependencyService, make_flag_dependency,
};
#[cfg(feature = "cache")]
pub use redis_backend::{RedisFeatureFlagBackend, RedisFeatureFlagBackendOptions};
pub use service::{FeatureFlags, FeatureFlagsOptions, IsEnabledOptions};
