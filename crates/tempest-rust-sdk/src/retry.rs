//! Retry policy and the loop that applies it to an async operation.
//!
//! Port of `tempest_fastapi_sdk.utils.retry`. [`RetryPolicy`] is the
//! backoff curve: how many tries and how long to wait between them. It is
//! not an HTTP idea: a broker connect on boot, a push dispatch and a
//! third-party call all want the same bounded exponential backoff, and only
//! the HTTP client reads [`RetryPolicy::retry_statuses`].
//!
//! [`async_retry`] runs an operation under that curve. Which failures count
//! as transient is the caller's decision (`is_transient`), and when the
//! budget runs out the **last** error is returned, never a wrapper.
//!
//! Always compiled, as the Python module needs no extra.
//!
//! ```
//! use std::num::NonZeroU32;
//! use tempest_rust_sdk::retry::{AsyncRetryOptions, RetryPolicy, async_retry};
//!
//! # tokio::runtime::Builder::new_current_thread().enable_time().build().unwrap().block_on(async {
//! let policy: RetryPolicy = RetryPolicy {
//!     max_attempts: NonZeroU32::new(5).unwrap(),
//!     backoff_initial_seconds: 0.001,
//!     ..RetryPolicy::default()
//! };
//! let mut calls: u32 = 0;
//! let result: Result<&str, std::io::Error> = async_retry(
//!     &policy,
//!     |error: &std::io::Error| error.kind() == std::io::ErrorKind::ConnectionRefused,
//!     &AsyncRetryOptions::named("connect"),
//!     || {
//!         calls += 1;
//!         let attempt: u32 = calls;
//!         async move {
//!             if attempt < 3 {
//!                 Err(std::io::ErrorKind::ConnectionRefused.into())
//!             } else {
//!                 Ok("connected")
//!             }
//!         }
//!     },
//! )
//! .await;
//! assert_eq!(result.unwrap(), "connected");
//! assert_eq!(calls, 3);
//! # });
//! ```

use std::collections::BTreeSet;
use std::fmt::{self, Display};
use std::future::Future;
use std::num::NonZeroU32;
use std::sync::Arc;
use std::time::Duration;

use crate::core::BoxFuture;

/// A sleep the retry loops await between attempts.
///
/// [`tokio_sleep`] by default. A test injects one that records the delay
/// and returns at once, so a backoff never waits for real time: Python's
/// tests patch `asyncio.sleep` for the same reason.
pub type Sleep = Arc<dyn Fn(Duration) -> BoxFuture<'static, ()> + Send + Sync>;

/// The default [`Sleep`]: `tokio::time::sleep`.
#[must_use]
pub fn tokio_sleep() -> Sleep {
    Arc::new(|delay: Duration| Box::pin(tokio::time::sleep(delay)))
}

/// A duration of `seconds`, as `asyncio.sleep` reads it: a negative or
/// `NaN` value is no wait, an infinite one the longest wait there is.
pub(crate) fn seconds(seconds: f64) -> Duration {
    Duration::try_from_secs_f64(seconds).unwrap_or(if seconds > 0.0 {
        Duration::MAX
    } else {
        Duration::ZERO
    })
}

/// Bounded exponential backoff for retried operations.
///
/// The first retry sleeps [`backoff_initial_seconds`](Self::backoff_initial_seconds);
/// each later one doubles the wait, capped at
/// [`backoff_max_seconds`](Self::backoff_max_seconds). Total tries are
/// bounded by [`max_attempts`](Self::max_attempts), the first one included.
#[derive(Debug, Clone, PartialEq)]
pub struct RetryPolicy {
    /// Total tries including the first. `1` disables retries; zero does not
    /// compile, where Python raises `ValueError` (or, in the HTTP client, an
    /// `AssertionError`).
    pub max_attempts: NonZeroU32,
    /// Sleep before the second attempt.
    pub backoff_initial_seconds: f64,
    /// Hard cap per sleep.
    pub backoff_max_seconds: f64,
    /// HTTP status codes worth retrying, read only by the HTTP client.
    /// Defaults to the common `5xx` plus `429`, which usually means "back
    /// off and try again".
    pub retry_statuses: BTreeSet<u16>,
    /// Whether the HTTP client retries a request whose response did not
    /// arrive within the read timeout. `true` suits a call the server
    /// answers quickly; turn it off for a call whose cost is the server's
    /// work (a model generation), where every retry starts that work again.
    /// A connect error is retried either way, since no work started.
    pub retry_on_read_timeout: bool,
}

impl Default for RetryPolicy {
    fn default() -> Self {
        Self {
            max_attempts: NonZeroU32::new(3).unwrap_or(NonZeroU32::MIN),
            backoff_initial_seconds: 0.5,
            backoff_max_seconds: 8.0,
            retry_statuses: BTreeSet::from([429, 500, 502, 503, 504]),
            retry_on_read_timeout: true,
        }
    }
}

impl RetryPolicy {
    /// The sleep, in seconds, after the failed attempt `attempt`.
    ///
    /// `backoff_initial_seconds * 2 ** max(0, attempt - 1)`, capped at
    /// `backoff_max_seconds`: attempts `0` and `1` both wait the initial
    /// backoff, as in Python.
    #[must_use]
    pub fn sleep_for(&self, attempt: u32) -> f64 {
        let exponent: i32 = i32::try_from(attempt.saturating_sub(1)).unwrap_or(i32::MAX);
        let wait: f64 = self.backoff_initial_seconds * 2f64.powi(exponent);
        wait.min(self.backoff_max_seconds)
    }

    /// Whether `status` is in [`retry_statuses`](Self::retry_statuses).
    #[must_use]
    pub fn retries_status(&self, status: u16) -> bool {
        self.retry_statuses.contains(&status)
    }
}

/// The keyword arguments of Python's `async_retry` besides the policy and
/// the exceptions: the operation's name in the log lines (Python's
/// `fn.__qualname__`) and the [`Sleep`].
#[derive(Clone)]
pub struct AsyncRetryOptions {
    /// Name written in the retry and give-up lines.
    pub name: String,
    /// What the loop awaits between attempts.
    pub sleep: Sleep,
}

impl AsyncRetryOptions {
    /// Options with `name` and the tokio sleep.
    #[must_use]
    pub fn named(name: &str) -> Self {
        Self {
            name: name.to_owned(),
            sleep: tokio_sleep(),
        }
    }
}

impl Default for AsyncRetryOptions {
    fn default() -> Self {
        Self::named("operation")
    }
}

impl fmt::Debug for AsyncRetryOptions {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("AsyncRetryOptions")
            .field("name", &self.name)
            .finish_non_exhaustive()
    }
}

/// Run `operation`, retrying the failures `is_transient` accepts with the
/// backoff of `policy`.
///
/// Python's `async_retry` decorator, applied at the call site. Each retry
/// logs one `WARN` (`async_retry: <name> failed on attempt 1/3 (<error>);
/// retrying in 0.50s`) and running out of attempts one `ERROR`
/// (`async_retry: <name> gave up after 3 attempts: <error>`), the lines
/// Python writes. A failure `is_transient` refuses is returned at once,
/// without consuming an attempt and without a log line.
///
/// # Errors
///
/// The last error, when every attempt failed, or the first one that is not
/// transient.
pub async fn async_retry<T, E, F, Fut, P>(
    policy: &RetryPolicy,
    is_transient: P,
    options: &AsyncRetryOptions,
    mut operation: F,
) -> Result<T, E>
where
    E: Display,
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<T, E>>,
    P: Fn(&E) -> bool,
{
    let max_attempts: u32 = policy.max_attempts.get();
    let mut attempt: u32 = 1;
    loop {
        let error: E = match operation().await {
            Ok(value) => return Ok(value),
            Err(error) if !is_transient(&error) => return Err(error),
            Err(error) => error,
        };
        if attempt == max_attempts {
            tracing::error!(
                "async_retry: {} gave up after {} attempts: {}",
                options.name,
                max_attempts,
                error
            );
            return Err(error);
        }
        let delay: f64 = policy.sleep_for(attempt);
        tracing::warn!(
            "async_retry: {} failed on attempt {}/{} ({}); retrying in {:.2}s",
            options.name,
            attempt,
            max_attempts,
            error,
            delay
        );
        (options.sleep)(seconds(delay)).await;
        attempt += 1;
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::{RetryPolicy, seconds};

    #[test]
    fn a_huge_attempt_saturates_at_the_cap() {
        let policy: RetryPolicy = RetryPolicy::default();
        assert!((policy.sleep_for(u32::MAX) - 8.0).abs() < f64::EPSILON);
    }

    #[test]
    fn odd_seconds_become_a_duration_like_asyncio_sleep() {
        assert_eq!(seconds(-1.0), Duration::ZERO);
        assert_eq!(seconds(f64::NAN), Duration::ZERO);
        assert_eq!(seconds(f64::INFINITY), Duration::MAX);
        assert_eq!(seconds(0.5), Duration::from_millis(500));
    }
}
