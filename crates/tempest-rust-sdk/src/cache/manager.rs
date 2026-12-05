//! The Redis connection manager: Python's `AsyncRedisManager`.

use std::fmt;
use std::sync::{Arc, PoisonError, RwLock};

use redis::aio::{ConnectionManager, ConnectionManagerConfig};
use redis::{Client, RedisError};

use crate::exceptions::AppError;

/// Reconnect attempts after a failed connection, before a command fails.
///
/// The `redis` crate's default (6, doubling from 100 ms) held a command
/// for 16.5 s against an unreachable Redis, and a fail-open store stalls
/// every request that long. With two retries a command gives
/// up after about 3.5 s (three attempts under the one-second connection
/// timeout, plus the backoff); `redis-py` gives up after about 5 s. Both
/// measured against a closed port and a blackholed address.
pub const DEFAULT_CONNECTION_RETRIES: usize = 2;

const NOT_CONNECTED: &str =
    "AsyncRedisManager.connect() must be called before accessing the client.";

/// Why a cache or Redis store operation failed.
#[derive(Debug)]
pub enum CacheError {
    /// No client is live: [`AsyncRedisManager::connect`] was not called
    /// yet, or [`AsyncRedisManager::disconnect`] dropped it. Python's
    /// `RuntimeError`, with its message.
    NotConnected,
    /// The URL does not parse, the connection failed, or Redis answered
    /// with an error.
    Redis(RedisError),
}

impl fmt::Display for CacheError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotConnected => formatter.write_str(NOT_CONNECTED),
            Self::Redis(error) => write!(formatter, "{error}"),
        }
    }
}

impl std::error::Error for CacheError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::NotConnected => None,
            Self::Redis(error) => Some(error),
        }
    }
}

impl From<RedisError> for CacheError {
    fn from(error: RedisError) -> Self {
        Self::Redis(error)
    }
}

impl From<CacheError> for AppError {
    /// A `500`, as the unhandled exception is in Python; the cause goes to
    /// the log, never to the response.
    fn from(error: CacheError) -> Self {
        tracing::error!(error = %error, "cache operation failed");
        Self::default()
    }
}

struct Shared {
    url: String,
    config: ConnectionManagerConfig,
    client: RwLock<Option<ConnectionManager>>,
}

impl Shared {
    fn live(&self) -> Result<ConnectionManager, CacheError> {
        self.client
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
            .ok_or(CacheError::NotConnected)
    }
}

/// Manage the lifecycle of one Redis client, Python's `AsyncRedisManager`.
///
/// [`connect`](Self::connect) builds the client without touching the
/// network, as `redis.asyncio.Redis.from_url` does: the first command
/// opens the connection, and a dropped connection is reopened by the next
/// one. Clones share the client.
///
/// Stores and caches built before the lifespan runs take a
/// [`client_proxy`](Self::client_proxy), which resolves the live client on
/// every command, so a `disconnect` / `connect` cycle does not leave them
/// holding a dead one.
///
/// `rediss://` (TLS) is refused at [`connect`](Self::connect): the crate
/// builds `redis` without a TLS stack (D28).
///
/// ```
/// use tempest_rust_sdk::cache::AsyncRedisManager;
///
/// # tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(async {
/// let redis: AsyncRedisManager = AsyncRedisManager::new("redis://127.0.0.1:6379/0");
/// assert!(redis.client().is_err());
/// redis.connect().await.unwrap();
/// assert!(redis.client().is_ok());
/// redis.disconnect();
/// # });
/// ```
#[derive(Clone)]
pub struct AsyncRedisManager {
    shared: Arc<Shared>,
}

impl fmt::Debug for AsyncRedisManager {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("AsyncRedisManager")
            .finish_non_exhaustive()
    }
}

impl AsyncRedisManager {
    /// A manager for `url` (`redis://[[user]:password@]host[:port][/db]`),
    /// with [`DEFAULT_CONNECTION_RETRIES`] and the `redis` crate's timeouts
    /// (one second to connect, half a second per response). No connection
    /// is opened.
    #[must_use]
    pub fn new(url: impl Into<String>) -> Self {
        Self::with_config(
            url,
            ConnectionManagerConfig::new().set_number_of_retries(DEFAULT_CONNECTION_RETRIES),
        )
    }

    /// A manager for `url` with an explicit reconnect and timeout policy:
    /// Python's `**client_kwargs`.
    #[must_use]
    pub fn with_config(url: impl Into<String>, config: ConnectionManagerConfig) -> Self {
        Self {
            shared: Arc::new(Shared {
                url: url.into(),
                config,
                client: RwLock::new(None),
            }),
        }
    }

    /// The Redis URL, as given.
    #[must_use]
    pub fn url(&self) -> &str {
        &self.shared.url
    }

    /// Build the client. A no-op while a client is live.
    ///
    /// No I/O happens here, but the client spawns its connection task on the
    /// tokio runtime, so this is `async`, as in Python: building it outside
    /// a runtime would panic.
    ///
    /// # Errors
    ///
    /// [`CacheError::Redis`] when the URL does not parse or asks for TLS.
    #[expect(
        clippy::unused_async,
        reason = "the redis client spawns a tokio task, which needs the runtime an async caller is on"
    )]
    pub async fn connect(&self) -> Result<(), CacheError> {
        let mut slot = self
            .shared
            .client
            .write()
            .unwrap_or_else(PoisonError::into_inner);
        if slot.is_some() {
            return Ok(());
        }
        let client: Client = Client::open(self.shared.url.as_str())?;
        let manager: ConnectionManager =
            ConnectionManager::new_lazy_with_config(client, self.shared.config.clone())?;
        *slot = Some(manager);
        Ok(())
    }

    /// Drop the client. Commands already running finish on it; the next
    /// one fails with [`CacheError::NotConnected`] until
    /// [`connect`](Self::connect) runs again.
    pub fn disconnect(&self) {
        self.shared
            .client
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
    }

    /// The live client: a cheap handle onto the shared connection, for
    /// commands the SDK does not wrap.
    ///
    /// # Errors
    ///
    /// [`CacheError::NotConnected`] before [`connect`](Self::connect) or
    /// after [`disconnect`](Self::disconnect).
    pub fn client(&self) -> Result<ConnectionManager, CacheError> {
        self.shared.live()
    }

    /// A stable handle that resolves the live client on every command.
    ///
    /// Building it never fails; using it before
    /// [`connect`](Self::connect) fails like [`client`](Self::client).
    #[must_use]
    pub fn client_proxy(&self) -> RedisClient {
        RedisClient {
            shared: Arc::clone(&self.shared),
        }
    }

    /// Whether `PING` succeeds. A failure is logged at `WARN` and answers
    /// `false`, so it plugs into the health router's `health_check` as
    /// is.
    pub async fn health_check(&self) -> bool {
        self.client_proxy().ping().await
    }
}

/// A handle onto whichever Redis client is live: Python's
/// `client_proxy`.
///
/// Every Redis-backed store and [`Cached`](super::Cached) holds one. Clones
/// share the manager.
#[derive(Clone)]
pub struct RedisClient {
    shared: Arc<Shared>,
}

impl fmt::Debug for RedisClient {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("RedisClient")
            .finish_non_exhaustive()
    }
}

impl RedisClient {
    /// The client live right now.
    ///
    /// # Errors
    ///
    /// [`CacheError::NotConnected`] when the manager has no client.
    pub fn connection(&self) -> Result<ConnectionManager, CacheError> {
        self.shared.live()
    }

    /// Run one command on the live client.
    pub(crate) async fn query<T: redis::FromRedisValue>(
        &self,
        command: &redis::Cmd,
    ) -> Result<T, CacheError> {
        let mut connection: ConnectionManager = self.connection()?;
        Ok(command.query_async(&mut connection).await?)
    }

    async fn ping(&self) -> bool {
        match self.query::<String>(&redis::cmd("PING")).await {
            Ok(_) => true,
            Err(error) => {
                tracing::warn!("Redis health check failed: {error}");
                false
            }
        }
    }
}
