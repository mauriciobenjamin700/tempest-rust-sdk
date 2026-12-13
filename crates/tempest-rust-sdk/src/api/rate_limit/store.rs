//! Rate limit counter stores and the headers and details of a decision.

use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::sync::{Arc, Mutex, PoisonError};

use crate::core::{BoxError, BoxFuture, Clock, monotonic_clock};
use crate::exceptions::Details;
use crate::python;

/// The outcome of one rate limit check.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RateLimitResult {
    /// The request fits under the limit.
    pub allowed: bool,
    /// Requests still allowed in the window; `0` when refused.
    pub remaining: u64,
    /// Seconds to wait before retrying; `0` when allowed, at least `1`
    /// when refused.
    pub retry_after: u64,
}

/// A backend that counts hits per key inside a sliding window.
///
/// Implement it for a shared backend (Redis, a database); the method
/// returns a boxed future so the store can live behind `Arc<dyn
/// RateLimitStore>`.
pub trait RateLimitStore: Send + Sync {
    /// Register one hit for `key` and report whether it is allowed.
    fn hit<'a>(
        &'a self,
        key: &'a str,
        max_requests: u64,
        window_seconds: f64,
    ) -> BoxFuture<'a, Result<RateLimitResult, BoxError>>;
}

/// An in-process sliding-window store: one timestamp log per key.
///
/// State lives in this process only, which is correct for a single worker
/// (dev, or one process behind the proxy). With several replicas every
/// worker counts its own share; implement [`RateLimitStore`] over a shared
/// backend there.
pub struct MemoryRateLimitStore {
    clock: Clock,
    buckets: Mutex<HashMap<String, VecDeque<f64>>>,
}

impl fmt::Debug for MemoryRateLimitStore {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("MemoryRateLimitStore")
            .finish_non_exhaustive()
    }
}

impl Default for MemoryRateLimitStore {
    fn default() -> Self {
        Self::new()
    }
}

impl MemoryRateLimitStore {
    /// An empty store on the monotonic clock.
    #[must_use]
    pub fn new() -> Self {
        Self::with_clock(monotonic_clock())
    }

    /// An empty store reading the time from `clock`, so a test moves the
    /// window by hand.
    #[must_use]
    pub fn with_clock(clock: Clock) -> Self {
        Self {
            clock,
            buckets: Mutex::new(HashMap::new()),
        }
    }

    fn decide(&self, key: &str, max_requests: u64, window_seconds: f64) -> RateLimitResult {
        let now: f64 = (self.clock)();
        let mut buckets = self.buckets.lock().unwrap_or_else(PoisonError::into_inner);
        let bucket: &mut VecDeque<f64> = buckets.entry(key.to_owned()).or_default();
        let cutoff: f64 = now - window_seconds;
        while bucket.front().is_some_and(|oldest| *oldest < cutoff) {
            bucket.pop_front();
        }
        let count: u64 = u64::try_from(bucket.len()).unwrap_or(u64::MAX);
        if count >= max_requests {
            let oldest: f64 = bucket.front().copied().unwrap_or(now);
            #[expect(
                clippy::cast_possible_truncation,
                clippy::cast_sign_loss,
                reason = "the ceiling is clamped to at least 1 and bounded by the window"
            )]
            let retry_after: u64 = (oldest + window_seconds - now).ceil().max(1.0) as u64;
            return RateLimitResult {
                allowed: false,
                remaining: 0,
                retry_after,
            };
        }
        bucket.push_back(now);
        RateLimitResult {
            allowed: true,
            remaining: max_requests - count - 1,
            retry_after: 0,
        }
    }
}

impl RateLimitStore for MemoryRateLimitStore {
    fn hit<'a>(
        &'a self,
        key: &'a str,
        max_requests: u64,
        window_seconds: f64,
    ) -> BoxFuture<'a, Result<RateLimitResult, BoxError>> {
        let result: RateLimitResult = self.decide(key, max_requests, window_seconds);
        Box::pin(async move { Ok(result) })
    }
}

/// Wrap a store so that an outage lets requests through.
///
/// Without it a failing store answers `500`: a limiter that cannot count
/// cannot protect. For some endpoints that is backwards: an
/// error-reporting endpoint loses the reports exactly when the incident
/// happens. This wrapper makes the trade explicit at the call site, and
/// logs every failure at `WARN` with the key, so "the ceiling is not being
/// enforced" stays visible.
pub struct FailOpenRateLimitStore {
    /// The store doing the real counting.
    pub inner: Arc<dyn RateLimitStore>,
}

impl fmt::Debug for FailOpenRateLimitStore {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("FailOpenRateLimitStore")
            .finish_non_exhaustive()
    }
}

impl FailOpenRateLimitStore {
    /// Guard `inner`.
    #[must_use]
    pub fn new(inner: Arc<dyn RateLimitStore>) -> Self {
        Self { inner }
    }
}

impl RateLimitStore for FailOpenRateLimitStore {
    fn hit<'a>(
        &'a self,
        key: &'a str,
        max_requests: u64,
        window_seconds: f64,
    ) -> BoxFuture<'a, Result<RateLimitResult, BoxError>> {
        Box::pin(async move {
            match self.inner.hit(key, max_requests, window_seconds).await {
                Ok(result) => Ok(result),
                Err(error) => {
                    tracing::warn!(
                        "Rate limit not enforced for {}: counter store failed ({error})",
                        python::repr_str(key),
                    );
                    Ok(RateLimitResult {
                        allowed: true,
                        remaining: max_requests.saturating_sub(1),
                        retry_after: 0,
                    })
                }
            }
        })
    }
}

/// An invalid rate limit configuration: Python's `ValueError`, with its
/// message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RateLimitConfigError(pub String);

impl fmt::Display for RateLimitConfigError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for RateLimitConfigError {}

/// Reject a ceiling under one request or a window that is not a finite
/// positive number.
pub(crate) fn validate_window(
    max_requests: u64,
    window_seconds: f64,
) -> Result<(), RateLimitConfigError> {
    if max_requests < 1 {
        return Err(RateLimitConfigError(
            "max_requests must be a finite number >= 1".to_owned(),
        ));
    }
    if !window_seconds.is_finite() || window_seconds <= 0.0 {
        return Err(RateLimitConfigError(
            "window_seconds must be a finite number > 0".to_owned(),
        ));
    }
    Ok(())
}

/// Which of the advertised headers a limiter writes.
#[derive(Debug, Clone, Copy)]
pub(crate) struct HeaderSwitches {
    pub(crate) limit_headers: bool,
    pub(crate) retry_after_header: bool,
}

/// The `RateLimit-*` / `Retry-After` headers of a decision, shared by the
/// middleware and the route layer so both advertise a limit alike.
pub(crate) fn rate_limit_headers(
    limit: u64,
    remaining: u64,
    reset: Option<u64>,
    retry_after: Option<u64>,
    switches: HeaderSwitches,
) -> Vec<(String, String)> {
    let mut headers: Vec<(String, String)> = Vec::new();
    if switches.limit_headers {
        headers.push(("RateLimit-Limit".to_owned(), limit.to_string()));
        headers.push(("RateLimit-Remaining".to_owned(), remaining.to_string()));
        if let Some(reset) = reset {
            headers.push(("RateLimit-Reset".to_owned(), reset.to_string()));
        }
    }
    if switches.retry_after_header
        && let Some(retry_after) = retry_after
    {
        headers.push(("Retry-After".to_owned(), retry_after.to_string()));
    }
    headers
}

/// The `details` of the `429` envelope.
pub(crate) fn rate_limit_details(retry_after: u64, limit: u64) -> Details {
    let mut details: Details = Details::new();
    details.insert("retry_after_seconds".to_owned(), retry_after.into());
    details.insert("limit".to_owned(), limit.into());
    details
}

#[cfg(test)]
mod tests {
    use super::validate_window;

    #[test]
    fn a_nan_window_is_refused() {
        assert!(validate_window(1, f64::NAN).is_err());
        assert!(validate_window(1, f64::MIN_POSITIVE).is_ok());
    }
}
