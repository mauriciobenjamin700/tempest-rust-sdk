//! The scheduler lease: Python's `tempest_fastapi_sdk.tasks.lock`.
//!
//! One replica holds the lease and runs the schedule; the others stand by
//! and take over when it lapses. [`SchedulerLock`] is the contract;
//! [`RedisSchedulerLock`] (feature `cache`) implements it with the same
//! commands `redis-py`'s lock sends, so a Python and a Rust replica contend
//! for the same key and only one of them schedules.

use crate::core::BoxFuture;

/// The Redis key the lease lives under by default:
/// `DEFAULT_LOCK_NAME`.
pub const DEFAULT_LOCK_NAME: &str = "tempest:tasks:scheduler";

/// Seconds a lease survives without renewal: `DEFAULT_LOCK_TTL_SECONDS`.
/// The supervisor renews at a third of it.
pub const DEFAULT_LOCK_TTL_SECONDS: f64 = 30.0;

/// The three calls leader election needs: Python's `SchedulerLock`.
pub trait SchedulerLock: Send + Sync {
    /// Take the lease without waiting; whether this process now holds it.
    fn acquire(&self) -> BoxFuture<'_, bool>;

    /// Extend a lease this process holds; `false` once it is lost, which
    /// must stop the schedule.
    fn renew(&self) -> BoxFuture<'_, bool>;

    /// Give the lease up if still held. Must tolerate a lease never taken
    /// or already lost.
    fn release(&self) -> BoxFuture<'_, ()>;
}

#[cfg(feature = "cache")]
pub use redis_lock::RedisSchedulerLock;

#[cfg(feature = "cache")]
mod redis_lock {
    use std::sync::atomic::{AtomicBool, Ordering};

    use super::{DEFAULT_LOCK_NAME, DEFAULT_LOCK_TTL_SECONDS, SchedulerLock};
    use crate::core::BoxFuture;
    use crate::tasks::error::TaskQueueError;

    const RELEASE_SCRIPT: &str = "
        local token = redis.call('get', KEYS[1])
        if not token or token ~= ARGV[1] then
            return 0
        end
        redis.call('del', KEYS[1])
        return 1
    ";

    const EXTEND_SCRIPT: &str = "
        local token = redis.call('get', KEYS[1])
        if not token or token ~= ARGV[1] then
            return 0
        end
        local expiration = redis.call('pttl', KEYS[1])
        if not expiration then
            expiration = 0
        end
        if expiration < 0 then
            return 0
        end

        local newttl = ARGV[2]
        if ARGV[3] == \"0\" then
            newttl = ARGV[2] + expiration
        end
        redis.call('pexpire', KEYS[1], newttl)
        return 1
    ";

    /// A [`SchedulerLock`] over Redis: Python's `RedisSchedulerLock`.
    ///
    /// Acquire is `SET name token NX PX ttl`; renew and release are the Lua
    /// scripts of `redis-py`'s lock, which check the token before touching
    /// the key. The token is a random 32-digit hex string (Python's is
    /// `uuid1().hex`).
    pub struct RedisSchedulerLock {
        client: redis::Client,
        connection: tokio::sync::Mutex<Option<redis::aio::MultiplexedConnection>>,
        name: String,
        ttl_seconds: f64,
        token: String,
        held: AtomicBool,
    }

    impl std::fmt::Debug for RedisSchedulerLock {
        fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            formatter
                .debug_struct("RedisSchedulerLock")
                .field("name", &self.name)
                .field("ttl_seconds", &self.ttl_seconds)
                .finish_non_exhaustive()
        }
    }

    impl RedisSchedulerLock {
        /// A lease on `url` under [`DEFAULT_LOCK_NAME`] for
        /// [`DEFAULT_LOCK_TTL_SECONDS`]: Python's `from_url`.
        ///
        /// # Errors
        ///
        /// [`TaskQueueError::Redis`] when the URL does not parse.
        pub fn from_url(url: &str) -> Result<Self, TaskQueueError> {
            Self::with_options(url, DEFAULT_LOCK_NAME, DEFAULT_LOCK_TTL_SECONDS)
        }

        /// A lease on `url` under `name` for `ttl_seconds`. Two services on
        /// one Redis need different names, or one of them never schedules.
        ///
        /// # Errors
        ///
        /// [`TaskQueueError::Value`] when `ttl_seconds` is not positive
        /// (Python's message); [`TaskQueueError::Redis`] for a bad URL.
        pub fn with_options(
            url: &str,
            name: &str,
            ttl_seconds: f64,
        ) -> Result<Self, TaskQueueError> {
            if ttl_seconds.is_nan() || ttl_seconds <= 0.0 {
                return Err(TaskQueueError::value("ttl_seconds must be greater than 0."));
            }
            Ok(Self {
                client: redis::Client::open(url)?,
                connection: tokio::sync::Mutex::new(None),
                name: name.to_owned(),
                ttl_seconds,
                token: uuid::Uuid::new_v4().simple().to_string(),
                held: AtomicBool::new(false),
            })
        }

        /// The key the lease lives under.
        #[must_use]
        pub fn name(&self) -> &str {
            &self.name
        }

        /// How long the lease survives unrenewed.
        #[must_use]
        pub fn ttl_seconds(&self) -> f64 {
            self.ttl_seconds
        }

        #[expect(
            clippy::cast_possible_truncation,
            reason = "redis-py's int(timeout * 1000) truncates too"
        )]
        fn ttl_millis(&self) -> i64 {
            (self.ttl_seconds * 1000.0) as i64
        }

        async fn connection(&self) -> Result<redis::aio::MultiplexedConnection, redis::RedisError> {
            let mut slot = self.connection.lock().await;
            if let Some(connection) = slot.as_ref() {
                return Ok(connection.clone());
            }
            let connection = self.client.get_multiplexed_async_connection().await?;
            *slot = Some(connection.clone());
            Ok(connection)
        }

        async fn try_acquire(&self) -> Result<bool, redis::RedisError> {
            let mut connection = self.connection().await?;
            let answer: Option<String> = redis::cmd("SET")
                .arg(&self.name)
                .arg(&self.token)
                .arg("NX")
                .arg("PX")
                .arg(self.ttl_millis())
                .query_async(&mut connection)
                .await?;
            Ok(answer.is_some())
        }

        async fn try_extend(&self) -> Result<bool, redis::RedisError> {
            let mut connection = self.connection().await?;
            let extended: i64 = redis::Script::new(EXTEND_SCRIPT)
                .key(&self.name)
                .arg(&self.token)
                .arg(self.ttl_millis())
                .arg("1")
                .invoke_async(&mut connection)
                .await?;
            Ok(extended == 1)
        }

        async fn release_key(&self) {
            let released: Result<i64, redis::RedisError> = async {
                let mut connection = self.connection().await?;
                redis::Script::new(RELEASE_SCRIPT)
                    .key(&self.name)
                    .arg(&self.token)
                    .invoke_async(&mut connection)
                    .await
            }
            .await;
            if let Err(error) = released {
                tracing::warn!(
                    "scheduler lease '{}' could not be released; it expires in {:.0}s: {error}",
                    self.name,
                    self.ttl_seconds
                );
            }
        }
    }

    impl SchedulerLock for RedisSchedulerLock {
        fn acquire(&self) -> BoxFuture<'_, bool> {
            Box::pin(async move {
                let taken: bool = self.try_acquire().await.unwrap_or_else(|error| {
                    tracing::warn!(
                        "scheduler lease '{}' could not be taken: {error}",
                        self.name
                    );
                    false
                });
                self.held.store(taken, Ordering::SeqCst);
                taken
            })
        }

        fn renew(&self) -> BoxFuture<'_, bool> {
            Box::pin(async move {
                if !self.held.load(Ordering::SeqCst) {
                    return false;
                }
                let renewed: bool = match self.try_extend().await {
                    Ok(renewed) => renewed,
                    Err(error) => {
                        tracing::warn!(
                            "scheduler lease '{}' could not be renewed; standing down: {error}",
                            self.name
                        );
                        false
                    }
                };
                if !renewed {
                    self.release().await;
                }
                renewed
            })
        }

        fn release(&self) -> BoxFuture<'_, ()> {
            Box::pin(async move {
                if !self.held.swap(false, Ordering::SeqCst) {
                    return;
                }
                self.release_key().await;
            })
        }
    }
}
