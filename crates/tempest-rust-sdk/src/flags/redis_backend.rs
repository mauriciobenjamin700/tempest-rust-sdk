//! The Redis feature-flag backend: Python's `RedisFeatureFlagBackend`,
//! behind the `cache` feature.

use std::collections::BTreeMap;

use super::backends::{FeatureFlagBackend, FeatureFlagError, FlagFuture, coerce_flag};
use crate::cache::RedisClient;

/// The keyword arguments of Python's `RedisFeatureFlagBackend`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RedisFeatureFlagBackendOptions {
    /// The hash holding every flag. Default `"feature_flags"`.
    pub key: String,
}

impl Default for RedisFeatureFlagBackendOptions {
    fn default() -> Self {
        Self {
            key: "feature_flags".to_owned(),
        }
    }
}

/// Runtime-toggleable feature flags in one Redis hash: Python's
/// `RedisFeatureFlagBackend`.
///
/// Every flag is a field of the hash `key`, written `"1"` or `"0"`, with
/// no TTL, so a toggle is visible to every replica, Rust or Python, without
/// a redeploy. A field written by hand is read through [`coerce_flag`].
///
/// ```
/// use tempest_rust_sdk::cache::AsyncRedisManager;
/// use tempest_rust_sdk::flags::{RedisFeatureFlagBackend, RedisFeatureFlagBackendOptions};
///
/// let redis: AsyncRedisManager = AsyncRedisManager::new("redis://127.0.0.1:6379/0");
/// let backend: RedisFeatureFlagBackend = RedisFeatureFlagBackend::new(
///     redis.client_proxy(),
///     RedisFeatureFlagBackendOptions::default(),
/// );
/// ```
#[derive(Debug, Clone)]
pub struct RedisFeatureFlagBackend {
    redis: RedisClient,
    key: String,
}

impl RedisFeatureFlagBackend {
    /// A backend over `redis`. Pass
    /// [`AsyncRedisManager::client_proxy`](crate::cache::AsyncRedisManager::client_proxy),
    /// which works before the lifespan connects.
    #[must_use]
    pub fn new(redis: RedisClient, options: RedisFeatureFlagBackendOptions) -> Self {
        Self {
            redis,
            key: options.key,
        }
    }
}

fn decode(raw: Vec<u8>) -> Result<String, FeatureFlagError> {
    String::from_utf8(raw).map_err(|error| FeatureFlagError::Backend(Box::new(error)))
}

impl FeatureFlagBackend for RedisFeatureFlagBackend {
    fn get<'a>(&'a self, name: &'a str) -> FlagFuture<'a, Option<bool>> {
        Box::pin(async move {
            let raw: Option<Vec<u8>> = self
                .redis
                .query(redis::cmd("HGET").arg(&self.key).arg(name))
                .await
                .map_err(|error| FeatureFlagError::Backend(Box::new(error)))?;
            raw.map(|raw| decode(raw).map(|value| coerce_flag(&value)))
                .transpose()
        })
    }

    fn set<'a>(&'a self, name: &'a str, enabled: bool) -> FlagFuture<'a, ()> {
        Box::pin(async move {
            self.redis
                .query::<redis::Value>(
                    redis::cmd("HSET").arg(&self.key).arg(name).arg(if enabled {
                        "1"
                    } else {
                        "0"
                    }),
                )
                .await
                .map_err(|error| FeatureFlagError::Backend(Box::new(error)))?;
            Ok(())
        })
    }

    fn all(&self) -> FlagFuture<'_, BTreeMap<String, bool>> {
        Box::pin(async move {
            let fields: Vec<(Vec<u8>, Vec<u8>)> = self
                .redis
                .query(redis::cmd("HGETALL").arg(&self.key))
                .await
                .map_err(|error| FeatureFlagError::Backend(Box::new(error)))?;
            let mut flags: BTreeMap<String, bool> = BTreeMap::new();
            for (field, value) in fields {
                let value: String = decode(value)?;
                flags.insert(decode(field)?, coerce_flag(&value));
            }
            Ok(flags)
        })
    }
}
