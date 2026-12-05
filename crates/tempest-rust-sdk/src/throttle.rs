//! Backend-agnostic fixed-window attempt throttle.
//!
//! A counter for "N failed attempts per window per key, then block" flows:
//! login, OTP, password reset and security-code verification. Unlike the
//! HTTP rate limit, it throttles one domain action, keyed by whatever the
//! caller chooses (`"{event_id}:{ip}"`, a user id), and only counts the
//! attempts the caller reports.
//!
//! Count **before** verifying. A read-then-count sequence
//! ([`raise_if_blocked`](AttemptThrottle::raise_if_blocked), verify, then
//! [`hit`](AttemptThrottle::hit)) lets a burst of concurrent requests all
//! read "not blocked" before any is counted.
//! [`reserve`](AttemptThrottle::reserve) takes the slot atomically and
//! refuses once the budget is spent; [`release`](AttemptThrottle::release)
//! gives it back when the attempt was not a failure.
//!
//! ```
//! use std::sync::Arc;
//! use tempest_rust_sdk::throttle::{AttemptThrottle, AttemptThrottleOptions, InMemoryThrottleBackend};
//!
//! # tokio::runtime::Builder::new_current_thread().build().unwrap().block_on(async {
//! let throttle = AttemptThrottle::new(
//!     Arc::new(InMemoryThrottleBackend::new()),
//!     5,
//!     900,
//!     AttemptThrottleOptions::default(),
//! )
//! .unwrap();
//! let status = throttle.reserve("login:ana", Default::default()).await.unwrap();
//! assert_eq!(status.attempts, 1);
//! throttle.reset("login:ana").await.unwrap();
//! # });
//! ```

use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, Mutex, PoisonError};

use axum::response::{IntoResponse, Response};

use crate::core::{BoxError, BoxFuture, Clock, monotonic_clock};
use crate::encoding::sha256_hex;
use crate::exceptions::{AppError, TooManyRequestsException};
use crate::python;

/// The async key-value verbs a throttle backend must serve.
///
/// The subset of Redis that [`AttemptThrottle`] calls, with Redis'
/// answers: `ttl` is `-2` for an absent key and `-1` for a key without a
/// TTL. [`InMemoryThrottleBackend`] serves it in-process; a Redis client
/// serves it by forwarding each verb.
pub trait ThrottleBackend: Send + Sync {
    /// Increment `name` atomically and return the new value. A new key
    /// starts at zero and carries no TTL.
    fn incr<'a>(&'a self, name: &'a str) -> BoxFuture<'a, Result<i64, BoxError>>;

    /// Set a TTL of `seconds` on `name`. An absent key stays absent.
    fn expire<'a>(&'a self, name: &'a str, seconds: u64) -> BoxFuture<'a, Result<(), BoxError>>;

    /// The seconds left on `name`: `-2` when absent, `-1` without a TTL.
    fn ttl<'a>(&'a self, name: &'a str) -> BoxFuture<'a, Result<i64, BoxError>>;

    /// The value at `name` as text, `None` when absent.
    fn get<'a>(&'a self, name: &'a str) -> BoxFuture<'a, Result<Option<String>, BoxError>>;

    /// Delete `name`, whether or not it exists.
    fn delete<'a>(&'a self, name: &'a str) -> BoxFuture<'a, Result<(), BoxError>>;

    /// Decrement `name` and return the new value, or `None` when the
    /// backend has no `decr`. Python's `getattr(backend, "decr", None)`:
    /// without it, [`AttemptThrottle::release`] keeps the slot spent.
    fn decr<'a>(&'a self, name: &'a str) -> Option<BoxFuture<'a, Result<i64, BoxError>>> {
        let _ = name;
        None
    }
}

/// The outcome of a throttle query.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ThrottleStatus {
    /// Attempts recorded in the current window.
    pub attempts: i64,
    /// Whether the attempt budget is exhausted.
    pub blocked: bool,
    /// Seconds until the window resets; `0` when not blocked.
    pub retry_after_seconds: u64,
}

impl ThrottleStatus {
    const EMPTY: Self = Self {
        attempts: 0,
        blocked: false,
        retry_after_seconds: 0,
    };
}

/// An invalid [`AttemptThrottle`] configuration: Python's `ValueError`,
/// with its message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThrottleConfigError(pub String);

impl fmt::Display for ThrottleConfigError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for ThrottleConfigError {}

/// Why a throttle operation failed.
#[derive(Debug)]
pub enum ThrottleError {
    /// The budget is spent: the error [`ThrottleRefusalOptions::exception`]
    /// built, a `429` by default.
    Throttled(Box<AppError>),
    /// The backend failed and the throttle is not `fail_open`.
    Backend(BoxError),
}

impl fmt::Display for ThrottleError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Throttled(error) => write!(formatter, "{error}"),
            Self::Backend(error) => write!(formatter, "throttle backend failed: {error}"),
        }
    }
}

impl std::error::Error for ThrottleError {}

impl From<ThrottleError> for AppError {
    /// The refusal as it is; a backend failure as a `500`, logged.
    fn from(error: ThrottleError) -> Self {
        match error {
            ThrottleError::Throttled(error) => *error,
            ThrottleError::Backend(error) => {
                tracing::error!(error = %error, "throttle backend failed");
                Self::default()
            }
        }
    }
}

impl IntoResponse for ThrottleError {
    fn into_response(self) -> Response {
        AppError::from(self).into_response()
    }
}

/// Builds the refusal of a spent budget from the message override and the
/// seconds to wait.
pub type ThrottleExceptionFactory = fn(Option<String>, u64) -> AppError;

fn too_many_requests(message: Option<String>, retry_after_seconds: u64) -> AppError {
    TooManyRequestsException {
        message,
        retry_after_seconds: Some(retry_after_seconds),
        ..TooManyRequestsException::default()
    }
    .into()
}

/// The keyword arguments of [`AttemptThrottle::reserve`] and
/// [`AttemptThrottle::raise_if_blocked`].
#[derive(Debug, Clone)]
pub struct ThrottleRefusalOptions {
    /// Overrides the refusal's message.
    pub message: Option<String>,
    /// Builds the refusal. Python's `exception` class: a subclass with its
    /// own `code` (`LOGIN_THROTTLED`) lets a client tell this `429` from
    /// any other. Defaults to [`TooManyRequestsException`].
    pub exception: ThrottleExceptionFactory,
}

impl Default for ThrottleRefusalOptions {
    fn default() -> Self {
        Self {
            message: None,
            exception: too_many_requests,
        }
    }
}

/// The optional keyword arguments of [`AttemptThrottle::new`].
#[derive(Debug, Clone)]
pub struct AttemptThrottleOptions {
    /// Key prefix, so several throttles share a backend. Default
    /// `"throttle"`.
    pub namespace: String,
    /// On a backend error, answer "allowed" instead of failing, so a cache
    /// outage does not lock every user out. Default `true`.
    pub fail_open: bool,
}

impl Default for AttemptThrottleOptions {
    fn default() -> Self {
        Self {
            namespace: "throttle".to_owned(),
            fail_open: true,
        }
    }
}

/// A fixed-window failure counter over an injected async backend.
#[derive(Clone)]
pub struct AttemptThrottle {
    backend: Arc<dyn ThrottleBackend>,
    /// Failures allowed before a key is blocked.
    pub max_attempts: i64,
    /// Window length, also the TTL set on the first failure.
    pub window_seconds: u64,
    namespace: String,
    fail_open: bool,
}

impl fmt::Debug for AttemptThrottle {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("AttemptThrottle")
            .field("max_attempts", &self.max_attempts)
            .field("window_seconds", &self.window_seconds)
            .field("namespace", &self.namespace)
            .field("fail_open", &self.fail_open)
            .finish_non_exhaustive()
    }
}

impl AttemptThrottle {
    /// A throttle allowing `max_attempts` failures per `window_seconds`.
    ///
    /// # Errors
    ///
    /// [`ThrottleConfigError`] when `max_attempts < 1` or
    /// `window_seconds == 0`, with Python's messages.
    pub fn new(
        backend: Arc<dyn ThrottleBackend>,
        max_attempts: i64,
        window_seconds: u64,
        options: AttemptThrottleOptions,
    ) -> Result<Self, ThrottleConfigError> {
        if max_attempts < 1 {
            return Err(ThrottleConfigError("max_attempts must be >= 1".to_owned()));
        }
        if window_seconds == 0 {
            return Err(ThrottleConfigError("window_seconds must be > 0".to_owned()));
        }
        Ok(Self {
            backend,
            max_attempts,
            window_seconds,
            namespace: options.namespace,
            fail_open: options.fail_open,
        })
    }

    fn key(&self, key: &str) -> String {
        format!("{}:{key}", self.namespace)
    }

    fn status_of(&self, attempts: i64, ttl: i64) -> ThrottleStatus {
        let blocked: bool = attempts >= self.max_attempts;
        let retry: u64 = u64::try_from(ttl)
            .ok()
            .filter(|seconds| *seconds > 0)
            .unwrap_or(self.window_seconds);
        ThrottleStatus {
            attempts,
            blocked,
            retry_after_seconds: if blocked { retry } else { 0 },
        }
    }

    fn degrade<T>(&self, error: BoxError, fallback: T) -> Result<T, ThrottleError> {
        if self.fail_open {
            Ok(fallback)
        } else {
            Err(ThrottleError::Backend(error))
        }
    }

    async fn read(&self, key: &str) -> Result<(i64, i64), BoxError> {
        let name: String = self.key(key);
        let attempts: i64 = match self.backend.get(&name).await? {
            Some(raw) => python::strip(&raw).parse::<i64>()?,
            None => 0,
        };
        let ttl: i64 = if attempts == 0 {
            0
        } else {
            self.backend.ttl(&name).await?
        };
        Ok((attempts, ttl))
    }

    async fn increment(&self, key: &str) -> Result<(i64, i64), BoxError> {
        let name: String = self.key(key);
        let attempts: i64 = self.backend.incr(&name).await?;
        if attempts == 1 {
            self.backend.expire(&name, self.window_seconds).await?;
        }
        let ttl: i64 = self.backend.ttl(&name).await?;
        Ok((attempts, ttl))
    }

    /// The current status of `key`, without changing it.
    ///
    /// # Errors
    ///
    /// [`ThrottleError::Backend`] when the backend fails and the throttle
    /// is not `fail_open`; with `fail_open`, an empty status instead.
    pub async fn status(&self, key: &str) -> Result<ThrottleStatus, ThrottleError> {
        match self.read(key).await {
            Ok((attempts, ttl)) => Ok(self.status_of(attempts, ttl)),
            Err(error) => self.degrade(error, ThrottleStatus::EMPTY),
        }
    }

    /// Record one failure for `key`; the first of a window sets the TTL.
    ///
    /// # Errors
    ///
    /// As [`status`](Self::status).
    pub async fn hit(&self, key: &str) -> Result<ThrottleStatus, ThrottleError> {
        match self.increment(key).await {
            Ok((attempts, ttl)) => Ok(self.status_of(attempts, ttl)),
            Err(error) => self.degrade(error, ThrottleStatus::EMPTY),
        }
    }

    /// Clear the counter of `key`, after a success.
    ///
    /// # Errors
    ///
    /// [`ThrottleError::Backend`] when the backend fails and the throttle
    /// is not `fail_open`.
    pub async fn reset(&self, key: &str) -> Result<(), ThrottleError> {
        match self.backend.delete(&self.key(key)).await {
            Ok(()) => Ok(()),
            Err(error) => self.degrade(error, ()),
        }
    }

    /// Take one attempt from `key`'s budget before verifying it.
    ///
    /// The increment is the check: each concurrent caller gets a distinct
    /// count, so at most `max_attempts` per window get past it. A refused
    /// reservation is counted too, so a key that keeps trying while
    /// blocked stays blocked until the window ends.
    ///
    /// # Errors
    ///
    /// [`ThrottleError::Throttled`] when the reservation exceeds
    /// `max_attempts`, carrying `Retry-After`; otherwise as
    /// [`status`](Self::status).
    pub async fn reserve(
        &self,
        key: &str,
        options: ThrottleRefusalOptions,
    ) -> Result<ThrottleStatus, ThrottleError> {
        let current: ThrottleStatus = self.hit(key).await?;
        if current.attempts > self.max_attempts {
            return Err(ThrottleError::Throttled(Box::new((options.exception)(
                options.message,
                current.retry_after_seconds,
            ))));
        }
        Ok(current)
    }

    /// Give back one slot taken by [`reserve`](Self::reserve).
    ///
    /// Decrements when the backend has `decr`. A counter that reaches zero
    /// or below, or a key that expired in between, is deleted rather than
    /// left without a TTL. Without `decr` the slot stays spent, which errs
    /// towards throttling.
    ///
    /// # Errors
    ///
    /// As [`reset`](Self::reset).
    pub async fn release(&self, key: &str) -> Result<(), ThrottleError> {
        let name: String = self.key(key);
        let Some(decrement) = self.backend.decr(&name) else {
            return Ok(());
        };
        let outcome: Result<(), BoxError> = async {
            if decrement.await? <= 0 {
                self.backend.delete(&name).await?;
            }
            Ok(())
        }
        .await;
        match outcome {
            Ok(()) => Ok(()),
            Err(error) => self.degrade(error, ()),
        }
    }

    /// Refuse when `key` is blocked; only **reads** the counter.
    ///
    /// Paired with a [`hit`](Self::hit) after a slow verification it does
    /// not bound concurrent attempts; use [`reserve`](Self::reserve).
    ///
    /// # Errors
    ///
    /// [`ThrottleError::Throttled`] when the budget is spent; otherwise as
    /// [`status`](Self::status).
    pub async fn raise_if_blocked(
        &self,
        key: &str,
        options: ThrottleRefusalOptions,
    ) -> Result<ThrottleStatus, ThrottleError> {
        let current: ThrottleStatus = self.status(key).await?;
        if current.blocked {
            return Err(ThrottleError::Throttled(Box::new((options.exception)(
                options.message,
                current.retry_after_seconds,
            ))));
        }
        Ok(current)
    }
}

/// The per-identifier login throttle key.
///
/// `"login:<sha256 of the stripped, lowercased identifier>"`: hashed so the
/// backend never stores the address, normalized so `Root@Example.com` and
/// `root@example.com` spend one budget.
///
/// ```
/// use tempest_rust_sdk::throttle::login_throttle_key;
///
/// assert_eq!(login_throttle_key(" Root@Example.com "), login_throttle_key("root@example.com"));
/// assert!(login_throttle_key("root@example.com").starts_with("login:"));
/// ```
#[must_use]
pub fn login_throttle_key(identifier: &str) -> String {
    format!(
        "login:{}",
        sha256_hex(&python::strip(identifier).to_lowercase())
    )
}

type Entry = (i64, Option<f64>);

/// A process-local [`ThrottleBackend`]: no Redis, no network.
///
/// One `(count, expires_at)` pair per key, with Redis' answers. The counter
/// lives in the process that served the request: with several workers the
/// budget an account reaches is `max_attempts * workers`. Correct for one
/// process, a dev server and tests; anything wider needs a shared backend.
///
/// Every `incr` first drops the entries whose TTL passed, so the map stays
/// bounded by the keys touched inside one window.
pub struct InMemoryThrottleBackend {
    clock: Clock,
    counters: Mutex<HashMap<String, Entry>>,
}

impl fmt::Debug for InMemoryThrottleBackend {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("InMemoryThrottleBackend")
            .finish_non_exhaustive()
    }
}

impl Default for InMemoryThrottleBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl InMemoryThrottleBackend {
    /// An empty backend on the monotonic clock.
    #[must_use]
    pub fn new() -> Self {
        Self::with_clock(monotonic_clock())
    }

    /// An empty backend reading the time from `clock`.
    #[must_use]
    pub fn with_clock(clock: Clock) -> Self {
        Self {
            clock,
            counters: Mutex::new(HashMap::new()),
        }
    }

    fn counters(&self) -> std::sync::MutexGuard<'_, HashMap<String, Entry>> {
        self.counters.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn live(counters: &mut HashMap<String, Entry>, name: &str, now: f64) -> Option<Entry> {
        let entry: Entry = *counters.get(name)?;
        if entry.1.is_some_and(|expires_at| expires_at <= now) {
            counters.remove(name);
            return None;
        }
        Some(entry)
    }

    fn step(&self, name: &str, delta: i64, evict: bool) -> i64 {
        let now: f64 = (self.clock)();
        let mut counters = self.counters();
        if evict {
            counters.retain(|_, (_, expires_at)| expires_at.is_none_or(|at| at > now));
        }
        let entry: Option<Entry> = Self::live(&mut counters, name, now);
        let count: i64 = entry.map_or(0, |(count, _)| count) + delta;
        counters.insert(name.to_owned(), (count, entry.and_then(|(_, at)| at)));
        count
    }
}

impl ThrottleBackend for InMemoryThrottleBackend {
    fn incr<'a>(&'a self, name: &'a str) -> BoxFuture<'a, Result<i64, BoxError>> {
        let count: i64 = self.step(name, 1, true);
        Box::pin(async move { Ok(count) })
    }

    fn expire<'a>(&'a self, name: &'a str, seconds: u64) -> BoxFuture<'a, Result<(), BoxError>> {
        let now: f64 = (self.clock)();
        let mut counters = self.counters();
        if let Some((count, _)) = Self::live(&mut counters, name, now) {
            #[expect(
                clippy::cast_precision_loss,
                reason = "a TTL in seconds fits an f64 exactly"
            )]
            let expires_at: f64 = now + seconds as f64;
            counters.insert(name.to_owned(), (count, Some(expires_at)));
        }
        Box::pin(async { Ok(()) })
    }

    fn ttl<'a>(&'a self, name: &'a str) -> BoxFuture<'a, Result<i64, BoxError>> {
        let now: f64 = (self.clock)();
        let mut counters = self.counters();
        let ttl: i64 = match Self::live(&mut counters, name, now) {
            None => -2,
            Some((_, None)) => -1,
            Some((_, Some(expires_at))) => {
                #[expect(
                    clippy::cast_possible_truncation,
                    reason = "the seconds left of a TTL set from a u64 fit an i64"
                )]
                let seconds: i64 = (expires_at - now).ceil() as i64;
                seconds
            }
        };
        Box::pin(async move { Ok(ttl) })
    }

    fn get<'a>(&'a self, name: &'a str) -> BoxFuture<'a, Result<Option<String>, BoxError>> {
        let now: f64 = (self.clock)();
        let mut counters = self.counters();
        let value: Option<String> =
            Self::live(&mut counters, name, now).map(|(count, _)| count.to_string());
        Box::pin(async move { Ok(value) })
    }

    fn delete<'a>(&'a self, name: &'a str) -> BoxFuture<'a, Result<(), BoxError>> {
        self.counters().remove(name);
        Box::pin(async { Ok(()) })
    }

    fn decr<'a>(&'a self, name: &'a str) -> Option<BoxFuture<'a, Result<i64, BoxError>>> {
        let count: i64 = self.step(name, -1, false);
        Some(Box::pin(async move { Ok(count) }))
    }
}
