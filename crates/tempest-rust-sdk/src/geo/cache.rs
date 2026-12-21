//! Geocoding cache — pluggable string stores plus a backend wrapper: the port
//! of `tempest_fastapi_sdk.geo.cache`.
//!
//! [`GeocodeCacheStore`], [`InMemoryGeocodeCacheStore`] and
//! [`CachedGeocodingBackend`] compile with `geo` alone;
//! [`RedisGeocodeCacheStore`] lives behind `cache`. Every store failure
//! degrades to a cache miss and logs at `WARN`: only the wrapped
//! [`GeocodingBackend`]'s own error reaches the caller.

use std::collections::HashMap;
use std::fmt;
use std::fmt::Write as _;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError};

use serde_json::Value;
use sha2::{Digest, Sha256};

use super::geocoding::{GeocodingBackend, GeocodingFuture};
use super::schemas::{Coordinate, GeocodeResult};
use crate::core::{Clock, monotonic_clock};
use crate::python::strip;
use crate::schemas::Schema;
use crate::text::casefold;

#[cfg(feature = "cache")]
use crate::cache::{CacheError, RedisClient};

/// Decimal places a `reverse` coordinate is rounded to before keying:
/// `DEFAULT_GEOCODE_CACHE_PRECISION` (3 ≈ 111 m).
pub const DEFAULT_GEOCODE_CACHE_PRECISION: u32 = 3;

/// Default entry lifetime in seconds (30 days):
/// `DEFAULT_GEOCODE_CACHE_TTL_SECONDS`.
pub const DEFAULT_GEOCODE_CACHE_TTL_SECONDS: u64 = 2_592_000;

/// First segment of every key [`CachedGeocodingBackend`] builds:
/// `DEFAULT_GEOCODE_CACHE_KEY_PREFIX`.
pub const DEFAULT_GEOCODE_CACHE_KEY_PREFIX: &str = "geocoding";

const KEY_VERSION: &str = "v1";
const NO_RESULT: &str = "";

/// Why a [`GeocodeCacheStore`] read or write failed.
///
/// [`CachedGeocodingBackend`] catches every store error, logs it at `WARN`,
/// and degrades to a miss or dropped write.
#[derive(Debug)]
pub struct GeocodeCacheError(pub Box<dyn std::error::Error + Send + Sync>);

impl GeocodeCacheError {
    /// Wrap any error into a [`GeocodeCacheError`].
    #[must_use]
    pub fn new(error: impl Into<Box<dyn std::error::Error + Send + Sync>>) -> Self {
        Self(error.into())
    }
}

impl fmt::Display for GeocodeCacheError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(formatter)
    }
}

impl std::error::Error for GeocodeCacheError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(self.0.as_ref())
    }
}

impl From<String> for GeocodeCacheError {
    fn from(message: String) -> Self {
        Self(message.into())
    }
}

impl From<&str> for GeocodeCacheError {
    fn from(message: &str) -> Self {
        Self(message.into())
    }
}

#[cfg(feature = "cache")]
impl From<CacheError> for GeocodeCacheError {
    fn from(error: CacheError) -> Self {
        Self(Box::new(error))
    }
}

/// Boxed future returned by [`GeocodeCacheStore`] methods.
pub type GeocodeCacheFuture<'a, T> =
    Pin<Box<dyn Future<Output = Result<T, GeocodeCacheError>> + Send + 'a>>;

/// Where [`CachedGeocodingBackend`] keeps serialized answers: Python's
/// `GeocodeCacheStore`.
pub trait GeocodeCacheStore: Send + Sync {
    /// Return the live payload stored under `key`, or `None` when absent or
    /// expired.
    fn get<'a>(&'a self, key: &'a str) -> GeocodeCacheFuture<'a, Option<String>>;

    /// Store `value` under `key` for `ttl_seconds`.
    fn set<'a>(
        &'a self,
        key: &'a str,
        value: &'a str,
        ttl_seconds: u64,
    ) -> GeocodeCacheFuture<'a, ()>;
}

/// A [`GeocodeCacheStore`] holding entries in this process: Python's
/// `InMemoryGeocodeCacheStore`.
///
/// Expiry is checked on read against a monotonic [`Clock`], so wall-clock
/// adjustments never keep an entry alive or kill one early. Cheap to clone;
/// clones share the map.
#[derive(Clone)]
pub struct InMemoryGeocodeCacheStore {
    entries: Arc<Mutex<HashMap<String, (f64, String)>>>,
    clock: Clock,
}

impl fmt::Debug for InMemoryGeocodeCacheStore {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let len: usize = self
            .entries
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .len();
        formatter
            .debug_struct("InMemoryGeocodeCacheStore")
            .field("entries", &len)
            .finish_non_exhaustive()
    }
}

impl Default for InMemoryGeocodeCacheStore {
    fn default() -> Self {
        Self::new()
    }
}

impl InMemoryGeocodeCacheStore {
    /// Start an empty store backed by the system monotonic clock.
    #[must_use]
    pub fn new() -> Self {
        Self::with_clock(monotonic_clock())
    }

    /// Start an empty store using an injected monotonic `clock` (seconds).
    #[must_use]
    pub fn with_clock(clock: Clock) -> Self {
        Self {
            entries: Arc::new(Mutex::new(HashMap::new())),
            clock,
        }
    }
}

impl GeocodeCacheStore for InMemoryGeocodeCacheStore {
    fn get<'a>(&'a self, key: &'a str) -> GeocodeCacheFuture<'a, Option<String>> {
        Box::pin(async move {
            let mut entries = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
            let Some(&(expires_at, _)) = entries.get(key) else {
                return Ok(None);
            };
            if (self.clock)() >= expires_at {
                entries.remove(key);
                return Ok(None);
            }
            Ok(entries.get(key).map(|(_, value)| value.clone()))
        })
    }

    fn set<'a>(
        &'a self,
        key: &'a str,
        value: &'a str,
        ttl_seconds: u64,
    ) -> GeocodeCacheFuture<'a, ()> {
        Box::pin(async move {
            #[expect(
                clippy::cast_precision_loss,
                reason = "monotonic seconds plus a TTL in seconds matches Python's time.monotonic() + ttl_seconds"
            )]
            let expires_at: f64 = (self.clock)() + ttl_seconds as f64;
            let mut entries = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
            entries.insert(key.to_owned(), (expires_at, value.to_owned()));
            Ok(())
        })
    }
}

/// Keyword arguments of [`RedisGeocodeCacheStore::new`]: Python's
/// `RedisGeocodeCacheStore`.
#[cfg(feature = "cache")]
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RedisGeocodeCacheStoreOptions {
    /// Optional namespace prepended to every key. Default `""`.
    pub prefix: String,
}

/// A [`GeocodeCacheStore`] over an async Redis client: Python's
/// `RedisGeocodeCacheStore`.
///
/// Pass [`AsyncRedisManager::client_proxy`](crate::cache::AsyncRedisManager::client_proxy)
/// so the store can be constructed before the lifespan connects.
#[cfg(feature = "cache")]
#[derive(Debug, Clone)]
pub struct RedisGeocodeCacheStore {
    redis: RedisClient,
    prefix: String,
}

#[cfg(feature = "cache")]
impl RedisGeocodeCacheStore {
    /// Build a Redis-backed geocode cache store over `redis`.
    #[must_use]
    pub fn new(redis: RedisClient, options: RedisGeocodeCacheStoreOptions) -> Self {
        Self {
            redis,
            prefix: options.prefix,
        }
    }

    /// Namespace prepended to every Redis key.
    #[must_use]
    pub fn prefix(&self) -> &str {
        &self.prefix
    }
}

#[cfg(feature = "cache")]
impl GeocodeCacheStore for RedisGeocodeCacheStore {
    fn get<'a>(&'a self, key: &'a str) -> GeocodeCacheFuture<'a, Option<String>> {
        Box::pin(async move {
            let full_key: String = format!("{}{key}", self.prefix);
            let raw: Option<Vec<u8>> = self
                .redis
                .query(redis::cmd("GET").arg(&full_key))
                .await
                .map_err(GeocodeCacheError::from)?;
            raw.map(|bytes| {
                String::from_utf8(bytes).map_err(|error| GeocodeCacheError(Box::new(error)))
            })
            .transpose()
        })
    }

    fn set<'a>(
        &'a self,
        key: &'a str,
        value: &'a str,
        ttl_seconds: u64,
    ) -> GeocodeCacheFuture<'a, ()> {
        Box::pin(async move {
            let full_key: String = format!("{}{key}", self.prefix);
            self.redis
                .query::<redis::Value>(
                    redis::cmd("SET")
                        .arg(&full_key)
                        .arg(value)
                        .arg("EX")
                        .arg(ttl_seconds),
                )
                .await
                .map_err(GeocodeCacheError::from)?;
            Ok(())
        })
    }
}

/// Keyword arguments of [`CachedGeocodingBackend::new`]: Python's
/// `CachedGeocodingBackend`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CachedGeocodingBackendOptions {
    /// Decimal places used to round coordinates in `reverse` (3 ≈ 111 m).
    pub precision: u32,
    /// Lifetime of each entry in seconds (default 30 days).
    pub ttl_seconds: u64,
    /// First segment of every key (`<prefix>:reverse:v1:...` /
    /// `<prefix>:search:v1:...`).
    pub key_prefix: String,
    /// When `true`, a `None` answer from the backend is stored as `""` too.
    pub cache_misses: bool,
}

impl Default for CachedGeocodingBackendOptions {
    fn default() -> Self {
        Self {
            precision: DEFAULT_GEOCODE_CACHE_PRECISION,
            ttl_seconds: DEFAULT_GEOCODE_CACHE_TTL_SECONDS,
            key_prefix: DEFAULT_GEOCODE_CACHE_KEY_PREFIX.to_owned(),
            cache_misses: false,
        }
    }
}

enum CacheLookup {
    Miss,
    HitNone,
    HitSome(Box<GeocodeResult>),
}

/// A [`GeocodingBackend`] that answers from a [`GeocodeCacheStore`]: Python's
/// `CachedGeocodingBackend`.
///
/// Privacy: `reverse` rounds the coordinate to `precision` places before
/// building the key and before calling the wrapped backend, so the exact GPS
/// reading never leaves the process. `geocode` keys by the SHA-256 hex digest
/// of the trimmed, casefolded query, so user input never appears in keys.
///
/// Failure policy: store failures and unparseable cached payloads are logged
/// at `WARN` and treated as misses; wrapped backend errors propagate
/// unchanged.
#[derive(Clone)]
pub struct CachedGeocodingBackend {
    backend: Arc<dyn GeocodingBackend>,
    store: Arc<dyn GeocodeCacheStore>,
    precision: u32,
    ttl_seconds: u64,
    key_prefix: String,
    cache_misses: bool,
}

impl fmt::Debug for CachedGeocodingBackend {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("CachedGeocodingBackend")
            .field("precision", &self.precision)
            .field("ttl_seconds", &self.ttl_seconds)
            .field("key_prefix", &self.key_prefix)
            .field("cache_misses", &self.cache_misses)
            .finish_non_exhaustive()
    }
}

impl CachedGeocodingBackend {
    /// Wrap `backend` with `store` in front of it.
    #[must_use]
    pub fn new(
        backend: Arc<dyn GeocodingBackend>,
        store: Arc<dyn GeocodeCacheStore>,
        options: CachedGeocodingBackendOptions,
    ) -> Self {
        Self {
            backend,
            store,
            precision: options.precision,
            ttl_seconds: options.ttl_seconds,
            key_prefix: options.key_prefix,
            cache_misses: options.cache_misses,
        }
    }

    /// Decimal places used to round coordinates in `reverse`.
    #[must_use]
    pub const fn precision(&self) -> u32 {
        self.precision
    }

    /// Lifetime given to every entry written to the store.
    #[must_use]
    pub const fn ttl_seconds(&self) -> u64 {
        self.ttl_seconds
    }

    /// First segment of every cache key.
    #[must_use]
    pub fn key_prefix(&self) -> &str {
        &self.key_prefix
    }

    /// Whether `None` backend results are cached too.
    #[must_use]
    pub const fn cache_misses(&self) -> bool {
        self.cache_misses
    }

    fn round_coordinate(&self, coordinate: &Coordinate) -> Coordinate {
        Coordinate::new(
            round_python(coordinate.latitude, self.precision),
            round_python(coordinate.longitude, self.precision),
        )
    }

    fn reverse_key(&self, coordinate: &Coordinate) -> String {
        let places: usize = self.precision as usize;
        format!(
            "{}:reverse:{KEY_VERSION}:{:.places$}:{:.places$}",
            self.key_prefix, coordinate.latitude, coordinate.longitude
        )
    }

    fn search_key(&self, query: &str) -> String {
        let normalized: String = casefold(strip(query));
        let mut digest: String = String::with_capacity(64);
        for byte in Sha256::digest(normalized.as_bytes()) {
            let _ = write!(digest, "{byte:02x}");
        }
        format!("{}:search:{KEY_VERSION}:{digest}", self.key_prefix)
    }

    async fn read_cache(&self, key: &str) -> CacheLookup {
        let raw: Option<String> = match self.store.get(key).await {
            Ok(value) => value,
            Err(error) => {
                tracing::warn!("Geocode cache read failed for {key}: {error}");
                return CacheLookup::Miss;
            }
        };
        let Some(raw) = raw else {
            return CacheLookup::Miss;
        };
        if raw == NO_RESULT {
            return CacheLookup::HitNone;
        }
        match parse_cached_result(&raw) {
            Ok(result) => CacheLookup::HitSome(Box::new(result)),
            Err(error) => {
                tracing::warn!("Geocode cache payload for {key} failed to parse: {error}");
                CacheLookup::Miss
            }
        }
    }

    async fn write_cache(&self, key: &str, result: Option<&GeocodeResult>) {
        if result.is_none() && !self.cache_misses {
            return;
        }
        let payload: String = match result {
            None => NO_RESULT.to_owned(),
            Some(found) => match serde_json::to_string(found) {
                Ok(serialized) => serialized,
                Err(error) => {
                    tracing::warn!("Geocode cache write failed for {key}: {error}");
                    return;
                }
            },
        };
        if let Err(error) = self.store.set(key, &payload, self.ttl_seconds).await {
            tracing::warn!("Geocode cache write failed for {key}: {error}");
        }
    }
}

impl GeocodingBackend for CachedGeocodingBackend {
    fn geocode<'a>(&'a self, query: &'a str) -> GeocodingFuture<'a, Option<GeocodeResult>> {
        Box::pin(async move {
            let key: String = self.search_key(query);
            match self.read_cache(&key).await {
                CacheLookup::HitNone => return Ok(None),
                CacheLookup::HitSome(result) => return Ok(Some(*result)),
                CacheLookup::Miss => {}
            }
            let result: Option<GeocodeResult> = self.backend.geocode(query).await?;
            self.write_cache(&key, result.as_ref()).await;
            Ok(result)
        })
    }

    fn reverse<'a>(
        &'a self,
        coordinate: &'a Coordinate,
    ) -> GeocodingFuture<'a, Option<GeocodeResult>> {
        Box::pin(async move {
            let rounded: Coordinate = self.round_coordinate(coordinate);
            let key: String = self.reverse_key(&rounded);
            match self.read_cache(&key).await {
                CacheLookup::HitNone => return Ok(None),
                CacheLookup::HitSome(result) => return Ok(Some(*result)),
                CacheLookup::Miss => {}
            }
            let result: Option<GeocodeResult> = self.backend.reverse(&rounded).await?;
            self.write_cache(&key, result.as_ref()).await;
            Ok(result)
        })
    }
}

/// Round `value` to `precision` decimal places using exact half-to-even
/// decimal rounding, collapsing `-0.0` into `+0.0`, matching Python's
/// `round(value, precision) + 0.0`.
fn round_python(value: f64, precision: u32) -> f64 {
    if !value.is_finite() {
        return value;
    }
    let places: usize = precision as usize;
    let formatted: String = format!("{value:.places$}");
    formatted.parse::<f64>().unwrap_or(value) + 0.0
}

fn parse_cached_result(raw: &str) -> Result<GeocodeResult, String> {
    let value: Value = serde_json::from_str(raw).map_err(|error| error.to_string())?;
    GeocodeResult::model_validate(&value).map_err(|error| format!("{error:?}"))
}
