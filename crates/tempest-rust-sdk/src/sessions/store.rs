//! Where sessions live: the [`SessionStore`] trait and its in-memory and
//! Redis implementations, Python's `tempest_fastapi_sdk.sessions.store`.
//!
//! Rows are keyed by the SHA-256 hash of the cookie value, so a leak of the
//! store yields no usable session.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, PoisonError};

use chrono::{DateTime, Utc};
use serde_json::Value;
use uuid::Uuid;

use super::schemas::Session;
use crate::cache::{CacheError, RedisClient};
use crate::core::{BoxError, BoxFuture};
use crate::python::dumps_ascii;

/// A clock returning the current UTC instant: Python's `utcnow`.
///
/// Inject one into the stores and [`SessionAuth`](super::SessionAuth) to
/// make expiry deterministic in tests.
pub type UtcClock = Arc<dyn Fn() -> DateTime<Utc> + Send + Sync>;

/// The default [`UtcClock`]: the system clock.
#[must_use]
pub fn utc_clock() -> UtcClock {
    Arc::new(Utc::now)
}

/// Persistence of sessions: Python's `SessionStore` protocol.
///
/// Every method returns a boxed future so a store lives behind
/// `Arc<dyn SessionStore>`. A failure (Redis down) answers `500` through
/// [`SessionAuth`](super::SessionAuth).
pub trait SessionStore: Send + Sync {
    /// The live session for `session_id_hash`, `None` when absent or
    /// expired. An expired row found here is deleted.
    fn get<'a>(
        &'a self,
        session_id_hash: &'a str,
    ) -> BoxFuture<'a, Result<Option<Session>, BoxError>>;

    /// Persist or overwrite `session`.
    fn set<'a>(&'a self, session: &'a Session) -> BoxFuture<'a, Result<(), BoxError>>;

    /// Overwrite `session` only while it is still stored, in one atomic
    /// step, without adding it to the per-user index: `false` when it was
    /// revoked or expired meanwhile, so a request in flight never brings a
    /// revoked session back.
    fn touch<'a>(&'a self, session: &'a Session) -> BoxFuture<'a, Result<bool, BoxError>>;

    /// Remove one session. Idempotent.
    fn delete<'a>(&'a self, session_id_hash: &'a str) -> BoxFuture<'a, Result<(), BoxError>>;

    /// Remove every session of `user_id`; how many the index held.
    fn delete_by_user(&self, user_id: Uuid) -> BoxFuture<'_, Result<usize, BoxError>>;

    /// Every live session of `user_id`, oldest first.
    fn list_by_user(&self, user_id: Uuid) -> BoxFuture<'_, Result<Vec<Session>, BoxError>>;
}

fn is_expired(session: &Session, now: DateTime<Utc>) -> bool {
    session.expires_at < now
}

#[derive(Default)]
struct MemoryState {
    sessions: HashMap<String, Session>,
    by_user: HashMap<Uuid, HashSet<String>>,
}

impl MemoryState {
    fn evict(&mut self, session_id: &str, user_id: Uuid) {
        self.sessions.remove(session_id);
        if let Some(ids) = self.by_user.get_mut(&user_id) {
            ids.remove(session_id);
            if ids.is_empty() {
                self.by_user.remove(&user_id);
            }
        }
    }
}

/// In-process [`SessionStore`] for development, tests and a single
/// replica: Python's `MemorySessionStore`.
///
/// A secondary index by user serves [`list_by_user`](SessionStore::list_by_user)
/// and [`delete_by_user`](SessionStore::delete_by_user); expired rows are
/// pruned when read.
///
/// ```
/// use std::sync::Arc;
/// use tempest_rust_sdk::sessions::{MemorySessionStore, SessionStore};
///
/// let store: Arc<dyn SessionStore> = Arc::new(MemorySessionStore::new());
/// let runtime = tokio::runtime::Builder::new_current_thread().build().unwrap();
/// assert!(runtime.block_on(store.get("missing")).unwrap().is_none());
/// ```
pub struct MemorySessionStore {
    state: Mutex<MemoryState>,
    clock: UtcClock,
}

impl Default for MemorySessionStore {
    fn default() -> Self {
        Self::new()
    }
}

impl MemorySessionStore {
    /// An empty store on the system clock.
    #[must_use]
    pub fn new() -> Self {
        Self {
            state: Mutex::new(MemoryState::default()),
            clock: utc_clock(),
        }
    }

    /// Judge expiry with `clock` instead of the system clock.
    #[must_use]
    pub fn with_clock(mut self, clock: UtcClock) -> Self {
        self.clock = clock;
        self
    }

    fn state(&self) -> std::sync::MutexGuard<'_, MemoryState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn get_now(&self, session_id_hash: &str) -> Option<Session> {
        let now: DateTime<Utc> = (self.clock)();
        let mut state = self.state();
        let session: Session = state.sessions.get(session_id_hash)?.clone();
        if is_expired(&session, now) {
            state.evict(&session.session_id, session.user_id);
            return None;
        }
        Some(session)
    }

    fn set_now(&self, session: &Session) {
        let mut state = self.state();
        if let Some(existing) = state.sessions.get(&session.session_id)
            && existing.user_id != session.user_id
        {
            let previous: Uuid = existing.user_id;
            if let Some(ids) = state.by_user.get_mut(&previous) {
                ids.remove(&session.session_id);
            }
        }
        state
            .sessions
            .insert(session.session_id.clone(), session.clone());
        state
            .by_user
            .entry(session.user_id)
            .or_default()
            .insert(session.session_id.clone());
    }

    fn touch_now(&self, session: &Session) -> bool {
        let mut state = self.state();
        match state.sessions.get_mut(&session.session_id) {
            Some(existing) if existing.user_id == session.user_id => {
                *existing = session.clone();
                true
            }
            _ => false,
        }
    }

    fn delete_now(&self, session_id_hash: &str) {
        let mut state = self.state();
        if let Some(session) = state.sessions.get(session_id_hash) {
            let user_id: Uuid = session.user_id;
            state.evict(session_id_hash, user_id);
        }
    }

    fn delete_by_user_now(&self, user_id: Uuid) -> usize {
        let mut state = self.state();
        let ids: HashSet<String> = state.by_user.remove(&user_id).unwrap_or_default();
        for session_id in &ids {
            state.sessions.remove(session_id);
        }
        ids.len()
    }

    fn list_by_user_now(&self, user_id: Uuid) -> Vec<Session> {
        let now: DateTime<Utc> = (self.clock)();
        let mut state = self.state();
        let ids: Vec<String> = state
            .by_user
            .get(&user_id)
            .map(|ids| ids.iter().cloned().collect())
            .unwrap_or_default();
        let mut sessions: Vec<Session> = Vec::new();
        for session_id in ids {
            let Some(session) = state.sessions.get(&session_id).cloned() else {
                continue;
            };
            if is_expired(&session, now) {
                state.evict(&session.session_id, session.user_id);
                continue;
            }
            sessions.push(session);
        }
        sort_oldest_first(&mut sessions);
        sessions
    }
}

fn sort_oldest_first(sessions: &mut [Session]) {
    sessions.sort_by(|left, right| {
        left.created_at
            .cmp(&right.created_at)
            .then_with(|| left.session_id.cmp(&right.session_id))
    });
}

impl SessionStore for MemorySessionStore {
    fn get<'a>(
        &'a self,
        session_id_hash: &'a str,
    ) -> BoxFuture<'a, Result<Option<Session>, BoxError>> {
        Box::pin(async move { Ok(self.get_now(session_id_hash)) })
    }

    fn set<'a>(&'a self, session: &'a Session) -> BoxFuture<'a, Result<(), BoxError>> {
        Box::pin(async move {
            self.set_now(session);
            Ok(())
        })
    }

    fn touch<'a>(&'a self, session: &'a Session) -> BoxFuture<'a, Result<bool, BoxError>> {
        Box::pin(async move { Ok(self.touch_now(session)) })
    }

    fn delete<'a>(&'a self, session_id_hash: &'a str) -> BoxFuture<'a, Result<(), BoxError>> {
        Box::pin(async move {
            self.delete_now(session_id_hash);
            Ok(())
        })
    }

    fn delete_by_user(&self, user_id: Uuid) -> BoxFuture<'_, Result<usize, BoxError>> {
        Box::pin(async move { Ok(self.delete_by_user_now(user_id)) })
    }

    fn list_by_user(&self, user_id: Uuid) -> BoxFuture<'_, Result<Vec<Session>, BoxError>> {
        Box::pin(async move { Ok(self.list_by_user_now(user_id)) })
    }
}

/// The keyword arguments of [`RedisSessionStore::new`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RedisSessionStoreOptions {
    /// Prefix of every key. Default `"tempest:"`.
    pub prefix: String,
}

impl Default for RedisSessionStoreOptions {
    fn default() -> Self {
        Self {
            prefix: "tempest:".to_owned(),
        }
    }
}

/// [`SessionStore`] on Redis, shared by every replica: Python's
/// `RedisSessionStore`.
///
/// Writes what the Python store writes, so a Rust and a Python service
/// share one Redis: the session at `{prefix}sess:{hash}` as Python's
/// `json.dumps` of the Pydantic dump, with `EX` of the whole seconds left
/// (at least 1); the set of a user's hashes at `{prefix}user:{user_id}`.
/// The index TTL only grows (see the page's "Different from Python").
///
/// ```
/// use std::sync::Arc;
/// use tempest_rust_sdk::cache::AsyncRedisManager;
/// use tempest_rust_sdk::sessions::{RedisSessionStore, RedisSessionStoreOptions, SessionStore};
///
/// let redis: AsyncRedisManager = AsyncRedisManager::new("redis://127.0.0.1:6379/0");
/// let store: Arc<dyn SessionStore> = Arc::new(RedisSessionStore::new(
///     redis.client_proxy(),
///     RedisSessionStoreOptions::default(),
/// ));
/// ```
pub struct RedisSessionStore {
    client: RedisClient,
    prefix: String,
    clock: UtcClock,
}

impl RedisSessionStore {
    /// A store on `client` (usually
    /// [`AsyncRedisManager::client_proxy`](crate::cache::AsyncRedisManager::client_proxy)).
    #[must_use]
    pub fn new(client: RedisClient, options: RedisSessionStoreOptions) -> Self {
        Self {
            client,
            prefix: options.prefix,
            clock: utc_clock(),
        }
    }

    /// Judge expiry and TTLs with `clock` instead of the system clock.
    #[must_use]
    pub fn with_clock(mut self, clock: UtcClock) -> Self {
        self.clock = clock;
        self
    }

    fn session_key(&self, session_id_hash: &str) -> String {
        format!("{}sess:{session_id_hash}", self.prefix)
    }

    fn user_key(&self, user_id: Uuid) -> String {
        format!("{}user:{}", self.prefix, user_id.hyphenated())
    }

    /// Whole seconds left until `session` expires, at least 1: Python's
    /// `max(1, int(expires - now))`.
    fn ttl_seconds(&self, session: &Session) -> i64 {
        let left: i64 = (session.expires_at - (self.clock)()).num_seconds();
        left.max(1)
    }

    fn payload(session: &Session) -> Result<String, BoxError> {
        let value: Value = serde_json::to_value(session)?;
        Ok(dumps_ascii(&value, false))
    }

    async fn read(&self, session_id_hash: &str) -> Result<Option<Session>, BoxError> {
        let raw: Option<String> = self
            .client
            .query(redis::cmd("GET").arg(self.session_key(session_id_hash)))
            .await?;
        raw.map(|raw| serde_json::from_str::<Session>(&raw).map_err(BoxError::from))
            .transpose()
    }

    async fn members(&self, key: &str) -> Result<Vec<String>, CacheError> {
        self.client.query(redis::cmd("SMEMBERS").arg(key)).await
    }

    /// Grow the user index TTL to `ttl` seconds, never shrink it.
    async fn extend_index(&self, user_id: Uuid, ttl: i64) -> Result<(), CacheError> {
        let key: String = self.user_key(user_id);
        for condition in ["NX", "GT"] {
            self.client
                .query::<i64>(redis::cmd("EXPIRE").arg(&key).arg(ttl).arg(condition))
                .await?;
        }
        Ok(())
    }

    async fn get_now(&self, session_id_hash: &str) -> Result<Option<Session>, BoxError> {
        let Some(session) = self.read(session_id_hash).await? else {
            return Ok(None);
        };
        if is_expired(&session, (self.clock)()) {
            self.delete_now(session_id_hash).await?;
            return Ok(None);
        }
        Ok(Some(session))
    }

    async fn set_now(&self, session: &Session) -> Result<(), BoxError> {
        let ttl: i64 = self.ttl_seconds(session);
        self.client
            .query::<()>(
                redis::cmd("SET")
                    .arg(self.session_key(&session.session_id))
                    .arg(Self::payload(session)?)
                    .arg("EX")
                    .arg(ttl),
            )
            .await?;
        self.client
            .query::<i64>(
                redis::cmd("SADD")
                    .arg(self.user_key(session.user_id))
                    .arg(&session.session_id),
            )
            .await?;
        self.extend_index(session.user_id, ttl).await?;
        Ok(())
    }

    async fn touch_now(&self, session: &Session) -> Result<bool, BoxError> {
        let ttl: i64 = self.ttl_seconds(session);
        let written: Option<String> = self
            .client
            .query(
                redis::cmd("SET")
                    .arg(self.session_key(&session.session_id))
                    .arg(Self::payload(session)?)
                    .arg("EX")
                    .arg(ttl)
                    .arg("XX"),
            )
            .await?;
        if written.is_none() {
            return Ok(false);
        }
        self.extend_index(session.user_id, ttl).await?;
        Ok(true)
    }

    async fn delete_now(&self, session_id_hash: &str) -> Result<(), BoxError> {
        let raw: Option<String> = self
            .client
            .query(redis::cmd("GET").arg(self.session_key(session_id_hash)))
            .await?;
        if let Some(raw) = raw {
            let payload: Value = serde_json::from_str(&raw)?;
            if let Some(user_id) = payload
                .get("user_id")
                .and_then(Value::as_str)
                .filter(|user_id| !user_id.is_empty())
            {
                let user_id: Uuid = Uuid::parse_str(user_id)?;
                self.client
                    .query::<i64>(
                        redis::cmd("SREM")
                            .arg(self.user_key(user_id))
                            .arg(session_id_hash),
                    )
                    .await?;
            }
        }
        self.client
            .query::<i64>(redis::cmd("DEL").arg(self.session_key(session_id_hash)))
            .await?;
        Ok(())
    }

    async fn delete_by_user_now(&self, user_id: Uuid) -> Result<usize, BoxError> {
        let key: String = self.user_key(user_id);
        let members: Vec<String> = self.members(&key).await?;
        if !members.is_empty() {
            let mut command: redis::Cmd = redis::cmd("DEL");
            for member in &members {
                command.arg(self.session_key(member));
            }
            self.client.query::<i64>(&command).await?;
        }
        self.client
            .query::<i64>(redis::cmd("DEL").arg(&key))
            .await?;
        Ok(members.len())
    }

    async fn list_by_user_now(&self, user_id: Uuid) -> Result<Vec<Session>, BoxError> {
        let key: String = self.user_key(user_id);
        let now: DateTime<Utc> = (self.clock)();
        let mut sessions: Vec<Session> = Vec::new();
        let mut stale: Vec<String> = Vec::new();
        for session_id in self.members(&key).await? {
            match self.read(&session_id).await? {
                Some(session) if !is_expired(&session, now) => sessions.push(session),
                _ => stale.push(session_id),
            }
        }
        if !stale.is_empty() {
            let mut command: redis::Cmd = redis::cmd("SREM");
            command.arg(&key);
            for session_id in &stale {
                command.arg(session_id);
            }
            self.client.query::<i64>(&command).await?;
        }
        sort_oldest_first(&mut sessions);
        Ok(sessions)
    }
}

impl SessionStore for RedisSessionStore {
    fn get<'a>(
        &'a self,
        session_id_hash: &'a str,
    ) -> BoxFuture<'a, Result<Option<Session>, BoxError>> {
        Box::pin(self.get_now(session_id_hash))
    }

    fn set<'a>(&'a self, session: &'a Session) -> BoxFuture<'a, Result<(), BoxError>> {
        Box::pin(self.set_now(session))
    }

    fn touch<'a>(&'a self, session: &'a Session) -> BoxFuture<'a, Result<bool, BoxError>> {
        Box::pin(self.touch_now(session))
    }

    fn delete<'a>(&'a self, session_id_hash: &'a str) -> BoxFuture<'a, Result<(), BoxError>> {
        Box::pin(self.delete_now(session_id_hash))
    }

    fn delete_by_user(&self, user_id: Uuid) -> BoxFuture<'_, Result<usize, BoxError>> {
        Box::pin(self.delete_by_user_now(user_id))
    }

    fn list_by_user(&self, user_id: Uuid) -> BoxFuture<'_, Result<Vec<Session>, BoxError>> {
        Box::pin(self.list_by_user_now(user_id))
    }
}
