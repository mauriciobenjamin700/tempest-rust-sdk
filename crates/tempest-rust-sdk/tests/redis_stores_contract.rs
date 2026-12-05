//! Contract tests: the Redis stores write and read Redis as the Python
//! ones do, so both SDKs share one Redis.
//!
//! `tests/fixtures/cache.json` (sections `rate_limit`, `throttle`, `ban`,
//! `idempotency`, `fail_open`) is recorded by
//! `scripts/python_cache_fixtures.py` against a disposable Redis. These
//! tests replay each operation against the disposable Redis of `make test`
//! (D27) and compare the answers and the keys, values and TTLs left behind.

#![cfg(all(feature = "api", feature = "cache"))]

mod redis_support;

use std::fmt::Write;
use std::sync::{Arc, LazyLock};

use axum::body::Bytes;
use axum::response::{IntoResponse, Response};
use serde_json::{Value, json};
use tempest_rust_sdk::api::{
    BanStore, CachedResponse, IdempotencyStore, RateLimitResult, RateLimitStore, RedisBanStore,
    RedisBanStoreOptions, RedisIdempotencyStore, RedisIdempotencyStoreOptions, RedisRateLimitStore,
    RedisRateLimitStoreOptions,
};
use tempest_rust_sdk::cache::{AsyncRedisManager, redis};
use tempest_rust_sdk::throttle::{
    AttemptThrottle, AttemptThrottleOptions, ThrottleError, ThrottleRefusalOptions, ThrottleStatus,
};

use redis_support::{dump, flush, raw, raw_set, redis_url};

const FIXTURES: &str = include_str!("fixtures/cache.json");

static FIXTURE: LazyLock<Value> =
    LazyLock::new(|| serde_json::from_str(FIXTURES).expect("valid JSON"));

const RATE_LIMIT_DB: u8 = 2;
const THROTTLE_DB: u8 = 3;
const BAN_DB: u8 = 4;
const IDEMPOTENCY_DB: u8 = 5;
const UNCONNECTED_DB: u8 = 6;
const CLOSED_URL: &str = "redis://127.0.0.1:1/0";

async fn connected(db: u8) -> AsyncRedisManager {
    let redis: AsyncRedisManager = AsyncRedisManager::new(redis_url(db));
    redis.connect().await.expect("valid URL");
    redis
}

fn rate_limit_json(result: RateLimitResult) -> Value {
    json!({"allowed": result.allowed, "remaining": result.remaining, "retry_after": result.retry_after})
}

fn status_json(status: ThrottleStatus) -> Value {
    json!({
        "attempts": status.attempts,
        "blocked": status.blocked,
        "retry_after_seconds": status.retry_after_seconds,
    })
}

#[tokio::test]
async fn the_rate_limit_store_runs_the_python_script() {
    let fixture: &Value = &FIXTURE["rate_limit"];
    let scenarios: &Vec<Value> = fixture["scenarios"].as_array().expect("scenarios");
    assert_eq!(scenarios.len(), 2);
    for scenario in scenarios {
        flush(RATE_LIMIT_DB).await;
        let mut connection = raw(RATE_LIMIT_DB).await;
        redis::cmd("SCRIPT")
            .arg("FLUSH")
            .query_async::<()>(&mut connection)
            .await
            .expect("SCRIPT FLUSH");
        let redis: AsyncRedisManager = connected(RATE_LIMIT_DB).await;
        let mut options: RedisRateLimitStoreOptions = RedisRateLimitStoreOptions::default();
        if let Some(namespace) = scenario["namespace"].as_str() {
            namespace.clone_into(&mut options.namespace);
        }
        let store: RedisRateLimitStore = RedisRateLimitStore::new(redis.client_proxy(), options);
        let key: &str = scenario["key"].as_str().expect("key");
        let max_requests: u64 = scenario["max_requests"].as_u64().expect("max");
        let window: f64 = scenario["window_seconds"].as_f64().expect("window");
        let mut results: Vec<Value> = Vec::new();
        for _ in 0..scenario["results"].as_array().expect("results").len() {
            let result: RateLimitResult = store
                .hit(key, max_requests, window)
                .await
                .expect("the hit succeeds");
            results.push(rate_limit_json(result));
        }
        assert_eq!(Value::Array(results), scenario["results"], "{key}");
        assert_eq!(dump(RATE_LIMIT_DB).await, scenario["redis"], "{key}");
        let loaded: Vec<i64> = redis::cmd("SCRIPT")
            .arg("EXISTS")
            .arg(fixture["script_sha1"].as_str().expect("sha1"))
            .query_async(&mut connection)
            .await
            .expect("SCRIPT EXISTS");
        assert_eq!(
            loaded,
            vec![1],
            "the Rust store loaded Python's exact script"
        );
    }
}

fn refusal(error: ThrottleError) -> Value {
    let ThrottleError::Throttled(error) = error else {
        panic!("a backend error: {error}");
    };
    let response: Response = error.into_response();
    let retry_after: u64 = response.headers()["retry-after"]
        .to_str()
        .expect("ASCII")
        .parse()
        .expect("seconds");
    json!({"status": response.status().as_u16(), "retry_after_seconds": retry_after})
}

#[tokio::test]
async fn the_throttle_over_redis_writes_what_python_writes() {
    flush(THROTTLE_DB).await;
    let redis: AsyncRedisManager = connected(THROTTLE_DB).await;
    let default: AttemptThrottle = AttemptThrottle::new(
        Arc::new(redis.client_proxy()),
        3,
        60,
        AttemptThrottleOptions::default(),
    )
    .expect("valid");
    let login: AttemptThrottle = AttemptThrottle::new(
        Arc::new(redis.client_proxy()),
        2,
        900,
        AttemptThrottleOptions {
            namespace: "login".to_owned(),
            ..AttemptThrottleOptions::default()
        },
    )
    .expect("valid");
    let steps: &Vec<Value> = FIXTURE["throttle"].as_array().expect("throttle");
    assert_eq!(steps.len(), 17);
    for (index, step) in steps.iter().enumerate() {
        let throttle: &AttemptThrottle = if step["throttle"] == "login" {
            &login
        } else {
            &default
        };
        let key: &str = step["key"].as_str().expect("key");
        let answer: Result<Option<ThrottleStatus>, ThrottleError> =
            match step["op"].as_str().expect("op") {
                "status" => throttle.status(key).await.map(Some),
                "hit" => throttle.hit(key).await.map(Some),
                "reserve" => throttle
                    .reserve(key, ThrottleRefusalOptions::default())
                    .await
                    .map(Some),
                "raise_if_blocked" => throttle
                    .raise_if_blocked(key, ThrottleRefusalOptions::default())
                    .await
                    .map(Some),
                "release" => throttle.release(key).await.map(|()| None),
                _ => throttle.reset(key).await.map(|()| None),
            };
        match answer {
            Ok(status) => {
                assert_eq!(
                    status.map_or(Value::Null, status_json),
                    step["result"],
                    "step {index}"
                );
            }
            Err(error) => assert_eq!(refusal(error), step["refused"], "step {index}"),
        }
        assert_eq!(dump(THROTTLE_DB).await, step["redis"], "step {index}");
    }
}

#[tokio::test]
async fn the_ban_store_writes_what_python_writes() {
    flush(BAN_DB).await;
    let redis: AsyncRedisManager = connected(BAN_DB).await;
    let default: RedisBanStore =
        RedisBanStore::new(redis.client_proxy(), RedisBanStoreOptions::default());
    let custom: RedisBanStore = RedisBanStore::new(
        redis.client_proxy(),
        RedisBanStoreOptions {
            prefix: "ban:".to_owned(),
        },
    );
    let steps: &Vec<Value> = FIXTURE["ban"].as_array().expect("ban");
    assert_eq!(steps.len(), 6);
    for (index, step) in steps.iter().enumerate() {
        let store: &RedisBanStore = if step["store"] == "custom" {
            &custom
        } else {
            &default
        };
        let ip: &str = step["ip"].as_str().expect("ip");
        if step["op"] == "ban" {
            store
                .ban(
                    ip,
                    step["ttl_seconds"].as_u64().expect("ttl"),
                    step["reason"].as_str().expect("reason"),
                )
                .await
                .expect("the ban is written");
        } else {
            let banned: bool = store.is_banned(ip).await.expect("the read succeeds");
            assert_eq!(json!(banned), step["result"], "step {index}");
        }
        assert_eq!(dump(BAN_DB).await, step["redis"], "step {index}");
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().fold(String::new(), |mut text, byte| {
        let _ = write!(text, "{byte:02x}");
        text
    })
}

fn unhex(text: &str) -> Vec<u8> {
    (0..text.len())
        .step_by(2)
        .map(|start| u8::from_str_radix(&text[start..start + 2], 16).expect("hex"))
        .collect()
}

fn describe(response: Option<CachedResponse>) -> Value {
    response.map_or(Value::Null, |response| {
        json!({
            "status_code": response.status_code,
            "headers": response.headers.iter().map(|(name, value)| json!([name, value])).collect::<Vec<_>>(),
            "body_hex": hex(&response.body),
            "fingerprint": response.fingerprint,
        })
    })
}

fn cached_response(data: &Value) -> CachedResponse {
    CachedResponse {
        status_code: u16::try_from(data["status_code"].as_u64().expect("status")).expect("u16"),
        headers: data["headers"]
            .as_array()
            .expect("headers")
            .iter()
            .map(|pair| {
                (
                    pair[0].as_str().expect("name").to_owned(),
                    pair[1].as_str().expect("value").to_owned(),
                )
            })
            .collect(),
        body: Bytes::from(unhex(data["body_hex"].as_str().expect("body"))),
        fingerprint: data["fingerprint"]
            .as_str()
            .expect("fingerprint")
            .to_owned(),
    }
}

#[tokio::test]
async fn the_idempotency_store_writes_and_reads_the_python_entry() {
    flush(IDEMPOTENCY_DB).await;
    let redis: AsyncRedisManager = connected(IDEMPOTENCY_DB).await;
    let default: RedisIdempotencyStore = RedisIdempotencyStore::new(
        redis.client_proxy(),
        RedisIdempotencyStoreOptions::default(),
    );
    let custom: RedisIdempotencyStore = RedisIdempotencyStore::new(
        redis.client_proxy(),
        RedisIdempotencyStoreOptions {
            prefix: "idem2:".to_owned(),
        },
    );
    let steps: &Vec<Value> = FIXTURE["idempotency"].as_array().expect("idempotency");
    assert_eq!(steps.len(), 15);
    for (index, step) in steps.iter().enumerate() {
        let store: &RedisIdempotencyStore = if step["store"] == "custom" {
            &custom
        } else {
            &default
        };
        let key: &str = step["key"].as_str().expect("key");
        match step["op"].as_str().expect("op") {
            "set" => store
                .set(
                    key,
                    cached_response(&step["response"]),
                    step["ttl_seconds"].as_u64().expect("ttl"),
                )
                .await
                .expect("the entry is written"),
            "raw_set" => raw_set(IDEMPOTENCY_DB, key, step["value"].as_str().expect("value")).await,
            _ => match store.get(key).await {
                Ok(found) => assert_eq!(describe(found), step["result"], "step {index}"),
                Err(error) => {
                    assert_eq!(step["error"], true, "step {index}: {error:?}");
                    assert_eq!(error.status().as_u16(), 500, "step {index}");
                }
            },
        }
        assert_eq!(dump(IDEMPOTENCY_DB).await, step["redis"], "step {index}");
    }
}

#[tokio::test]
async fn an_unreachable_redis_fails_open_as_in_python() {
    let closed: AsyncRedisManager = AsyncRedisManager::new(CLOSED_URL);
    closed.connect().await.expect("valid URL");
    let unconnected: AsyncRedisManager = AsyncRedisManager::new(redis_url(UNCONNECTED_DB));
    let steps: &Vec<Value> = FIXTURE["fail_open"].as_array().expect("fail_open");
    assert_eq!(steps.len(), 10);
    for step in steps {
        let manager: &AsyncRedisManager = if step["target"] == "closed" {
            &closed
        } else {
            &unconnected
        };
        let fail_open: bool = step["fail_open"].as_bool().unwrap_or(true);
        let answer: Result<Value, String> = match step["store"].as_str().expect("store") {
            "rate_limit" => RedisRateLimitStore::new(
                manager.client_proxy(),
                RedisRateLimitStoreOptions {
                    fail_open,
                    ..RedisRateLimitStoreOptions::default()
                },
            )
            .hit("k", 5, 60.0)
            .await
            .map(rate_limit_json)
            .map_err(|error| error.to_string()),
            "throttle" => AttemptThrottle::new(
                Arc::new(manager.client_proxy()),
                3,
                60,
                AttemptThrottleOptions {
                    fail_open,
                    ..AttemptThrottleOptions::default()
                },
            )
            .expect("valid")
            .hit("k")
            .await
            .map(status_json)
            .map_err(|error| error.to_string()),
            _ => Ok(json!(manager.health_check().await)),
        };
        match answer {
            Ok(result) => assert_eq!(result, step["result"], "{step}"),
            Err(error) => assert_eq!(step["error"], true, "{step}: {error}"),
        }
    }
}
