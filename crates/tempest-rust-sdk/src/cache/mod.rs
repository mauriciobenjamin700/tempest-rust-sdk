//! Redis-backed caching: Python's `tempest_fastapi_sdk.cache`, behind the
//! `cache` feature.
//!
//! [`AsyncRedisManager`] owns the client; [`cached`] caches an async call
//! with namespace and tag registries that [`CacheInvalidator`] clears.
//! The manager's [`RedisClient`] proxy also backs the Redis stores of the
//! HTTP layer (`RedisRateLimitStore`, `RedisBanStore`,
//! `RedisIdempotencyStore`, with `api`) and serves the attempt throttle as a
//! [`ThrottleBackend`](crate::throttle::ThrottleBackend). Every key and
//! value is written as the Python SDK writes it, so both can share one
//! Redis.
//!
//! The `redis` crate is re-exported for commands the SDK does not wrap.

mod decorator;
mod invalidation;
mod manager;
mod throttle;

pub use decorator::{
    CacheArgs, Cached, CachedOptions, KeyBuilder, SkipCache, TagBuilder, TagSpec, cached,
    default_key_builder,
};
pub use invalidation::{
    CacheInvalidator, CacheInvalidatorOptions, namespace_registry_key, tag_registry_key,
};
pub use manager::{AsyncRedisManager, CacheError, DEFAULT_CONNECTION_RETRIES, RedisClient};
pub use redis;
