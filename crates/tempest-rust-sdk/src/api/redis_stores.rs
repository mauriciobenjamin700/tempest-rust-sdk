//! Redis-backed stores of the HTTP layer: Python's `RedisRateLimitStore`,
//! `RedisBanStore` and `RedisIdempotencyStore`, behind `api` + `cache`.
//!
//! Each writes the keys, values and TTLs the Python store writes, so a
//! Rust and a Python replica share one Redis.

use std::future::Future;

use axum::body::Bytes;
use serde_json::{Map, Value, json};

use super::honeypot::{BanStore, BanStoreError};
use super::idempotency::{CachedResponse, IdempotencyStore, StoreFuture};
use super::rate_limit::{RateLimitResult, RateLimitStore};
use crate::cache::{CacheError, RedisClient};
use crate::core::{BoxError, BoxFuture};
use crate::encoding::{decode_base64_lenient, encode_base64_standard};
use crate::exceptions::AppError;
use crate::python;

/// Lua prologue binding `now` to the Redis server's clock, in
/// milliseconds: Python's `_SERVER_NOW_LUA`, byte for byte.
///
/// Every replica sharing a key reads one clock. The guarded
/// `redis.replicate_commands()` lets Redis 4 write after `TIME`.
const SERVER_NOW_LUA: &str = "
if redis.replicate_commands then redis.replicate_commands() end
local clock = redis.call('TIME')
local now = tonumber(clock[1]) * 1000 + math.floor(tonumber(clock[2]) / 1000)
";

/// The atomic sliding window over one sorted set: Python's
/// `_SLIDING_WINDOW_LUA` after the prologue, byte for byte, so both SDKs
/// load the same script (same SHA-1) into Redis.
const SLIDING_WINDOW_LUA: &str = "
local key = KEYS[1]
local window = tonumber(ARGV[1])
local limit = tonumber(ARGV[2])
local member = ARGV[3]
redis.call('ZREMRANGEBYSCORE', key, 0, now - window)
local count = redis.call('ZCARD', key)
if count < limit then
  redis.call('ZADD', key, now, member)
  redis.call('PEXPIRE', key, window)
  return {1, limit - count - 1, 0}
end
local oldest = redis.call('ZRANGE', key, 0, 0, 'WITHSCORES')
local retry = window
if oldest[2] then
  retry = (tonumber(oldest[2]) + window) - now
end
if retry < 1 then retry = 1 end
return {0, 0, retry}
";

/// The keyword arguments of [`RedisRateLimitStore::new`].
#[derive(Debug, Clone)]
pub struct RedisRateLimitStoreOptions {
    /// Prefix of every key: `"<namespace>:<key>"`. Default `"ratelimit"`.
    pub namespace: String,
    /// Allow the request when Redis fails, instead of answering `500`.
    /// Default `true`.
    pub fail_open: bool,
}

impl Default for RedisRateLimitStoreOptions {
    fn default() -> Self {
        Self {
            namespace: "ratelimit".to_owned(),
            fail_open: true,
        }
    }
}

/// A sliding-window [`RateLimitStore`] shared by every replica, Python's
/// `RedisRateLimitStore`.
///
/// Each key is a sorted set of request timestamps in milliseconds, with a
/// random member per hit. One Lua script prunes, counts and conditionally
/// adds, so the check is atomic across replicas, and the timestamps come
/// from the Redis server's clock, so replicas whose clocks disagree still
/// share one window.
///
/// ```rust,no_run
/// use std::sync::Arc;
/// use tempest_rust_sdk::api::{RateLimitStore, RedisRateLimitStore, RedisRateLimitStoreOptions};
/// use tempest_rust_sdk::cache::AsyncRedisManager;
///
/// let redis: AsyncRedisManager = AsyncRedisManager::new("redis://127.0.0.1:6379/0");
/// let store: Arc<dyn RateLimitStore> = Arc::new(RedisRateLimitStore::new(
///     redis.client_proxy(),
///     RedisRateLimitStoreOptions::default(),
/// ));
/// ```
#[derive(Debug)]
pub struct RedisRateLimitStore {
    redis: RedisClient,
    namespace: String,
    fail_open: bool,
    script: redis::Script,
}

impl RedisRateLimitStore {
    /// A store over `redis`.
    #[must_use]
    pub fn new(redis: RedisClient, options: RedisRateLimitStoreOptions) -> Self {
        Self {
            redis,
            namespace: options.namespace,
            fail_open: options.fail_open,
            script: redis::Script::new(&format!("{SERVER_NOW_LUA}{SLIDING_WINDOW_LUA}")),
        }
    }

    async fn run(
        &self,
        key: &str,
        max_requests: u64,
        window_seconds: f64,
    ) -> Result<Vec<i64>, CacheError> {
        #[expect(
            clippy::cast_possible_truncation,
            reason = "Python's int() truncates the window in milliseconds the same way"
        )]
        let window_ms: i64 = (window_seconds * 1000.0) as i64;
        let member: String = uuid::Uuid::new_v4().simple().to_string();
        let mut connection = self.redis.connection()?;
        Ok(self
            .script
            .key(format!("{}:{key}", self.namespace))
            .arg(window_ms)
            .arg(max_requests)
            .arg(member)
            .invoke_async(&mut connection)
            .await?)
    }
}

impl RateLimitStore for RedisRateLimitStore {
    fn hit<'a>(
        &'a self,
        key: &'a str,
        max_requests: u64,
        window_seconds: f64,
    ) -> BoxFuture<'a, Result<RateLimitResult, BoxError>> {
        Box::pin(async move {
            let raw: Vec<i64> = match self.run(key, max_requests, window_seconds).await {
                Ok(raw) => raw,
                Err(_) if self.fail_open => {
                    return Ok(RateLimitResult {
                        allowed: true,
                        remaining: max_requests.saturating_sub(1),
                        retry_after: 0,
                    });
                }
                Err(error) => return Err(Box::new(error) as BoxError),
            };
            let allowed: bool = raw.first().copied().unwrap_or(0) != 0;
            let remaining: u64 = u64::try_from(raw.get(1).copied().unwrap_or(0)).unwrap_or(0);
            let retry_ms: u64 = u64::try_from(raw.get(2).copied().unwrap_or(0)).unwrap_or(0);
            Ok(RateLimitResult {
                allowed,
                remaining,
                retry_after: if allowed {
                    0
                } else {
                    retry_ms.div_ceil(1000).max(1)
                },
            })
        })
    }
}

/// The keyword arguments of [`RedisBanStore::new`].
#[derive(Debug, Clone)]
pub struct RedisBanStoreOptions {
    /// Prefix of every ban key: `"<prefix><ip>"`. Default
    /// `"honeypot:ban:"`.
    pub prefix: String,
}

impl Default for RedisBanStoreOptions {
    fn default() -> Self {
        Self {
            prefix: "honeypot:ban:".to_owned(),
        }
    }
}

/// A [`BanStore`] in Redis, Python's `RedisBanStore`.
///
/// Every replica sees a ban the moment it is written, and Redis owns the
/// expiry, so a restart does not hand the scanner a clean slate. The value
/// is the request target that earned the ban.
#[derive(Debug, Clone)]
pub struct RedisBanStore {
    client: RedisClient,
    prefix: String,
}

impl RedisBanStore {
    /// A store over `client`.
    #[must_use]
    pub fn new(client: RedisClient, options: RedisBanStoreOptions) -> Self {
        Self {
            client,
            prefix: options.prefix,
        }
    }
}

impl BanStore for RedisBanStore {
    fn is_banned(&self, ip: &str) -> impl Future<Output = Result<bool, BanStoreError>> + Send {
        let key: String = format!("{}{ip}", self.prefix);
        async move {
            let value: Option<Vec<u8>> = self.client.query(redis::cmd("GET").arg(key)).await?;
            Ok(value.is_some())
        }
    }

    fn ban(
        &self,
        ip: &str,
        ttl_seconds: u64,
        reason: &str,
    ) -> impl Future<Output = Result<(), BanStoreError>> + Send {
        let key: String = format!("{}{ip}", self.prefix);
        let reason: String = reason.to_owned();
        async move {
            self.client
                .query::<()>(
                    redis::cmd("SET")
                        .arg(key)
                        .arg(reason)
                        .arg("EX")
                        .arg(ttl_seconds),
                )
                .await?;
            Ok(())
        }
    }
}

/// The keyword arguments of [`RedisIdempotencyStore::new`].
#[derive(Debug, Clone)]
pub struct RedisIdempotencyStoreOptions {
    /// Prefix of every entry key: `"<prefix><key>"`. Default `"idem:"`.
    pub prefix: String,
}

impl Default for RedisIdempotencyStoreOptions {
    fn default() -> Self {
        Self {
            prefix: "idem:".to_owned(),
        }
    }
}

/// An [`IdempotencyStore`] in Redis, Python's `RedisIdempotencyStore`.
///
/// The entry is the JSON Python writes, `{"status_code", "headers",
/// "body_b64", "media_type", "fingerprint"}`, with the body in base64, so
/// either SDK replays what the other stored. `media_type` is always `null`
/// from this side (the `Content-Type` travels in `headers`) and ignored on
/// read. A malformed entry fails the request with a `500`, as Python's
/// unhandled exception does.
#[derive(Debug, Clone)]
pub struct RedisIdempotencyStore {
    client: RedisClient,
    prefix: String,
}

impl RedisIdempotencyStore {
    /// A store over `client`.
    #[must_use]
    pub fn new(client: RedisClient, options: RedisIdempotencyStoreOptions) -> Self {
        Self {
            client,
            prefix: options.prefix,
        }
    }
}

fn malformed(what: &str) -> AppError {
    tracing::error!(field = what, "malformed idempotency entry in Redis");
    AppError::default()
}

fn decode_entry(raw: &[u8]) -> Result<CachedResponse, AppError> {
    let payload: Map<String, Value> = serde_json::from_slice(raw).map_err(|_| malformed("json"))?;
    let status_code: u16 = payload
        .get("status_code")
        .and_then(Value::as_u64)
        .and_then(|status| u16::try_from(status).ok())
        .ok_or_else(|| malformed("status_code"))?;
    let headers: Vec<(String, String)> = payload
        .get("headers")
        .and_then(Value::as_array)
        .ok_or_else(|| malformed("headers"))?
        .iter()
        .map(|pair| match pair.as_array().map(Vec::as_slice) {
            Some([Value::String(name), Value::String(value)]) => Ok((name.clone(), value.clone())),
            _ => Err(malformed("headers")),
        })
        .collect::<Result<_, _>>()?;
    let body: Vec<u8> = payload
        .get("body_b64")
        .and_then(Value::as_str)
        .and_then(|text| decode_base64_lenient(text.as_bytes()))
        .ok_or_else(|| malformed("body_b64"))?;
    let fingerprint: String = payload
        .get("fingerprint")
        .map_or_else(String::new, python::str_value);
    Ok(CachedResponse {
        status_code,
        headers,
        body: Bytes::from(body),
        fingerprint,
    })
}

fn encode_entry(response: &CachedResponse) -> String {
    let headers: Vec<Value> = response
        .headers
        .iter()
        .map(|(name, value)| json!([name, value]))
        .collect();
    let mut payload: Map<String, Value> = Map::new();
    payload.insert("status_code".to_owned(), response.status_code.into());
    payload.insert("headers".to_owned(), Value::Array(headers));
    payload.insert(
        "body_b64".to_owned(),
        encode_base64_standard(&response.body).into(),
    );
    payload.insert("media_type".to_owned(), Value::Null);
    payload.insert(
        "fingerprint".to_owned(),
        response.fingerprint.clone().into(),
    );
    python::dumps_ascii(&Value::Object(payload), false)
}

impl IdempotencyStore for RedisIdempotencyStore {
    fn get<'a>(&'a self, key: &'a str) -> StoreFuture<'a, Option<CachedResponse>> {
        Box::pin(async move {
            let raw: Option<Vec<u8>> = self
                .client
                .query(redis::cmd("GET").arg(format!("{}{key}", self.prefix)))
                .await?;
            raw.map(|raw| decode_entry(&raw)).transpose()
        })
    }

    fn set<'a>(
        &'a self,
        key: &'a str,
        response: CachedResponse,
        ttl_seconds: u64,
    ) -> StoreFuture<'a, ()> {
        Box::pin(async move {
            self.client
                .query::<()>(
                    redis::cmd("SET")
                        .arg(format!("{}{key}", self.prefix))
                        .arg(encode_entry(&response))
                        .arg("EX")
                        .arg(ttl_seconds),
                )
                .await?;
            Ok(())
        })
    }
}
