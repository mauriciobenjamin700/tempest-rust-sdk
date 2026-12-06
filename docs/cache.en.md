# Cache and Redis stores

The `cache` feature brings Redis to the crate: `AsyncRedisManager` owns the
client, `cached` stores the result of an `async` call and `CacheInvalidator`
drops the entries when the data changes. The same client becomes the shared
store of the rate limit, the honeypot, idempotency and the attempt
throttle. It is the port of `tempest_fastapi_sdk.cache` and of the Python
`Redis*` stores.

```toml
[dependencies]
tempest-rust-sdk = { version = "0.0.0", features = ["cache", "api"] }
```

The `cache` feature is Python's `[cache]` extra. The HTTP stores
(`RedisRateLimitStore`, `RedisBanStore`, `RedisIdempotencyStore`) also need
`api`.

!!! tip "One Redis, two SDKs"
    Every key, value and TTL is written as Python writes it: the same Lua
    script in the rate limit, the same JSON in idempotency, the same key in
    the cache. A Rust replica and a Python one share one Redis. The contract
    test runs the same operations through both SDKs against a real Redis and
    compares what was stored.

## The client

`AsyncRedisManager::new` takes the URL, and `connect` builds the client
**without opening a connection**, as Python's `Redis.from_url` does: the
first command connects, and a dropped connection is reopened by the next
one.

```rust
use tempest_rust_sdk::cache::AsyncRedisManager;

# tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(async {
let redis: AsyncRedisManager = AsyncRedisManager::new("redis://127.0.0.1:6379/0");
assert!(redis.client().is_err());

redis.connect().await.unwrap();
assert!(redis.client().is_ok());

redis.disconnect();
assert_eq!(
    redis.client().unwrap_err().to_string(),
    "AsyncRedisManager.connect() must be called before accessing the client."
);
# });
```

- `client()` returns the live `ConnectionManager`, for commands the SDK does
  not wrap. The `redis` crate is re-exported as
  `tempest_rust_sdk::cache::redis`, at the matching version.
- `client_proxy()` returns a `RedisClient`: a handle that resolves the live
  client **on every command**. The stores take it, so they can be built
  before `connect` and keep working after a `disconnect` + `connect`.
- `health_check()` sends `PING` and answers a `bool`; an error becomes a
  `WARN` log.

In the API's `health` routes it is one named check:

```rust
use tempest_rust_sdk::api::{HealthRouterOptions, health_check};
use tempest_rust_sdk::cache::AsyncRedisManager;

# async fn run() {
let redis: AsyncRedisManager = AsyncRedisManager::new("redis://127.0.0.1:6379/0");
redis.connect().await.unwrap();
let mut options: HealthRouterOptions = HealthRouterOptions::default();
let probe: AsyncRedisManager = redis.clone();
options.checks.insert(
    "redis".to_owned(),
    health_check(move || {
        let probe: AsyncRedisManager = probe.clone();
        async move { probe.health_check().await }
    }),
);
# }
```

!!! note "Redis down"
    `AsyncRedisManager::new` retries the connection twice
    (`DEFAULT_CONNECTION_RETRIES`) before a command fails: about 3.5 s
    against an unreachable Redis, measured. The `redis` crate's default (six
    retries) held each command for 16.5 s, and a fail-open store holds the
    request that whole time. For another policy, use
    `AsyncRedisManager::with_config` with a `ConnectionManagerConfig`.

## Caching a call's result

Rust has no decorator. `cached(&redis, CachedOptions { .. })` builds the
cache once, and every call goes through `call`, with the function's name and
the arguments that identify the result:

```rust
use serde::{Deserialize, Serialize};
use tempest_rust_sdk::AppError;
use tempest_rust_sdk::cache::{AsyncRedisManager, CacheArgs, Cached, CachedOptions, cached};

#[derive(Serialize, Deserialize)]
struct Profile {
    id: i64,
    name: String,
}

async fn load_profile(user_id: i64) -> Result<Profile, AppError> {
    Ok(Profile { id: user_id, name: "Ana".to_owned() })
}

async fn get_profile(profiles: &Cached, user_id: i64) -> Result<Profile, AppError> {
    profiles
        .call("get_profile", &CacheArgs::new().kwarg("user_id", user_id), || {
            load_profile(user_id)
        })
        .await
}

# async fn run() -> Result<(), AppError> {
let redis: AsyncRedisManager = AsyncRedisManager::new("redis://127.0.0.1:6379/0");
redis.connect().await.unwrap();
let profiles: Cached = cached(&redis, CachedOptions {
    ttl: 60,
    key_prefix: "users:".to_owned(),
    ..CachedOptions::default()
});
let profile: Profile = get_profile(&profiles, 7).await?;
# let _ = profile;
# Ok(())
# }
```

On a miss the function runs, and its `Ok` is stored as JSON with the TTL. On
a hit the stored JSON is decoded and the function **does not run**. An
`Err` from the function comes back as is and nothing is stored.

| Option | Default | What it does |
| --- | --- | --- |
| `ttl` | `300` | entry lifetime in seconds; `0` stores without expiry |
| `key_prefix` | `""` | prefix of every key and every label registry |
| `key_builder` | `None` | replaces the default key |
| `skip_cache` | `None` | `true` bypasses the cache (read and write) for that call |
| `namespace` | `None` | coarse label of every entry of this cache |
| `tags` | `TagSpec::None` | fine labels: fixed (`Static`) or per call (`PerCall`) |

### The key

The default key is `<key_prefix><name>:<32 hex>`, the start of a SHA-256 of
the arguments in JSON, keyword arguments sorted by name.
`default_key_builder` computes it, for whoever needs the exact key (in
`invalidate_keys`, say):

```rust
use tempest_rust_sdk::cache::{CacheArgs, default_key_builder};

let args: CacheArgs = CacheArgs::new().arg("BR").kwarg("lang", "pt-BR");
let key: String = default_key_builder("lookup", &args);
assert!(key.starts_with("lookup:"));
assert_eq!(key.len(), "lookup:".len() + 32);
```

The arguments are JSON (`serde_json::Value`): text, number, boolean, `null`,
list and object give the key Python gives for `str`, `int`, `float`, `bool`,
`None`, `list` and `dict`.

!!! warning "UUID, dates and `Decimal`"
    Python tags those types in the key (`{"__t__": "UUID", "v": ...}`). In
    Rust they arrive as text, so the key is the one of the Python call with
    `str(value)`. To share the entry with a Python service, pass text on both
    sides.

### Dropping entries by label

With `namespace` and `tags`, every entry joins one Redis set per label
(`users:__ns__:profiles`, `users:__tag__:user:42`). When the data changes,
`CacheInvalidator` deletes every entry that depends on it at once:

```rust
use std::sync::Arc;
use tempest_rust_sdk::cache::{
    AsyncRedisManager, CacheArgs, CacheInvalidator, CacheInvalidatorOptions, Cached,
    CachedOptions, TagSpec, cached,
};

# async fn run() -> Result<(), tempest_rust_sdk::cache::CacheError> {
let redis: AsyncRedisManager = AsyncRedisManager::new("redis://127.0.0.1:6379/0");
redis.connect().await?;
let profiles: Cached = cached(&redis, CachedOptions {
    key_prefix: "users:".to_owned(),
    namespace: Some("profiles".to_owned()),
    tags: TagSpec::PerCall(Arc::new(|args: &CacheArgs| {
        vec![format!("user:{}", args.kwargs["user_id"])]
    })),
    ..CachedOptions::default()
});

let invalidator: CacheInvalidator = CacheInvalidator::new(
    &redis,
    CacheInvalidatorOptions { key_prefix: "users:".to_owned() },
);
let deleted: u64 = invalidator.invalidate_tag("user:42").await?;
# let _ = (profiles, deleted);
# Ok(())
# }
```

- `invalidate_namespace` deletes the whole namespace; `invalidate_tag` and
  `invalidate_tags` delete by label, counting an entry with several labels
  once.
- `invalidate_keys` deletes exact keys, prefix included.
- A registry gets the entry's TTL on every write, so it expires after its
  newest member. Use the same `key_prefix` in the cache and the invalidator.

## The Redis stores

The middlewares keep state in a store. The in-memory one serves a single
process; with several replicas they must all see the same state. Each store
below takes the `client_proxy()`:

```rust
use std::sync::Arc;
use tempest_rust_sdk::api::{
    IdempotencyMiddleware, IdempotencyOptions, IdempotencyStore, RateLimitStore, RedisBanStore,
    RedisBanStoreOptions, RedisIdempotencyStore, RedisIdempotencyStoreOptions,
    RedisRateLimitStore, RedisRateLimitStoreOptions,
};
use tempest_rust_sdk::cache::AsyncRedisManager;
use tempest_rust_sdk::throttle::{AttemptThrottle, AttemptThrottleOptions};

# async fn run() {
let redis: AsyncRedisManager = AsyncRedisManager::new("redis://127.0.0.1:6379/0");
redis.connect().await.unwrap();

let rate_limit: Arc<dyn RateLimitStore> = Arc::new(RedisRateLimitStore::new(
    redis.client_proxy(),
    RedisRateLimitStoreOptions::default(),
));
let bans: RedisBanStore = RedisBanStore::new(redis.client_proxy(), RedisBanStoreOptions::default());
let idempotency: Arc<dyn IdempotencyStore> = Arc::new(RedisIdempotencyStore::new(
    redis.client_proxy(),
    RedisIdempotencyStoreOptions::default(),
));
let middleware = IdempotencyMiddleware::new(idempotency, IdempotencyOptions::default()).unwrap();
let throttle: AttemptThrottle = AttemptThrottle::new(
    Arc::new(redis.client_proxy()),
    5,
    900,
    AttemptThrottleOptions::default(),
)
.unwrap();
# let _ = (rate_limit, bans, middleware, throttle);
# }
```

| Store | Key | Value | Redis failure |
| --- | --- | --- | --- |
| `RedisRateLimitStore` | `ratelimit:<key>` (`namespace`) | sorted set of timestamps from Redis' clock, one atomic Lua script | lets the request through (`fail_open: true`); `false` answers `500` |
| `AttemptThrottle` over `RedisClient` | `throttle:<key>` (`namespace`) | counter via `INCR`/`EXPIRE` | lets it through (the throttle's `fail_open`) |
| `RedisBanStore` | `honeypot:ban:<ip>` (`prefix`) | the target that earned the ban, with `EX` | the middleware lets it through and logs `WARN` |
| `RedisIdempotencyStore` | `idem:<key>` (`prefix`) | JSON `status_code`, `headers`, `body_b64`, `media_type`, `fingerprint` | the request answers `500` |

The rate limit reads the **Redis server's** time inside the script, so
replicas with clocks that disagree share one window.

## Different from Python

| Where | Python | Rust |
| --- | --- | --- |
| `@cached` | A decorator on the function. | `cached(...)` returns a `Cached`; every call goes through `call(name, &args, \|\| future)`. |
| Key argument | Any value; UUID, dates, `Decimal`, `bytes`, dataclasses and Pydantic models are type-tagged; an unencodable object runs without the cache. | JSON (`CacheArgs`); a rich type becomes text first. |
| Method receiver | `self`/`cls` is left out of the key. | Does not exist: the key arguments are the ones you pass. |
| `serializer` / `deserializer` | Pluggable (`json.dumps`/`json.loads`). | `serde_json` in Python's `json.dumps` format; a value that does not decode as `T` is recomputed. |
| `decode_responses`, `**client_kwargs` | Forwarded to `redis-py`. | `with_config(url, ConnectionManagerConfig)`; a value is read as bytes or text by the type asked for. |
| `disconnect` | `async`, closes the pool. | Synchronous: drops the client; commands in flight finish on it. `connect` stays `async`. |
| Reconnect attempts | `redis-py`'s (~5 s to fail). | `DEFAULT_CONNECTION_RETRIES` (2, ~3.5 s to fail). |
| `rediss://` (TLS) | Supported. | Not yet: the `redis` crate comes without a TLS stack (D28). |
| `get_client_context`, `client_dependency` | FastAPI dependencies. | `client()` or `client_proxy()`. |
| `RedisIdempotencyStore`, `media_type` | Read and used on replay. | Written as `null`, ignored on read: the `Content-Type` is already in `headers`. |

## Recap

- `AsyncRedisManager::new(url)` + `connect()`; the stores take
  `client_proxy()`.
- `cached` + `call` store the result; `CacheInvalidator` drops by namespace,
  tag or key.
- `RedisRateLimitStore`, `RedisBanStore`, `RedisIdempotencyStore` and
  `AttemptThrottle` over `RedisClient` share state between replicas, and with
  the Python replicas.
