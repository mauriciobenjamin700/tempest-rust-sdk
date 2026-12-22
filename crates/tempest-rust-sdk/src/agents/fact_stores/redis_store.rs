//! Facts in Redis.

use std::collections::BTreeMap;

use serde_json::{Value, json};

use super::super::memory::{Fact, FactFuture, FactStore, FactStoreError};
use crate::cache::RedisClient;
use crate::core::unix_time;
use crate::python::{dumps_ascii, quote};

/// The key prefix Python's `RedisFactStore` defaults to.
pub const DEFAULT_FACT_PREFIX: &str = "agent:facts";

/// What the segment of a subject starts with when it is escaped.
const ESCAPED: &str = "~:s:";

/// A [`FactStore`] over Redis: one hash per subject, with the keys and the
/// values of the Python one.
#[derive(Debug, Clone)]
pub struct RedisFactStore {
    redis: RedisClient,
    prefix: String,
}

impl RedisFactStore {
    /// A store over `redis`, its keys under `prefix`
    /// ([`DEFAULT_FACT_PREFIX`] in Python). Pass
    /// [`AsyncRedisManager::client_proxy`](crate::cache::AsyncRedisManager::client_proxy).
    #[must_use]
    pub fn new(redis: RedisClient, prefix: &str) -> Self {
        Self {
            redis,
            prefix: prefix.to_owned(),
        }
    }

    /// The hash of `subject`: one key per subject, `None` included.
    fn key(&self, subject: Option<&str>) -> String {
        let prefix: &str = &self.prefix;
        match subject {
            None => format!("{prefix}:_"),
            Some(subject)
                if subject.is_empty() || subject == "_" || subject.starts_with(ESCAPED) =>
            {
                format!("{prefix}:{ESCAPED}{}", quote(subject, b""))
            }
            Some(subject) => format!("{prefix}:{subject}"),
        }
    }
}

fn decoded(key: &str, stored: &str, subject: Option<&str>) -> Result<Fact, FactStoreError> {
    let payload: Value = serde_json::from_str(stored).map_err(FactStoreError::new)?;
    let value: &str = payload["value"]
        .as_str()
        .ok_or_else(|| FactStoreError::new("the stored fact has no value"))?;
    let updated_at: f64 = payload["updated_at"].as_f64().unwrap_or_default();
    Ok(Fact::new(key, value, subject, updated_at))
}

impl FactStore for RedisFactStore {
    fn get<'a>(&'a self, key: &'a str, subject: Option<&'a str>) -> FactFuture<'a, Option<Fact>> {
        Box::pin(async move {
            let stored: Option<String> = self
                .redis
                .query(redis::cmd("HGET").arg(self.key(subject)).arg(key))
                .await
                .map_err(FactStoreError::new)?;
            stored
                .map(|stored| decoded(key, &stored, subject))
                .transpose()
        })
    }

    fn put<'a>(
        &'a self,
        key: &'a str,
        value: &'a str,
        subject: Option<&'a str>,
    ) -> FactFuture<'a, Fact> {
        Box::pin(async move {
            let now: f64 = unix_time();
            let payload: String = dumps_ascii(&json!({"value": value, "updated_at": now}), false);
            self.redis
                .query::<i64>(
                    redis::cmd("HSET")
                        .arg(self.key(subject))
                        .arg(key)
                        .arg(payload),
                )
                .await
                .map_err(FactStoreError::new)?;
            Ok(Fact::new(key, value, subject, now))
        })
    }

    fn forget<'a>(&'a self, key: &'a str, subject: Option<&'a str>) -> FactFuture<'a, bool> {
        Box::pin(async move {
            let removed: i64 = self
                .redis
                .query(redis::cmd("HDEL").arg(self.key(subject)).arg(key))
                .await
                .map_err(FactStoreError::new)?;
            Ok(removed > 0)
        })
    }

    fn all<'a>(&'a self, subject: Option<&'a str>) -> FactFuture<'a, Vec<Fact>> {
        Box::pin(async move {
            let stored: BTreeMap<String, String> = self
                .redis
                .query(redis::cmd("HGETALL").arg(self.key(subject)))
                .await
                .map_err(FactStoreError::new)?;
            stored
                .iter()
                .map(|(key, stored)| decoded(key, stored, subject))
                .collect()
        })
    }
}
