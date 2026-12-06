//! Where a ceremony's state waits between its two requests: the port of
//! `WebAuthnChallengeStore`, `MemoryWebAuthnChallengeStore` and
//! `RedisWebAuthnChallengeStore`.
//!
//! The state is the map `fido2` builds at *begin*
//! (`{"challenge": ..., "user_verification": ...}`), kept as JSON so a
//! ceremony begun by the Python SDK completes here through a shared Redis,
//! and the other way round. A state is popped, never read, so a captured
//! response cannot be replayed.

use std::collections::HashMap;
use std::fmt;

use serde_json::{Map, Value};
use tokio::sync::Mutex;

use crate::core::{BoxError, BoxFuture, Clock, monotonic};

/// A ceremony's server-side state: `fido2`'s opaque state dict.
pub type CeremonyState = Map<String, Value>;

/// Holds the state of a ceremony between its two requests: Python's
/// `WebAuthnChallengeStore`.
///
/// It must survive the round trip to the browser without the client being
/// able to alter it, and be usable exactly once.
pub trait WebAuthnChallengeStore: Send + Sync {
    /// Store `state` under `challenge_id`, unusable after `ttl` seconds.
    ///
    /// # Errors
    ///
    /// The backend's error.
    fn put<'a>(
        &'a self,
        challenge_id: &'a str,
        state: CeremonyState,
        ttl: i64,
    ) -> BoxFuture<'a, Result<(), BoxError>>;

    /// Remove and return the state under `challenge_id`: `None` when it is
    /// unknown, already used or expired.
    ///
    /// # Errors
    ///
    /// The backend's error.
    fn pop<'a>(
        &'a self,
        challenge_id: &'a str,
    ) -> BoxFuture<'a, Result<Option<CeremonyState>, BoxError>>;
}

/// In-process store: Python's `MemoryWebAuthnChallengeStore`.
///
/// Correct for a single worker. With more replicas a ceremony begun on one
/// and completed on another finds no state: use
/// [`RedisWebAuthnChallengeStore`] there.
pub struct MemoryWebAuthnChallengeStore {
    states: Mutex<HashMap<String, (CeremonyState, f64)>>,
    clock: Clock,
}

impl fmt::Debug for MemoryWebAuthnChallengeStore {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("MemoryWebAuthnChallengeStore")
            .finish_non_exhaustive()
    }
}

impl Default for MemoryWebAuthnChallengeStore {
    fn default() -> Self {
        Self::new()
    }
}

impl MemoryWebAuthnChallengeStore {
    /// An empty store on the monotonic clock.
    #[must_use]
    pub fn new() -> Self {
        Self::with_clock(std::sync::Arc::new(monotonic))
    }

    /// An empty store reading `clock`: Python's `time.monotonic`, injected.
    #[must_use]
    pub fn with_clock(clock: Clock) -> Self {
        Self {
            states: Mutex::new(HashMap::new()),
            clock,
        }
    }
}

impl WebAuthnChallengeStore for MemoryWebAuthnChallengeStore {
    fn put<'a>(
        &'a self,
        challenge_id: &'a str,
        state: CeremonyState,
        ttl: i64,
    ) -> BoxFuture<'a, Result<(), BoxError>> {
        Box::pin(async move {
            let now: f64 = (self.clock)();
            let mut states = self.states.lock().await;
            states.retain(|_, (_, expires_at)| *expires_at > now);
            #[expect(
                clippy::cast_precision_loss,
                reason = "a TTL in seconds is far below 2^52"
            )]
            let expires_at: f64 = now + ttl as f64;
            states.insert(challenge_id.to_owned(), (state, expires_at));
            Ok(())
        })
    }

    fn pop<'a>(
        &'a self,
        challenge_id: &'a str,
    ) -> BoxFuture<'a, Result<Option<CeremonyState>, BoxError>> {
        Box::pin(async move {
            let entry = self.states.lock().await.remove(challenge_id);
            Ok(
                entry
                    .and_then(|(state, expires_at)| (expires_at > (self.clock)()).then_some(state)),
            )
        })
    }
}

#[cfg(feature = "cache")]
pub use redis_store::RedisWebAuthnChallengeStore;

#[cfg(feature = "cache")]
mod redis_store {
    use super::{CeremonyState, WebAuthnChallengeStore};
    use crate::cache::RedisClient;
    use crate::core::{BoxError, BoxFuture};
    use crate::python::dumps_ascii;

    /// Store shared across replicas: Python's `RedisWebAuthnChallengeStore`.
    ///
    /// `SET <namespace>:<id> <json> EX <ttl>`, read back with `GETDEL`, so
    /// two concurrent completions of one ceremony cannot both find the
    /// state. The JSON is Python's `json.dumps` (ASCII, default
    /// separators), byte for byte.
    #[derive(Debug, Clone)]
    pub struct RedisWebAuthnChallengeStore {
        redis: RedisClient,
        namespace: String,
    }

    impl RedisWebAuthnChallengeStore {
        /// The store on `redis`, keys under `<namespace>:`. Python's
        /// default namespace is `webauthn`.
        #[must_use]
        pub fn new(redis: RedisClient, namespace: impl Into<String>) -> Self {
            Self {
                redis,
                namespace: namespace.into(),
            }
        }

        fn key(&self, challenge_id: &str) -> String {
            format!("{}:{challenge_id}", self.namespace)
        }
    }

    impl WebAuthnChallengeStore for RedisWebAuthnChallengeStore {
        fn put<'a>(
            &'a self,
            challenge_id: &'a str,
            state: CeremonyState,
            ttl: i64,
        ) -> BoxFuture<'a, Result<(), BoxError>> {
            Box::pin(async move {
                let mut command = redis::cmd("SET");
                command
                    .arg(self.key(challenge_id))
                    .arg(dumps_ascii(&serde_json::Value::Object(state), false))
                    .arg("EX")
                    .arg(ttl);
                self.redis.query::<()>(&command).await?;
                Ok(())
            })
        }

        fn pop<'a>(
            &'a self,
            challenge_id: &'a str,
        ) -> BoxFuture<'a, Result<Option<CeremonyState>, BoxError>> {
            Box::pin(async move {
                let mut command = redis::cmd("GETDEL");
                command.arg(self.key(challenge_id));
                let raw: Option<String> = self.redis.query(&command).await?;
                let Some(raw) = raw else {
                    return Ok(None);
                };
                let decoded: CeremonyState = serde_json::from_str(&raw)?;
                Ok(Some(decoded))
            })
        }
    }
}
