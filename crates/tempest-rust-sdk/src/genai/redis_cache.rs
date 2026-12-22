//! Completions shared by every worker, in Redis.

use super::error::GenAiError;
use super::generation_cache::GenerationCache;
use super::protocols::GenAiFuture;
use crate::cache::RedisClient;

/// The keyword arguments of [`RedisGenerationCache`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RedisGenerationCacheOptions {
    /// Prefix of every key. Default `"genai:gen:"`.
    pub namespace: String,
    /// Seconds an entry lives; `None` keeps it. Default `None`.
    pub ttl_seconds: Option<u64>,
}

impl Default for RedisGenerationCacheOptions {
    fn default() -> Self {
        Self {
            namespace: "genai:gen:".to_owned(),
            ttl_seconds: None,
        }
    }
}

/// A [`GenerationCache`] in Redis, with the keys and values of the Python
/// one.
#[derive(Debug, Clone)]
pub struct RedisGenerationCache {
    redis: RedisClient,
    options: RedisGenerationCacheOptions,
}

impl RedisGenerationCache {
    /// A cache over `redis`. Pass
    /// [`AsyncRedisManager::client_proxy`](crate::cache::AsyncRedisManager::client_proxy).
    #[must_use]
    pub const fn new(redis: RedisClient, options: RedisGenerationCacheOptions) -> Self {
        Self { redis, options }
    }
}

impl GenerationCache for RedisGenerationCache {
    fn get<'a>(&'a self, key: &'a str) -> GenAiFuture<'a, Option<String>> {
        Box::pin(async move {
            self.redis
                .query(redis::cmd("GET").arg(format!("{}{key}", self.options.namespace)))
                .await
                .map_err(|error| GenAiError::Failed(Box::new(error)))
        })
    }

    fn set<'a>(&'a self, key: &'a str, value: &'a str) -> GenAiFuture<'a, ()> {
        Box::pin(async move {
            let mut command: redis::Cmd = redis::cmd("SET");
            command
                .arg(format!("{}{key}", self.options.namespace))
                .arg(value);
            if let Some(seconds) = self.options.ttl_seconds {
                command.arg("EX").arg(seconds);
            }
            self.redis
                .query::<redis::Value>(&command)
                .await
                .map_err(|error| GenAiError::Failed(Box::new(error)))?;
            Ok(())
        })
    }
}
