//! The Redis generation cache against a real server: the key, the value and
//! the expiry Python writes (`SET <namespace><key> <value> [EX <ttl>]`).
#![cfg(feature = "cache")]

mod redis_support;

use redis_support::{flush, raw, redis_url};
use tempest_rust_sdk::cache::{AsyncRedisManager, redis};
use tempest_rust_sdk::genai::{
    GenAiError, GenerationCache, RedisGenerationCache, RedisGenerationCacheOptions,
};

const DATABASE: u8 = 14;

#[tokio::test]
async fn completions_are_shared_with_python() {
    flush(DATABASE).await;
    let manager: AsyncRedisManager = AsyncRedisManager::new(redis_url(DATABASE));
    manager.connect().await.expect("connects");
    let kept: RedisGenerationCache = RedisGenerationCache::new(
        manager.client_proxy(),
        RedisGenerationCacheOptions::default(),
    );
    let expiring: RedisGenerationCache = RedisGenerationCache::new(
        manager.client_proxy(),
        RedisGenerationCacheOptions {
            namespace: "x:".to_owned(),
            ttl_seconds: Some(60),
        },
    );
    assert_eq!(kept.get("k").await.expect("get"), None);
    kept.set("k", "olá").await.expect("set");
    expiring.set("k", "b").await.expect("set");
    assert_eq!(kept.get("k").await.expect("get"), Some("olá".to_owned()));
    assert_eq!(expiring.get("k").await.expect("get"), Some("b".to_owned()));
    let mut connection = raw(DATABASE).await;
    let expiries: (i64, i64) = redis::pipe()
        .ttl("genai:gen:k")
        .ttl("x:k")
        .query_async(&mut connection)
        .await
        .expect("TTL");
    assert_eq!(expiries, (-1, 60));
    flush(DATABASE).await;
}

#[tokio::test]
async fn an_unreachable_server_is_an_error() {
    let manager: AsyncRedisManager = AsyncRedisManager::new("redis://127.0.0.1:1/0");
    let cache: RedisGenerationCache = RedisGenerationCache::new(
        manager.client_proxy(),
        RedisGenerationCacheOptions::default(),
    );
    assert!(matches!(cache.get("k").await, Err(GenAiError::Failed(_))));
}
