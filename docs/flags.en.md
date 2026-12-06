# Feature flags

A feature flag turns a piece of the system on and off without a deploy: the
new checkout only once it is ready, a kill switch for the old route. The
`tempest_rust_sdk::flags` module ports `tempest_fastapi_sdk.flags`: a service
(`FeatureFlags`) over a pluggable backend, and a route guard
(`make_flag_dependency`).

```toml
[dependencies]
tempest-rust-sdk = { version = "0.0.0", features = ["api", "cache"] }
```

The core (the memory, environment and layered backends, and the service)
needs no feature, as in Python, where `flags` is not an extra. The Redis
backend needs `cache`; the route guard needs `api`.

!!! info "A flag is one boolean per name"
    As in Python, there is no percentage rollout and no per-user or
    per-attribute rule: a flag is on or off for everyone. For a gradual
    rollout, turn the flag on and decide the rest in your own code.

## The service

`FeatureFlags::new` takes the backend and the options. `is_enabled` answers
the stored value or, when the backend has no entry for the flag, the
default:

```rust
use std::sync::Arc;
use tempest_rust_sdk::flags::{
    FeatureFlags, FeatureFlagsOptions, IsEnabledOptions, MemoryFeatureFlagBackend,
};

# tokio::runtime::Builder::new_current_thread().build().unwrap().block_on(async {
let flags: FeatureFlags = FeatureFlags::new(
    Arc::new(MemoryFeatureFlagBackend::default()),
    FeatureFlagsOptions::default(),
);

assert!(!flags.is_enabled("new_checkout", IsEnabledOptions::default()).await.unwrap());
assert!(flags
    .is_enabled("new_checkout", IsEnabledOptions { default: Some(true) })
    .await
    .unwrap());

flags.enable("new_checkout").await.unwrap();
assert!(flags.is_enabled("new_checkout", IsEnabledOptions::default()).await.unwrap());

flags.set("new_checkout", false).await.unwrap();
assert_eq!(flags.all().await.unwrap().get("new_checkout"), Some(&false));
# });
```

| Python | Rust |
| --- | --- |
| `FeatureFlags(backend, default=False)` | `FeatureFlags::new(Arc<dyn FeatureFlagBackend>, FeatureFlagsOptions { default })` |
| `await flags.is_enabled(name, default=None)` | `flags.is_enabled(name, IsEnabledOptions { default }).await?` |
| `enable` / `disable` / `set` / `all` | the same names, `async`, returning `Result` |

`FeatureFlags` is cheap to clone: clones share the backend. Every method
returns `Result<_, FeatureFlagError>`, and `?` in a handler turns the error
into a logged `500`, as Python's unhandled exception.

## The backends

Every backend implements the `FeatureFlagBackend` trait (`get`, `set`,
`all`), Python's `Protocol`. The methods return boxed futures, so a backend
lives behind `Arc<dyn FeatureFlagBackend>` and layers compose at runtime.

### In memory

`MemoryFeatureFlagBackend` keeps the flags in the process: good for tests
and a single worker.

```rust
use tempest_rust_sdk::flags::{FeatureFlagBackend, MemoryFeatureFlagBackend};

# tokio::runtime::Builder::new_current_thread().build().unwrap().block_on(async {
let backend: MemoryFeatureFlagBackend = MemoryFeatureFlagBackend::new([("beta", true)]);
assert_eq!(backend.get("beta").await.unwrap(), Some(true));
assert_eq!(backend.get("other").await.unwrap(), None);
# });
```

### Environment variables

`EnvFeatureFlagBackend` reads the flag `new_checkout` from the variable
`FEATURE_NEW_CHECKOUT`: the prefix plus the name upper-cased with
`str.upper()`'s Unicode rules (`straße` reads `FEATURE_STRASSE`). It is
read-only: `set` answers `FeatureFlagError::ReadOnly("EnvFeatureFlagBackend
is read-only")`, Python's `NotImplementedError`.

```rust
use std::collections::HashMap;
use tempest_rust_sdk::flags::{
    EnvFeatureFlagBackend, EnvFeatureFlagBackendOptions, FeatureFlagBackend, FeatureFlagError,
};

# tokio::runtime::Builder::new_current_thread().build().unwrap().block_on(async {
let backend: EnvFeatureFlagBackend = EnvFeatureFlagBackend::new(EnvFeatureFlagBackendOptions {
    environ: Some(HashMap::from([
        ("FEATURE_NEW_CHECKOUT".to_owned(), "true".to_owned()),
        ("FEATURE_DARK_MODE".to_owned(), " 0 ".to_owned()),
    ])),
    ..EnvFeatureFlagBackendOptions::default()
});
assert_eq!(backend.get("new_checkout").await.unwrap(), Some(true));
assert_eq!(backend.get("dark_mode").await.unwrap(), Some(false));
assert!(matches!(backend.set("beta", true).await, Err(FeatureFlagError::ReadOnly(_))));
# });
```

With `environ: None` (the default) the backend reads the process
environment on every call, as `os.environ`. `all` returns every variable
that starts with the prefix, with the rest of the name lower-cased.

Text becomes a boolean through `coerce_flag`: `"1"`, `"true"`, `"yes"`,
`"on"`, `"t"` and `"y"`, case-insensitive and without the surrounding
whitespace (Python's `str.strip()` whitespace, which includes
`\x1c`..`\x1f` and the Unicode spaces). Any other text is `false`.

### Redis

`RedisFeatureFlagBackend` (feature `cache`) keeps every flag in one hash. An
`enable` shows up at once on every replica, Rust or Python, without a
deploy:

```rust
use tempest_rust_sdk::cache::AsyncRedisManager;
use tempest_rust_sdk::flags::{
    FeatureFlags, FeatureFlagsOptions, RedisFeatureFlagBackend, RedisFeatureFlagBackendOptions,
};
use std::sync::Arc;

# async fn run() {
let redis: AsyncRedisManager = AsyncRedisManager::new("redis://127.0.0.1:6379/0");
redis.connect().await.unwrap();
let flags: FeatureFlags = FeatureFlags::new(
    Arc::new(RedisFeatureFlagBackend::new(
        redis.client_proxy(),
        RedisFeatureFlagBackendOptions::default(),
    )),
    FeatureFlagsOptions::default(),
);
flags.enable("new_checkout").await.unwrap();
# }
```

| Key | Type | Value | TTL |
| --- | --- | --- | --- |
| `feature_flags` (`key`) | hash, one field per flag | `"1"` or `"0"`; a field written by hand goes through `coerce_flag` | none |

That is what Python writes, field by field: the contract test runs the same
operations in both SDKs against a real Redis and compares the hash left
behind.

### Layered

`CompositeFeatureFlagBackend` stacks backends; the first value that is not
`None` wins. The classic setup is Redis over the environment: the runtime
override beats the static default.

```rust
use std::collections::HashMap;
use std::sync::Arc;
use tempest_rust_sdk::flags::{
    CompositeFeatureFlagBackend, EnvFeatureFlagBackend, EnvFeatureFlagBackendOptions,
    FeatureFlagBackend, MemoryFeatureFlagBackend,
};

# tokio::runtime::Builder::new_current_thread().build().unwrap().block_on(async {
let env: EnvFeatureFlagBackend = EnvFeatureFlagBackend::new(EnvFeatureFlagBackendOptions {
    environ: Some(HashMap::from([("FEATURE_BETA".to_owned(), "1".to_owned())])),
    ..EnvFeatureFlagBackendOptions::default()
});
let layered: CompositeFeatureFlagBackend = CompositeFeatureFlagBackend::new([
    Arc::new(MemoryFeatureFlagBackend::default()) as Arc<dyn FeatureFlagBackend>,
    Arc::new(env),
]);

assert_eq!(layered.get("beta").await.unwrap(), Some(true));
layered.set("beta", false).await.unwrap();
assert_eq!(layered.get("beta").await.unwrap(), Some(false));
# });
```

- `set` writes to the first backend that accepts writes, skipping those that
  answer `ReadOnly`. None did: `ReadOnly("no writable backend in the
  composite")`. Any other error stops the walk and comes back as is.
- `all` merges the layers, the top one winning.

## Guarding a route

`make_flag_dependency(flags, name, options)` returns a `FlagDependency`, a
`tower::Layer`. It goes on a route or a whole router with
`.route_layer(...)`, the place of FastAPI's `dependencies=[Depends(...)]`:

```rust
use std::sync::Arc;
use axum::{Router, routing::get};
use tempest_rust_sdk::api::{ExceptionHandlerOptions, register_exception_handlers};
use tempest_rust_sdk::flags::{
    FeatureFlags, FeatureFlagsOptions, FlagDependencyOptions, MemoryFeatureFlagBackend,
    make_flag_dependency,
};

let flags: FeatureFlags = FeatureFlags::new(
    Arc::new(MemoryFeatureFlagBackend::new([("legacy_export", true)])),
    FeatureFlagsOptions::default(),
);

let checkout: Router = Router::new()
    .route("/", get(|| async { "checkout v2" }))
    .route_layer(make_flag_dependency(
        flags.clone(),
        "new_checkout",
        FlagDependencyOptions::default(),
    ));

let export: Router = Router::new().route(
    "/export",
    get(|| async { "csv" }).route_layer(make_flag_dependency(
        flags,
        "legacy_export",
        FlagDependencyOptions {
            enabled: false,
            status_code: 403,
            detail: "The legacy export was retired".to_owned(),
            code: "EXPORT_RETIRED".to_owned(),
        },
    )),
);

let app: Router = register_exception_handlers(
    Router::new().nest("/checkout", checkout).merge(export),
    ExceptionHandlerOptions::default(),
);
# let _ = app;
```

While the flag's state differs from `enabled`, the route answers the SDK
error envelope without calling the handler:

```json
{"detail":"Feature not available","code":"FEATURE_DISABLED","details":{}}
```

| Option | Default | What it does |
| --- | --- | --- |
| `enabled` | `true` | the state that opens the route; `false` makes a kill switch |
| `status_code` | `404` | the refusal; `404` hides the feature, `403` says it exists |
| `detail` | `"Feature not available"` | the envelope's `detail`; empty becomes `"Internal server error"`, as in Python |
| `code` | `"FEATURE_DISABLED"` | the envelope's `code` |

The flag is read on every request: an `enable` applies to the next one. A
failing backend answers `500` and logs the cause. To check outside the
router, `FlagDependency::check()` runs the same rule and returns
`Result<(), AppError>`.

## Different from Python

| Where | Python | Rust |
| --- | --- | --- |
| `make_flag_dependency` | A FastAPI dependency. | A `tower::Layer` (`FlagDependency`), with `.route_layer(...)` (D32). |
| Malformed JSON on a guarded route | FastAPI reads the body before the dependency: `422`, and the disabled route gives itself away. | The guard runs before the handler: `404`, as every other request. |
| Order of `all()` | The `dict`'s (insertion, or the environment's / the hash's). | `BTreeMap`: alphabetical. Same content. |
| Backend error | `NotImplementedError` for read-only; any other exception. | `FeatureFlagError::ReadOnly(message)` and `FeatureFlagError::Backend(error)`. |
| Environment variable whose name is not UTF-8 | In `all()`, surrogate-escaped. | Left out of `all()`; a value that is not UTF-8 is `false`, as in Python. |

## Recap

- `FeatureFlags::new(backend, FeatureFlagsOptions)` reads and toggles flags;
  `is_enabled` falls back to the default when the flag does not exist.
- Memory for tests, environment for a static default, Redis for runtime
  toggles, `CompositeFeatureFlagBackend` to stack them.
- Redis holds one `feature_flags` hash of `"1"`/`"0"`, without TTL, as
  Python does.
- `make_flag_dependency(...)` + `.route_layer(...)` guards a route; `404` and
  `FEATURE_DISABLED` by default.
