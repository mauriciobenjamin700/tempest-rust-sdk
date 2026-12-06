//! Consume-side deduplication for an at-least-once transport: Python's
//! `tempest_fastapi_sdk.queue.dedup`.
//!
//! Two phases, so a worker dying mid-handler does not turn "processed
//! twice" into "processed never": **claim** marks the id `in_flight` and
//! runs; **complete** marks it `done`, and the next delivery of the id is
//! skipped; **release** clears it after a failure, so a retry retries.
//!
//! This is not exactly-once: the mark and the handler's effect are not
//! atomic, and a crash between them leaves a claim that expires. When the
//! effect is a row keyed by something the domain owns, a unique constraint
//! with `ON CONFLICT DO NOTHING` is the better answer.

use std::collections::HashMap;
use std::fmt;
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use tokio::time::Instant;

use super::message::QueueMessage;
use crate::core::{BoxError, BoxFuture};
use crate::python;

/// How long a processed message id is remembered: 24 hours.
pub const DEFAULT_DEDUP_TTL_SECONDS: u64 = 86_400;

/// Header carrying the publish-side id on a transport without the field.
pub const MESSAGE_ID_HEADER: &str = "message_id";

/// Marker value for a message some worker is processing right now.
pub const IN_FLIGHT: &str = "in_flight";

/// Marker value for a message that completed successfully.
pub const DONE: &str = "done";

/// What the store knew about a message id when it was claimed: Python's
/// `DedupStateEnum`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DedupStateEnum {
    /// `new`: never seen; the handler runs.
    New,
    /// `in_flight`: another delivery is being processed; this one is
    /// rejected so it is offered again later.
    InFlight,
    /// `done`: already processed; acknowledged without running.
    Done,
}

impl DedupStateEnum {
    /// The member's value, as Python's `str()` writes it.
    #[must_use]
    pub const fn value(self) -> &'static str {
        match self {
            Self::New => "new",
            Self::InFlight => "in_flight",
            Self::Done => "done",
        }
    }
}

/// The same message id is already being processed elsewhere: Python's
/// `ConcurrentDeliveryError`.
///
/// Returned so the broker rejects the duplicate rather than acknowledging
/// a copy whose in-flight sibling may still fail.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConcurrentDeliveryError {
    key: String,
}

impl ConcurrentDeliveryError {
    /// The error for message id `key`.
    #[must_use]
    pub fn new(key: impl Into<String>) -> Self {
        Self { key: key.into() }
    }
}

impl fmt::Display for ConcurrentDeliveryError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "Message {} is already being processed; rejecting this delivery so it is offered \
             again rather than acknowledged on behalf of a worker that may still fail.",
            self.key
        )
    }
}

impl std::error::Error for ConcurrentDeliveryError {}

/// Where processed message ids are remembered: Python's `DedupStore`.
///
/// [`claim`](Self::claim) must be atomic: two workers claiming one id
/// concurrently must not both see [`DedupStateEnum::New`].
pub trait DedupStore: Send + Sync {
    /// Mark `key` in flight if it is unseen, and report what it was.
    fn claim<'a>(
        &'a self,
        key: &'a str,
        ttl_seconds: u64,
    ) -> BoxFuture<'a, Result<DedupStateEnum, BoxError>>;

    /// Mark `key` as successfully processed.
    fn complete<'a>(
        &'a self,
        key: &'a str,
        ttl_seconds: u64,
    ) -> BoxFuture<'a, Result<(), BoxError>>;

    /// Forget `key`, so a later delivery processes it again.
    fn release<'a>(&'a self, key: &'a str) -> BoxFuture<'a, Result<(), BoxError>>;
}

/// In-process [`DedupStore`], for one replica and for tests: Python's
/// `MemoryDedupStore`.
///
/// Correct only while a single process consumes the channel. Expiry runs
/// on the tokio clock, so `tokio::time::pause` drives it in tests.
#[derive(Debug, Default)]
pub struct MemoryDedupStore {
    entries: Mutex<HashMap<String, (&'static str, Instant)>>,
}

impl MemoryDedupStore {
    /// An empty store.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    fn with_entries<T>(
        &self,
        body: impl FnOnce(&mut HashMap<String, (&'static str, Instant)>) -> T,
    ) -> T {
        body(&mut self.entries.lock().unwrap_or_else(PoisonError::into_inner))
    }
}

impl DedupStore for MemoryDedupStore {
    fn claim<'a>(
        &'a self,
        key: &'a str,
        ttl_seconds: u64,
    ) -> BoxFuture<'a, Result<DedupStateEnum, BoxError>> {
        Box::pin(async move {
            let now: Instant = Instant::now();
            Ok(self.with_entries(|entries| {
                match entries.get(key) {
                    Some((marker, expires_at)) if *expires_at > now => {
                        return if *marker == DONE {
                            DedupStateEnum::Done
                        } else {
                            DedupStateEnum::InFlight
                        };
                    }
                    _ => {}
                }
                entries.insert(
                    key.to_owned(),
                    (IN_FLIGHT, now + Duration::from_secs(ttl_seconds)),
                );
                DedupStateEnum::New
            }))
        })
    }

    fn complete<'a>(
        &'a self,
        key: &'a str,
        ttl_seconds: u64,
    ) -> BoxFuture<'a, Result<(), BoxError>> {
        Box::pin(async move {
            let expires_at: Instant = Instant::now() + Duration::from_secs(ttl_seconds);
            self.with_entries(|entries| entries.insert(key.to_owned(), (DONE, expires_at)));
            Ok(())
        })
    }

    fn release<'a>(&'a self, key: &'a str) -> BoxFuture<'a, Result<(), BoxError>> {
        Box::pin(async move {
            self.with_entries(|entries| entries.remove(key));
            Ok(())
        })
    }
}

/// [`DedupStore`] on Redis: Python's `RedisDedupStore`, writing the same
/// keys and values (`<prefix><id>` = `in_flight` / `done`, with `EX`).
///
/// [`claim`](DedupStore::claim) is one `SET key in_flight NX EX ttl`, so the
/// atomicity comes from Redis. A lost race reads the current value; a key
/// that expires between the two calls reads as done, which skips one
/// message rather than running it twice.
#[cfg(feature = "cache")]
#[derive(Debug, Clone)]
pub struct RedisDedupStore {
    client: crate::cache::RedisClient,
    prefix: String,
}

#[cfg(feature = "cache")]
impl RedisDedupStore {
    /// The default key prefix.
    pub const DEFAULT_PREFIX: &'static str = "tempest:dedup:";

    /// A store over `client`, keys under `prefix` (Python's default is
    /// [`Self::DEFAULT_PREFIX`]).
    #[must_use]
    pub fn new(client: crate::cache::RedisClient, prefix: impl Into<String>) -> Self {
        Self {
            client,
            prefix: prefix.into(),
        }
    }

    fn key(&self, key: &str) -> String {
        format!("{}{key}", self.prefix)
    }
}

#[cfg(feature = "cache")]
impl DedupStore for RedisDedupStore {
    fn claim<'a>(
        &'a self,
        key: &'a str,
        ttl_seconds: u64,
    ) -> BoxFuture<'a, Result<DedupStateEnum, BoxError>> {
        Box::pin(async move {
            let name: String = self.key(key);
            let stored: Option<String> = self
                .client
                .query(
                    redis::cmd("SET")
                        .arg(&name)
                        .arg(IN_FLIGHT)
                        .arg("NX")
                        .arg("EX")
                        .arg(ttl_seconds),
                )
                .await?;
            if stored.is_some() {
                return Ok(DedupStateEnum::New);
            }
            let current: Option<String> = self.client.query(redis::cmd("GET").arg(&name)).await?;
            Ok(if current.as_deref() == Some(IN_FLIGHT) {
                DedupStateEnum::InFlight
            } else {
                DedupStateEnum::Done
            })
        })
    }

    fn complete<'a>(
        &'a self,
        key: &'a str,
        ttl_seconds: u64,
    ) -> BoxFuture<'a, Result<(), BoxError>> {
        Box::pin(async move {
            let _: Option<String> = self
                .client
                .query(
                    redis::cmd("SET")
                        .arg(self.key(key))
                        .arg(DONE)
                        .arg("EX")
                        .arg(ttl_seconds),
                )
                .await?;
            Ok(())
        })
    }

    fn release<'a>(&'a self, key: &'a str) -> BoxFuture<'a, Result<(), BoxError>> {
        Box::pin(async move {
            let _: i64 = self
                .client
                .query(redis::cmd("DEL").arg(self.key(key)))
                .await?;
            Ok(())
        })
    }
}

/// The id a message is deduplicated by: Python's `message_key`.
///
/// In order: a non-empty [`MESSAGE_ID_HEADER`] header (Python's `str()` of
/// it), then the message id, then the correlation id. `None` when the
/// message carries none, and dedup is skipped rather than guessed at.
#[must_use]
pub fn message_key(message: &QueueMessage) -> Option<String> {
    if let Some(header) = message
        .headers
        .get(MESSAGE_ID_HEADER)
        .filter(|header| python::is_truthy(header))
    {
        return Some(python::str_value(header));
    }
    [&message.message_id, &message.correlation_id]
        .into_iter()
        .find(|value| !value.is_empty())
        .cloned()
}
