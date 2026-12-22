//! Shapes shared by the pluggable async backends: rate limit stores and
//! throttle backends.

use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, OnceLock};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use chrono::{DateTime, Utc};
use uuid::Uuid;

/// A boxed, `Send` future: what a pluggable backend method returns, so the
/// backend can live behind `Arc<dyn Trait>`.
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Any error a backend raises: a connection refused, a timeout, a bad
/// reply.
pub type BoxError = Box<dyn std::error::Error + Send + Sync>;

/// A zero-argument clock returning seconds as `f64`.
///
/// Python's `Callable[[], float]` (`time.monotonic` by default). Inject one
/// to make a window deterministic in tests.
///
/// ```
/// use std::sync::Arc;
/// use std::sync::atomic::{AtomicU64, Ordering};
/// use tempest_rust_sdk::Clock;
///
/// let now: Arc<AtomicU64> = Arc::new(AtomicU64::new(1000));
/// let reading: Arc<AtomicU64> = Arc::clone(&now);
/// let clock: Clock = Arc::new(move || reading.load(Ordering::SeqCst) as f64);
/// now.store(1060, Ordering::SeqCst);
/// assert_eq!(clock(), 1060.0);
/// ```
pub type Clock = Arc<dyn Fn() -> f64 + Send + Sync>;

/// The default [`Clock`]: seconds since the first reading in this process,
/// on the monotonic clock. Python's `time.monotonic`, whose origin is also
/// arbitrary.
#[must_use]
pub fn monotonic() -> f64 {
    static ORIGIN: OnceLock<Instant> = OnceLock::new();
    ORIGIN.get_or_init(Instant::now).elapsed().as_secs_f64()
}

/// Seconds since the Unix epoch, on the wall clock: Python's `time.time`.
#[must_use]
pub fn unix_time() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0.0, |elapsed| elapsed.as_secs_f64())
}

/// A clock returning the current UTC instant: Python's `utcnow`.
///
/// Inject one into the session stores, the outbox relay or the event store
/// to make time deterministic in tests.
pub type UtcClock = Arc<dyn Fn() -> DateTime<Utc> + Send + Sync>;

/// The default [`UtcClock`]: the system clock.
#[must_use]
pub fn utc_clock() -> UtcClock {
    Arc::new(Utc::now)
}

/// Draws the id of each new row: Python's `uuid4`, injectable so a test
/// pins the ids.
pub type UuidFactory = Arc<dyn Fn() -> Uuid + Send + Sync>;

/// [`unix_time`] as a [`Clock`].
#[cfg(any(feature = "api", feature = "http", feature = "geo"))]
pub(crate) fn unix_clock() -> Clock {
    Arc::new(unix_time)
}

/// [`monotonic`] as a [`Clock`].
pub(crate) fn monotonic_clock() -> Clock {
    Arc::new(monotonic)
}

#[cfg(test)]
mod tests {
    use super::monotonic;

    #[test]
    fn the_monotonic_clock_never_goes_back() {
        let first: f64 = monotonic();
        let second: f64 = monotonic();
        assert!(second >= first);
    }
}
