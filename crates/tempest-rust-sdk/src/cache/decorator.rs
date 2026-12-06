//! Read-through caching of an async call in Redis: Python's `@cached`.

use std::fmt;
use std::future::Future;
use std::sync::Arc;

use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value};

use super::invalidation::{namespace_registry_key, tag_registry_key};
use super::manager::{AsyncRedisManager, CacheError, RedisClient};
use crate::encoding::sha256_hex;
use crate::exceptions::AppError;
use crate::python;

/// The arguments of one cached call, as Python's `(args, kwargs)`.
///
/// They feed the default key and the per-call hooks (`key_builder`,
/// `skip_cache`, `tags`); the cached future itself captures what it needs.
/// Values are JSON: the key is the one Python builds for the same `str`,
/// `int`, `float`, `bool`, `None`, `list` and `dict` arguments, so a Rust
/// and a Python service share entries.
///
/// ```
/// use tempest_rust_sdk::cache::CacheArgs;
///
/// let args: CacheArgs = CacheArgs::new().arg("pt-BR").kwarg("user_id", 42);
/// assert_eq!(args.kwargs["user_id"], 42);
/// ```
#[derive(Debug, Clone, Default, PartialEq)]
pub struct CacheArgs {
    /// Positional arguments, in order.
    pub args: Vec<Value>,
    /// Keyword arguments; the default key sorts them by name.
    pub kwargs: Map<String, Value>,
}

impl CacheArgs {
    /// No arguments.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Append a positional argument.
    #[must_use]
    pub fn arg(mut self, value: impl Into<Value>) -> Self {
        self.args.push(value.into());
        self
    }

    /// Set a keyword argument.
    #[must_use]
    pub fn kwarg(mut self, name: impl Into<String>, value: impl Into<Value>) -> Self {
        self.kwargs.insert(name.into(), value.into());
        self
    }
}

/// Builds the key fragment from the cached function's name and the call's
/// arguments; the cache prepends `key_prefix`.
pub type KeyBuilder = Arc<dyn Fn(&str, &CacheArgs) -> String + Send + Sync>;

/// Answers `true` for a call that bypasses the cache, read and write.
pub type SkipCache = Arc<dyn Fn(&CacheArgs) -> bool + Send + Sync>;

/// Builds the tags of one call's entry.
pub type TagBuilder = Arc<dyn Fn(&CacheArgs) -> Vec<String> + Send + Sync>;

/// The tags an entry carries: Python's `TagSpec`.
#[derive(Clone, Default)]
pub enum TagSpec {
    /// No tags.
    #[default]
    None,
    /// The same tags on every entry.
    Static(Vec<String>),
    /// Tags built from each call's arguments (`user:42`).
    PerCall(TagBuilder),
}

impl fmt::Debug for TagSpec {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::None => formatter.write_str("None"),
            Self::Static(tags) => formatter.debug_tuple("Static").field(tags).finish(),
            Self::PerCall(_) => formatter.write_str("PerCall(..)"),
        }
    }
}

impl TagSpec {
    fn resolve(&self, args: &CacheArgs) -> Vec<String> {
        match self {
            Self::None => Vec::new(),
            Self::Static(tags) => tags.clone(),
            Self::PerCall(builder) => builder(args),
        }
    }
}

/// The keyword arguments of [`cached`].
#[derive(Clone)]
pub struct CachedOptions {
    /// Entry TTL in seconds; `0` stores without expiry. The registry sets
    /// get the same TTL. Default `300`.
    pub ttl: u64,
    /// Prepended to every key, and to the registry names; pass the same
    /// to [`CacheInvalidator`](super::CacheInvalidator). Default `""`.
    pub key_prefix: String,
    /// Replaces [`default_key_builder`].
    pub key_builder: Option<KeyBuilder>,
    /// Bypasses the cache for the calls it answers `true` for.
    pub skip_cache: Option<SkipCache>,
    /// The coarse label every entry of this cache carries.
    pub namespace: Option<String>,
    /// The fine labels of each entry.
    pub tags: TagSpec,
}

impl Default for CachedOptions {
    fn default() -> Self {
        Self {
            ttl: 300,
            key_prefix: String::new(),
            key_builder: None,
            skip_cache: None,
            namespace: None,
            tags: TagSpec::None,
        }
    }
}

impl fmt::Debug for CachedOptions {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("CachedOptions")
            .field("ttl", &self.ttl)
            .field("key_prefix", &self.key_prefix)
            .field("namespace", &self.namespace)
            .field("tags", &self.tags)
            .finish_non_exhaustive()
    }
}

/// The default key fragment: `<func_name>:<32 hex>`, Python's
/// `_default_key_builder`.
///
/// The hex is the start of a SHA-256 over
/// `{"args":[...],"kwargs":{...}}`, compact, ASCII-escaped and with the
/// keyword arguments sorted by name, exactly as Python's `json.dumps`
/// writes it. Prepend the cache's `key_prefix` to get the Redis key.
///
/// ```
/// use tempest_rust_sdk::cache::{CacheArgs, default_key_builder};
///
/// let key: String = default_key_builder("get_profile", &CacheArgs::new().kwarg("user_id", 1));
/// assert!(key.starts_with("get_profile:"));
/// assert_eq!(key.len(), "get_profile:".len() + 32);
/// ```
#[must_use]
pub fn default_key_builder(func_name: &str, args: &CacheArgs) -> String {
    let mut kwargs: Vec<(&String, &Value)> = args.kwargs.iter().collect();
    kwargs.sort_by(|left, right| left.0.cmp(right.0));
    let mut sorted: Map<String, Value> = Map::new();
    for (name, value) in kwargs {
        sorted.insert(name.clone(), value.clone());
    }
    let mut payload: Map<String, Value> = Map::new();
    payload.insert("args".to_owned(), Value::Array(args.args.clone()));
    payload.insert("kwargs".to_owned(), Value::Object(sorted));
    let digest: String = sha256_hex(&python::dumps_ascii(&Value::Object(payload), true));
    format!("{func_name}:{}", &digest[..32])
}

/// A read-through Redis cache for one async function, Python's
/// `@cached(redis, ...)`.
///
/// Rust has no decorator: build the cache once and route each call through
/// [`call`](Self::call), with the function's name and the arguments that
/// identify the result. On a hit the stored JSON is decoded and the future
/// never runs; on a miss it runs, and an `Ok` is stored with the TTL and
/// added to its namespace and tag registries.
///
/// ```rust,no_run
/// use serde::{Deserialize, Serialize};
/// use tempest_rust_sdk::AppError;
/// use tempest_rust_sdk::cache::{AsyncRedisManager, CacheArgs, Cached, CachedOptions, cached};
///
/// #[derive(Serialize, Deserialize)]
/// struct Profile {
///     id: i64,
///     name: String,
/// }
///
/// async fn load_profile(user_id: i64) -> Result<Profile, AppError> {
///     Ok(Profile { id: user_id, name: "Ana".to_owned() })
/// }
///
/// # async fn run(redis: AsyncRedisManager) -> Result<(), AppError> {
/// let profiles: Cached = cached(&redis, CachedOptions {
///     ttl: 60,
///     key_prefix: "users:".to_owned(),
///     ..CachedOptions::default()
/// });
/// let profile: Profile = profiles
///     .call("get_profile", &CacheArgs::new().kwarg("user_id", 7), || load_profile(7))
///     .await?;
/// # let _ = profile;
/// # Ok(())
/// # }
/// ```
#[derive(Debug, Clone)]
pub struct Cached {
    client: RedisClient,
    options: CachedOptions,
}

/// Cache calls in `redis`: Python's `cached(redis, **options)`.
///
/// Building it never touches Redis; a call before
/// [`AsyncRedisManager::connect`] fails with a `500`, as Python's
/// `RuntimeError` does.
#[must_use]
pub fn cached(redis: &AsyncRedisManager, options: CachedOptions) -> Cached {
    Cached {
        client: redis.client_proxy(),
        options,
    }
}

impl Cached {
    /// The entry key of a call: `key_prefix` plus the key builder's
    /// fragment.
    #[must_use]
    pub fn key(&self, func_name: &str, args: &CacheArgs) -> String {
        let fragment: String = match &self.options.key_builder {
            Some(builder) => builder(func_name, args),
            None => default_key_builder(func_name, args),
        };
        format!("{}{fragment}", self.options.key_prefix)
    }

    /// Answer the call from the cache, or run `func` and store its `Ok`.
    ///
    /// A stored value that does not decode as `T` is logged
    /// (`cached_deserialization_failed`) and recomputed; a result that does
    /// not encode is logged (`cached_serialization_failed`) and returned
    /// without being stored. An `Err` from `func` is returned and nothing
    /// is stored.
    ///
    /// # Errors
    ///
    /// `func`'s error, or a `500` when Redis fails or no client is live.
    pub async fn call<T, F, Fut>(
        &self,
        func_name: &str,
        args: &CacheArgs,
        func: F,
    ) -> Result<T, AppError>
    where
        T: Serialize + DeserializeOwned,
        F: FnOnce() -> Fut,
        Fut: Future<Output = Result<T, AppError>>,
    {
        if self
            .options
            .skip_cache
            .as_ref()
            .is_some_and(|skip| skip(args))
        {
            return func().await;
        }
        let key: String = self.key(func_name, args);
        let stored: Option<Vec<u8>> = self.client.query(redis::cmd("GET").arg(&key)).await?;
        if let Some(stored) = stored {
            match serde_json::from_slice::<T>(&stored) {
                Ok(decoded) => return Ok(decoded),
                Err(error) => {
                    tracing::warn!(key = %key, error = %error, "cached_deserialization_failed");
                }
            }
        }
        let result: T = func().await?;
        let payload: String = match serde_json::to_value(&result) {
            Ok(value) => python::dumps_ascii(&value, false),
            Err(error) => {
                tracing::warn!(key = %key, error = %error, "cached_serialization_failed");
                return Ok(result);
            }
        };
        let mut set: redis::Cmd = redis::cmd("SET");
        set.arg(&key).arg(payload);
        if self.options.ttl > 0 {
            set.arg("EX").arg(self.options.ttl);
        }
        self.client.query::<()>(&set).await?;
        self.register_labels(&key, &self.options.tags.resolve(args))
            .await?;
        Ok(result)
    }

    async fn register_labels(&self, key: &str, tags: &[String]) -> Result<(), CacheError> {
        if self.options.namespace.is_none() && tags.is_empty() {
            return Ok(());
        }
        let prefix: &str = &self.options.key_prefix;
        let mut registries: Vec<String> = Vec::new();
        if let Some(namespace) = &self.options.namespace {
            registries.push(namespace_registry_key(prefix, namespace));
        }
        registries.extend(tags.iter().map(|tag| tag_registry_key(prefix, tag)));
        let mut pipeline: redis::Pipeline = redis::pipe();
        pipeline.atomic();
        for registry in &registries {
            pipeline.cmd("SADD").arg(registry).arg(key).ignore();
            if self.options.ttl > 0 {
                pipeline
                    .cmd("EXPIRE")
                    .arg(registry)
                    .arg(self.options.ttl)
                    .ignore();
            }
        }
        let mut connection = self.client.connection()?;
        pipeline
            .query_async::<()>(&mut connection)
            .await
            .map_err(CacheError::from)
    }
}
