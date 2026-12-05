//! Contract tests: `cached` and `CacheInvalidator` write and read Redis as
//! the Python ones do.
//!
//! `tests/fixtures/cache.json` is recorded by
//! `scripts/python_cache_fixtures.py` against a disposable Redis: the
//! default key of a set of arguments, then scenarios of calls and
//! invalidations with each answer and the Redis contents after it. These
//! tests replay the scenarios against the disposable Redis of `make test`
//! (D27) and compare answers, keys, values and TTLs.

#![cfg(feature = "cache")]

mod redis_support;

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock};

use serde_json::{Map, Value, json};
use tempest_rust_sdk::AppError;
use tempest_rust_sdk::cache::{
    AsyncRedisManager, CacheArgs, CacheError, CacheInvalidator, CacheInvalidatorOptions, Cached,
    CachedOptions, TagSpec, cached, default_key_builder, namespace_registry_key, tag_registry_key,
};

use redis_support::{dump, flush, raw_set, redis_url};

const FIXTURES: &str = include_str!("fixtures/cache.json");

static FIXTURE: LazyLock<Value> =
    LazyLock::new(|| serde_json::from_str(FIXTURES).expect("valid JSON"));

const CACHED_DB: u8 = 1;

fn object(value: &Value) -> Map<String, Value> {
    value.as_object().cloned().unwrap_or_default()
}

fn args_of(step: &Value) -> CacheArgs {
    CacheArgs {
        args: step["args"].as_array().cloned().unwrap_or_default(),
        kwargs: object(&step["kwargs"]),
    }
}

#[test]
fn the_default_key_is_the_python_one() {
    let cases: &Vec<Value> = FIXTURE["keys"].as_array().expect("keys");
    assert_eq!(cases.len(), 8);
    for case in cases {
        let name: &str = case["name"].as_str().expect("name");
        assert_eq!(
            default_key_builder(name, &args_of(case)),
            case["key"].as_str().expect("key"),
            "{case}"
        );
    }
}

#[test]
fn registry_keys_follow_the_python_infixes() {
    assert_eq!(
        namespace_registry_key("users:", "profiles"),
        "users:__ns__:profiles"
    );
    assert_eq!(
        tag_registry_key("users:", "user:42"),
        "users:__tag__:user:42"
    );
}

fn options_of(options: &Value) -> CachedOptions {
    let tags: TagSpec = match &options["tags"] {
        Value::Array(tags) => TagSpec::Static(
            tags.iter()
                .map(|tag| tag.as_str().expect("tag").to_owned())
                .collect(),
        ),
        Value::Object(spec) => {
            let prefix: String = spec["per_call"].as_str().expect("prefix").to_owned();
            TagSpec::PerCall(Arc::new(move |args: &CacheArgs| {
                vec![
                    format!("{prefix}{}", args.kwargs["user_id"]),
                    "all".to_owned(),
                ]
            }))
        }
        _ => TagSpec::None,
    };
    let skip_user_id: Option<Value> = options.get("skip_user_id").cloned();
    CachedOptions {
        ttl: options["ttl"].as_u64().expect("ttl"),
        key_prefix: options["key_prefix"].as_str().expect("prefix").to_owned(),
        namespace: options["namespace"].as_str().map(str::to_owned),
        tags,
        skip_cache: skip_user_id.map(|skip| {
            Arc::new(move |args: &CacheArgs| args.kwargs.get("user_id") == Some(&skip))
                as tempest_rust_sdk::cache::SkipCache
        }),
        key_builder: options["key_builder"].as_bool().unwrap_or(false).then(|| {
            Arc::new(|name: &str, args: &CacheArgs| format!("{name}/{}", args.kwargs["user_id"]))
                as tempest_rust_sdk::cache::KeyBuilder
        }),
    }
}

async fn run_call(cache: &Cached, calls: &AtomicU64, step: &Value) -> Value {
    let args: CacheArgs = args_of(step);
    let func: &str = step["func"].as_str().expect("func");
    let result: Result<Value, AppError> = if func == "get_profile" {
        let user_id: Value = args.kwargs["user_id"].clone();
        cache
            .call(func, &args, || async move {
                let n: u64 = calls.fetch_add(1, Ordering::SeqCst) + 1;
                Ok(json!({"id": user_id, "name": "Zoë", "calls": n}))
            })
            .await
    } else {
        let code: Value = args.args[0].clone();
        let lang: Value = args.kwargs.get("lang").cloned().unwrap_or(json!("pt"));
        cache
            .call(func, &args, || async move {
                let n: u64 = calls.fetch_add(1, Ordering::SeqCst) + 1;
                Ok(json!({"code": code, "lang": lang, "calls": n}))
            })
            .await
    };
    result.expect("the call succeeds")
}

async fn run_invalidation(invalidator: &CacheInvalidator, step: &Value) -> u64 {
    let names: Vec<&str> = step["names"]
        .as_array()
        .or_else(|| step["keys"].as_array())
        .map(|names| {
            names
                .iter()
                .map(|name| name.as_str().expect("name"))
                .collect()
        })
        .unwrap_or_default();
    let deleted: Result<u64, CacheError> = match step["op"].as_str().expect("op") {
        "invalidate_namespace" => {
            invalidator
                .invalidate_namespace(step["name"].as_str().expect("name"))
                .await
        }
        "invalidate_tag" => {
            invalidator
                .invalidate_tag(step["name"].as_str().expect("name"))
                .await
        }
        "invalidate_tags" => invalidator.invalidate_tags(&names).await,
        _ => invalidator.invalidate_keys(&names).await,
    };
    deleted.expect("the invalidation succeeds")
}

#[tokio::test]
async fn cached_scenarios_write_what_python_writes() {
    let scenarios: &Vec<Value> = FIXTURE["cached"].as_array().expect("cached");
    assert_eq!(scenarios.len(), 6);
    for scenario in scenarios {
        let name: &str = scenario["name"].as_str().expect("name");
        flush(CACHED_DB).await;
        let redis: AsyncRedisManager = AsyncRedisManager::new(redis_url(CACHED_DB));
        redis.connect().await.expect("valid URL");
        let options: CachedOptions = options_of(&scenario["options"]);
        let invalidator: CacheInvalidator = CacheInvalidator::new(
            &redis,
            CacheInvalidatorOptions {
                key_prefix: options.key_prefix.clone(),
            },
        );
        let cache: Cached = cached(&redis, options);
        let calls: AtomicU64 = AtomicU64::new(0);
        for (index, step) in scenario["operations"]
            .as_array()
            .expect("operations")
            .iter()
            .enumerate()
        {
            let context: String = format!("{name} step {index}: {}", step["op"]);
            match step["op"].as_str().expect("op") {
                "call" => {
                    let result: Value = run_call(&cache, &calls, step).await;
                    assert_eq!(result, step["result"], "{context}");
                }
                "raw_set" => {
                    raw_set(
                        CACHED_DB,
                        step["key"].as_str().expect("key"),
                        step["value"].as_str().expect("value"),
                    )
                    .await;
                }
                _ => {
                    let deleted: u64 = run_invalidation(&invalidator, step).await;
                    assert_eq!(json!(deleted), step["deleted"], "{context}");
                }
            }
            assert_eq!(dump(CACHED_DB).await, step["redis"], "{context}");
        }
    }
}

#[tokio::test]
async fn an_error_from_the_function_is_returned_and_not_stored() {
    const DB: u8 = 7;
    flush(DB).await;
    let redis: AsyncRedisManager = AsyncRedisManager::new(redis_url(DB));
    redis.connect().await.expect("valid URL");
    let cache: Cached = cached(
        &redis,
        CachedOptions {
            namespace: Some("n".to_owned()),
            ..CachedOptions::default()
        },
    );
    let result: Result<Value, AppError> = cache
        .call("boom", &CacheArgs::new(), || async {
            Err(AppError::default())
        })
        .await;
    assert_eq!(result.expect_err("the error").status().as_u16(), 500);
    assert_eq!(dump(DB).await, json!([]));
}

#[tokio::test]
async fn a_call_before_connect_is_a_500() {
    let redis: AsyncRedisManager = AsyncRedisManager::new("redis://127.0.0.1:1/0");
    let cache: Cached = cached(&redis, CachedOptions::default());
    let result: Result<Value, AppError> = cache
        .call("f", &CacheArgs::new(), || async { Ok(json!(1)) })
        .await;
    assert_eq!(result.expect_err("not connected").status().as_u16(), 500);
    assert_eq!(
        redis.client().expect_err("not connected").to_string(),
        "AsyncRedisManager.connect() must be called before accessing the client."
    );
    assert!(!redis.health_check().await);
}

#[tokio::test]
async fn disconnect_drops_the_client_and_connect_builds_a_new_one() {
    let redis: AsyncRedisManager = AsyncRedisManager::new(redis_url(8));
    let proxy = redis.client_proxy();
    redis.connect().await.expect("valid URL");
    redis.connect().await.expect("a second connect is a no-op");
    assert!(redis.health_check().await);
    redis.disconnect();
    assert!(matches!(proxy.connection(), Err(CacheError::NotConnected)));
    redis.connect().await.expect("valid URL");
    assert!(proxy.connection().is_ok());
    assert!(redis.health_check().await);
    assert!(matches!(
        AsyncRedisManager::new("http://nope").connect().await,
        Err(CacheError::Redis(_))
    ));
    assert!(matches!(
        AsyncRedisManager::new("rediss://127.0.0.1:6380/0")
            .connect()
            .await,
        Err(CacheError::Redis(_))
    ));
}
