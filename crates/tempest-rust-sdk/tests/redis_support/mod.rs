//! The disposable Redis the cache contract tests run against (D27), and the
//! dump of its contents in the shape `scripts/python_cache_fixtures.py`
//! records.
#![allow(dead_code)]

use serde_json::{Map, Value, json};
use tempest_rust_sdk::cache::redis;

/// The URL of database `db` on the disposable Redis.
///
/// Panics without `TEMPEST_TEST_REDIS_URL`: a test that needs Redis fails
/// instead of skipping. `make test` starts the container and sets it.
pub fn redis_url(db: u8) -> String {
    let base: String = std::env::var("TEMPEST_TEST_REDIS_URL").expect(
        "TEMPEST_TEST_REDIS_URL must point at a disposable Redis: run the tests with `make test`",
    );
    format!("{base}/{db}")
}

/// A raw connection to database `db`.
pub async fn raw(db: u8) -> redis::aio::MultiplexedConnection {
    redis::Client::open(redis_url(db))
        .expect("valid URL")
        .get_multiplexed_async_connection()
        .await
        .expect("Redis is up")
}

/// Empty database `db`.
pub async fn flush(db: u8) {
    let mut connection = raw(db).await;
    redis::cmd("FLUSHDB")
        .query_async::<()>(&mut connection)
        .await
        .expect("FLUSHDB");
}

/// Write `value` at `key` by hand, without TTL.
pub async fn raw_set(db: u8, key: &str, value: &str) {
    let mut connection = raw(db).await;
    redis::cmd("SET")
        .arg(key)
        .arg(value)
        .query_async::<()>(&mut connection)
        .await
        .expect("SET");
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8(bytes.to_vec()).expect("UTF-8 in the test data")
}

/// Every key of database `db`, sorted, with its type, `TTL` and value (a
/// set's sorted members, a hash's fields in field order).
pub async fn dump(db: u8) -> Value {
    let mut connection = raw(db).await;
    let mut keys: Vec<Vec<u8>> = redis::cmd("KEYS")
        .arg("*")
        .query_async(&mut connection)
        .await
        .expect("KEYS");
    keys.sort();
    let mut entries: Vec<Value> = Vec::new();
    for key in keys {
        let kind: String = redis::cmd("TYPE")
            .arg(&key)
            .query_async(&mut connection)
            .await
            .expect("TYPE");
        let ttl: i64 = redis::cmd("TTL")
            .arg(&key)
            .query_async(&mut connection)
            .await
            .expect("TTL");
        let mut entry: Map<String, Value> = Map::new();
        entry.insert("key".to_owned(), text(&key).into());
        entry.insert("type".to_owned(), kind.clone().into());
        entry.insert("ttl".to_owned(), ttl.into());
        match kind.as_str() {
            "string" => {
                let value: Vec<u8> = redis::cmd("GET")
                    .arg(&key)
                    .query_async(&mut connection)
                    .await
                    .expect("GET");
                entry.insert("value".to_owned(), text(&value).into());
            }
            "set" => {
                let mut members: Vec<String> = redis::cmd("SMEMBERS")
                    .arg(&key)
                    .query_async(&mut connection)
                    .await
                    .expect("SMEMBERS");
                members.sort();
                entry.insert("members".to_owned(), json!(members));
            }
            "hash" => {
                let mut fields: Vec<(Vec<u8>, Vec<u8>)> = redis::cmd("HGETALL")
                    .arg(&key)
                    .query_async(&mut connection)
                    .await
                    .expect("HGETALL");
                fields.sort();
                let mut map: Map<String, Value> = Map::new();
                for (field, value) in fields {
                    map.insert(text(&field), text(&value).into());
                }
                entry.insert("fields".to_owned(), Value::Object(map));
            }
            "zset" => {
                let members: Vec<String> = redis::cmd("ZRANGE")
                    .arg(&key)
                    .arg(0)
                    .arg(-1)
                    .query_async(&mut connection)
                    .await
                    .expect("ZRANGE");
                entry.insert("card".to_owned(), members.len().into());
                entry.insert(
                    "members_hex32".to_owned(),
                    members
                        .iter()
                        .all(|member| {
                            member.len() == 32
                                && member.bytes().all(|byte| {
                                    byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)
                                })
                        })
                        .into(),
                );
            }
            _ => {}
        }
        entries.push(Value::Object(entry));
    }
    Value::Array(entries)
}
