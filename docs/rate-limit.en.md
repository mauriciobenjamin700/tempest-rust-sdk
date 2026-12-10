# Rate limit

Three pieces, the same as in Python:

- `RateLimitMiddleware` limits the whole app, per IP or per whoever you
  choose (user, tenant, API key).
- `make_rate_limit_dependency` limits **one** route, and can count by a
  body field (the invited e-mail, the phone that receives the SMS).
- `AttemptThrottle` counts **failures** of a domain action (login,
  verification code) and blocks after N.

The first two answer the same `429` with the same headers, so the client
cannot tell which one refused it:

```json
{"detail":"Too many requests","code":"TOO_MANY_REQUESTS","details":{"retry_after_seconds":8,"limit":3}}
```

A contract test runs the same scenarios on both SDKs with a fake clock and
compares status, body and headers: 56 requests in 14 middleware scenarios,
31 requests to limited routes, 220 `key_by_*` keys, 80 `key_by_body_field`
keys and 50 throttle operations
(`cargo test --all-features --test rate_limit_contract --test throttle_contract`).

## The whole app

```rust
use axum::{Router, routing::get};
use tempest_rust_sdk::api::{RateLimitMiddleware, RateLimitOptions};

let limiter = RateLimitMiddleware::new(RateLimitOptions {
    max_requests: 100,
    window_seconds: 60.0,
    trusted_ip_header: Some("x-real-ip".to_owned()),
    exempt_paths: vec!["/health/liveness".to_owned(), "/health/readiness".to_owned()],
    ..RateLimitOptions::default()
})
.unwrap();

let app: Router = Router::new()
    .route("/api/items", get(|| async { "ok" }))
    .layer(limiter);
```

The window **slides**: each key keeps the instants of its latest requests,
and the one that would exceed `max_requests` in the last `window_seconds` is
refused. The default is 60 per 60 s.

- An accepted response carries `RateLimit-Limit` and `RateLimit-Remaining`.
- The `429` also carries `RateLimit-Reset` and `Retry-After`, both the
  seconds until the oldest request leaves the window (at least `1`).
- `limit_headers: false` drops the `RateLimit-*`; `retry_after_header:
  false` drops `Retry-After`. `error_message` and `error_code` change the
  envelope's `detail` and `code`.
- `exempt_paths` matches by equality; `exempt_prefixes` by text prefix
  (`/api/sse` also covers `/api/sse-legacy`). An exempt path neither counts
  nor gets headers.
- The layer runs before routing, so a path that answers `404` counts too.
- `max_requests` below 1 or a `window_seconds` that is not positive is a
  `RateLimitConfigError`, with the message of Python's `ValueError`.

!!! warning "Behind a proxy, say where the IP comes from"
    Without `trusted_ip_header`, the key is the TCP peer, which becomes the
    proxy as soon as one fronts the app: every client lands in one bucket.
    Name the header **your** proxy writes (`proxy_set_header X-Real-IP
    $remote_addr`), never the `X-Forwarded-For` the client sends.

## Who counts: the keys

`key_func` swaps the IP for another identity. The `key_by_*` factories return
a `RateLimitKeyFn`, which reads the request head:

| Factory | Key | Without identity |
| --- | --- | --- |
| `key_by_ip(trusted_header)` | `ip:<addr>` | `ip:unknown` |
| `key_by_header(name, is_known, ...)` | `<scope>:<value>` | `ip:<addr>` or `<scope>:anonymous` |
| `key_by_jwt_claim(jwt, claim, ...)` | `<scope>:<claim value>` | `ip:<addr>` or `<scope>:anonymous` |
| `key_by_jwt_subject(jwt, ...)` | `user:<sub>` | `ip:<addr>` or `user:anonymous` |

```rust
use std::sync::Arc;
use axum::{Router, routing::get};
use tempest_rust_sdk::api::{
    KeyByJwtSubjectOptions, RateLimitMiddleware, RateLimitOptions, key_by_jwt_subject,
};
use tempest_rust_sdk::auth::{JwtOptions, JwtUtils};

let jwt = Arc::new(JwtUtils::new("s3cret-key-with-at-least-32-bytes!!", JwtOptions::default()));
let limiter = RateLimitMiddleware::new(RateLimitOptions {
    max_requests: 30,
    key_func: Some(key_by_jwt_subject(jwt, KeyByJwtSubjectOptions {
        trusted_ip_header: Some("x-real-ip".to_owned()),
        ..KeyByJwtSubjectOptions::default()
    })),
    ..RateLimitOptions::default()
})
.unwrap();
let app: Router = Router::new().route("/api/me", get(|| async { "ok" })).layer(limiter);
```

The token is decoded without failing: missing, invalid or without the claim,
the key falls back to the IP, so anonymous traffic is still limited. The
decoder is the `JwtDecoder` trait, which `JwtUtils` implements under the
`auth` feature.

!!! warning "A made-up API key gets no fresh bucket"
    `key_by_header` runs before any authentication, so the header is
    whatever the client sent. Only a value `is_known` accepts gets its own
    bucket; anything else falls into the IP bucket. Without that, a client
    sending a new key per request would get a new budget each time.

```rust
use tempest_rust_sdk::api::{KeyByHeaderOptions, key_by_header};

let issued: Vec<String> = vec!["key-a".to_owned()];
let key = key_by_header(
    "x-api-key",
    move |value: &str| issued.iter().any(|known| known == value),
    KeyByHeaderOptions { scope: "apikey".to_owned(), ..KeyByHeaderOptions::default() },
);
# let _ = key;
```

## One route

The middleware only narrows by subtraction (`exempt_paths`) and does not
read the body. `make_rate_limit_dependency` covers the rest: it limits the
route you hang it on with `route_layer`, and counts by as many keys as you
want.

```rust
use std::sync::Arc;
use axum::{Router, routing::post};
use tempest_rust_sdk::api::{
    KeyByBodyFieldOptions, MemoryRateLimitStore, RateLimitDependencyOptions, RateLimitStore,
    key_by_body_field, key_by_ip, make_rate_limit_dependency,
};

let store: Arc<dyn RateLimitStore> = Arc::new(MemoryRateLimitStore::new());
let limit = make_rate_limit_dependency(store, 5, 3600.0, RateLimitDependencyOptions {
    key: Some(vec![
        key_by_ip(Some("x-real-ip")).into(),
        key_by_body_field("email", KeyByBodyFieldOptions::default()),
    ]),
    ..RateLimitDependencyOptions::default()
})
.unwrap();

let app: Router = Router::new()
    .route("/api/invites", post(|| async { "sent" }))
    .route_layer(limit);
```

- Each request counts against **every** key produced, in order. The first
  one over the limit refuses with `429`, and the keys after it spend no
  budget.
- An accepted response carries `RateLimit-Limit` and the **lowest**
  `RateLimit-Remaining` across the keys. An error response (an `AppError` or
  the validation `422`) does not, as in Python, where the exception handler
  builds another response.
- The bucket is prefixed with `"<METHOD> <path template>"` (`POST
  /api/invites`): two routes with the same limit have separate budgets, and
  `/users/1` and `/users/2` share one. The same `scope: Some("...")` on
  several routes makes them share a budget.
- The refusal is an `AppError` (`TooManyRequestsException` with your
  `error_code`): with a catalog, `register_exception_handlers` translates
  `detail`. The middleware's `429` is not translated, as in Python.
- `key: None` counts by the IP of `trusted_ip_header`; `key: Some(vec![])`
  produces no key and limits nothing. Passing `key` **and**
  `trusted_ip_header` is a `RateLimitConfigError`: the header would be
  ignored.

`key_by_body_field` reads a field of the JSON body. With `normalize`
(default) it strips and lowercases, so `" Ana@X.com"` and `"ana@x.com"` share
a bucket; with `hash_value` (default) the key holds the SHA-256 of the value,
and the store never sees the e-mail. A body that is not JSON, not an object,
or lacks the field as text or number produces no key: the handler's
validation answers, and the other keys still count the request. The layer
reads the body only when a key asks for it.

## Token buckets and per-plan quotas

The sliding window answers "did it pass N in the last W seconds?". A paid
API needs two more things:

- **bursts**: a `RateLimitRule` with `burst` is a *token bucket*. The
  sustained rate (`max_requests` per `window_seconds`) is split from the
  burst it absorbs (the capacity);
- **per-plan quotas**: `free` with 60/min and a daily ceiling, `pro` with
  10/s and a burst of 50. Several rules on one request, checked
  **together**: a refusal by the daily ceiling spends no token of the
  per-minute bucket.

`RateLimitOptions::policy` replaces `max_requests`/`window_seconds` with the
list the policy picks (`StaticRateLimitPolicy` or `PlanRateLimitPolicy`),
and `quota_store` keeps the counters: `MemoryQuotaStore` in one process, the
`RedisQuotaStore` of the `cache` feature across replicas (Python's Lua
script, on the Redis server's clock). The plan comes from `plan_by_header`
or `plan_by_jwt_claim`; `key_by_plan_principal` prefixes the key with the
plan, so a principal who changes plan starts fresh.

```rust
use std::sync::Arc;
use axum::{Router, routing::get};
use tempest_rust_sdk::api::{
    MemoryQuotaStore, PlanRateLimitPolicy, QuotaStore, RateLimitMiddleware, RateLimitOptions,
    RateLimitRule, key_by_ip, key_by_plan_principal, plan_by_header,
};

# #[tokio::main(flavor = "current_thread")]
# async fn main() {
let free = vec![
    RateLimitRule::new(60, 60.0, None, "").unwrap(),
    RateLimitRule::new(1000, 86_400.0, None, "day").unwrap(),
];
let pro = vec![RateLimitRule::new(10, 1.0, Some(50), "").unwrap()];
let policy = Arc::new(
    PlanRateLimitPolicy::new(
        vec![("free".to_owned(), free), ("pro".to_owned(), pro)],
        plan_by_header("x-plan"),
        "free",
    )
    .unwrap(),
);
let limiter = RateLimitMiddleware::new(RateLimitOptions {
    key_func: Some(key_by_plan_principal(Arc::clone(&policy), key_by_ip(Some("x-real-ip")))),
    policy: Some(policy),
    quota_store: Some(Arc::new(MemoryQuotaStore::new())),
    ..RateLimitOptions::default()
})
.unwrap();
let app: Router = Router::new().route("/items", get(|| async { "ok" })).layer(limiter);
# let _ = app;

let store = MemoryQuotaStore::new();
let bucket = [RateLimitRule::new(2, 1.0, Some(4), "").unwrap()];
let first = store.consume("ip:1.1.1.1", &bucket).await.unwrap();
assert_eq!((first.allowed, first.remaining, first.scope.as_str()), (true, 3, "2/1s+b4"));
# }
```

An accepted response carries `RateLimit-Reset` too (in policy mode the
reset is always known); the rule behind the headers is the tightest (fewest
remaining, then the longest reset), and on a refusal the one with the
longest wait. `store` and `policy` together is an error.

## The store and its failure

`MemoryRateLimitStore` keeps the windows in process memory: right for one
worker. With several replicas, use the `cache` feature's
`RedisRateLimitStore`: an atomic Lua script over a sorted set, on the Redis
server's clock (see [Cache and Redis stores](cache.md#the-redis-stores)).

A failing store answers `500`: a limiter that cannot count does not protect.
For the route where losing the request is worse (the endpoint receiving
error reports), wrap the store:

```rust
use std::sync::Arc;
use tempest_rust_sdk::api::{FailOpenRateLimitStore, MemoryRateLimitStore, RateLimitStore};

let shared: Arc<dyn RateLimitStore> = Arc::new(MemoryRateLimitStore::new());
let store: Arc<dyn RateLimitStore> = Arc::new(FailOpenRateLimitStore::new(shared));
# let _ = store;
```

Every failure is logged at `WARN` with the key, so "the limit is not being
enforced" stays visible.

## Testing with the clock in hand

`MemoryRateLimitStore::with_clock` and `InMemoryThrottleBackend::with_clock`
take a `Clock` (`Arc<dyn Fn() -> f64>`, seconds). The test moves time without
sleeping:

```rust
use std::sync::{Arc, Mutex};
use tempest_rust_sdk::Clock;
use tempest_rust_sdk::api::{MemoryRateLimitStore, RateLimitStore};

# #[tokio::main(flavor = "current_thread")]
# async fn main() {
let now: Arc<Mutex<f64>> = Arc::new(Mutex::new(0.0));
let reading: Arc<Mutex<f64>> = Arc::clone(&now);
let clock: Clock = Arc::new(move || *reading.lock().unwrap());
let store = MemoryRateLimitStore::with_clock(clock);

assert!(store.hit("ip:1.1.1.1", 1, 10.0).await.unwrap().allowed);
let refused = store.hit("ip:1.1.1.1", 1, 10.0).await.unwrap();
assert_eq!((refused.allowed, refused.retry_after), (false, 10));

*now.lock().unwrap() = 10.5;
assert!(store.hit("ip:1.1.1.1", 1, 10.0).await.unwrap().allowed);
# }
```

## Login attempts: `AttemptThrottle`

The rate limit counts every request. The throttle counts only what you tell
it to, by a key you choose, in a **fixed** window that starts at the first
failure.

```rust
use std::sync::Arc;
use tempest_rust_sdk::throttle::{
    AttemptThrottle, AttemptThrottleOptions, InMemoryThrottleBackend, login_throttle_key,
};
use tempest_rust_sdk::AppError;

async fn login(throttle: &AttemptThrottle, email: &str, password_ok: bool) -> Result<(), AppError> {
    let key: String = login_throttle_key(email);
    throttle.reserve(&key, Default::default()).await?;
    if !password_ok {
        return Err(AppError { status_code: 401, ..AppError::default() });
    }
    throttle.reset(&key).await?;
    Ok(())
}

# #[tokio::main(flavor = "current_thread")]
# async fn main() {
let throttle = AttemptThrottle::new(
    Arc::new(InMemoryThrottleBackend::new()),
    5,
    900,
    AttemptThrottleOptions::default(),
)
.unwrap();
for _ in 0..5 {
    assert_eq!(login(&throttle, "ana@x.com", false).await.unwrap_err().status_code, 401);
}
let refused: AppError = login(&throttle, "ana@x.com", false).await.unwrap_err();
assert_eq!(refused.status_code, 429);
assert_eq!(refused.headers, vec![("Retry-After".to_owned(), "900".to_owned())]);
# }
```

- `reserve` **counts before** verifying: the increment is the check, so at
  most `max_attempts` concurrent calls get through. A refusal counts too, and
  a key that keeps trying while blocked stays blocked until the window ends.
- `raise_if_blocked` only **reads**. Followed by a `hit` after a slow
  verification, it does not hold a concurrent burst; prefer `reserve`.
- `release` gives the slot back when the attempt was not a failure; `reset`
  clears the key after a success.
- `ThrottleRefusalOptions` changes the message and the refusal factory
  (`exception`), for a `429` with its own code (`LOGIN_THROTTLED`).
- `login_throttle_key` is `login:<sha256>` of the stripped, lowercased
  identifier: the backend never stores the e-mail.
- A failing backend lets requests through (`fail_open: true`, the default),
  so a cache outage does not lock everyone out. With `fail_open: false` the
  error comes back as `ThrottleError::Backend`, which becomes `500` with `?`.

The backend is the `ThrottleBackend` trait (`incr`, `expire`, `ttl`, `get`,
`delete` and, optionally, `decr`), with Redis' answers.
`InMemoryThrottleBackend` serves one process: with several workers the
budget becomes `max_attempts * workers`. With the `cache` feature, the
`AsyncRedisManager`'s `RedisClient` is a `ThrottleBackend`:
`AttemptThrottle::new(Arc::new(redis.client_proxy()), ...)`.

## Different from Python

| Where | Python | Rust |
| --- | --- | --- |
| Route limit | A dependency (`Depends`). | A `tower::Layer` for `route_layer`: an extractor cannot write headers on the accepted response. |
| Route returning its own `Response` | The dependency's `RateLimit-*` are lost. | The layer writes the headers on every response that is not an error envelope. |
| Malformed JSON on a limited route | FastAPI answers `422` before running the dependency: the request does not count. | The layer runs before the handler: the request counts, and the `422` has no `RateLimit-*`. |
| Key function | Sync or `async`, taking the `Request`. | Sync: `RateLimitKeyFn` reads the head; `RateLimitKeyFunc::Body` also gets the whole body. |
| Dependency `store` | The store or a factory called per request. | The store (`Arc<dyn RateLimitStore>`): the router is built with it ready. |
| `window_seconds` `NaN` | Accepted; the window never expires. | `RateLimitConfigError("window_seconds must be > 0")`. |
| Body with `NaN`, `Infinity` or a huge integer in `key_by_body_field` | `json.loads` accepts it and it becomes a key. | `serde_json` refuses `NaN`/`Infinity` (no key); an integer beyond `u64`/`i64` becomes an `f64`. |
| Clock | `time.monotonic` (the test patches the module). | An injectable `Clock` in `with_clock`. |

## Recap

- `RateLimitMiddleware` outside the routes, with `trusted_ip_header` behind
  a proxy.
- `key_by_*` swaps the IP for a user, tenant or verified API key.
- `make_rate_limit_dependency` + `route_layer` limits one route, even by a
  body field.
- `FailOpenRateLimitStore` when losing the request is worse than exceeding
  the limit.
- `AttemptThrottle::reserve` before checking the password; `reset` on
  success.
- `policy` + `quota_store` for token buckets and per-plan quotas.
