//! Stop long work when the user cancels it: Python's
//! `tempest_fastapi_sdk.tasks.cancellation`.

use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use crate::core::{BoxError, BoxFuture};

/// Seconds between two cancellation checks: `DEFAULT_POLL_SECONDS`.
pub const DEFAULT_POLL_SECONDS: f64 = 2.0;

/// The work was cancelled, or taken over, before it finished: Python's
/// `StageInterruptedError`.
///
/// Nothing went wrong: the handler should return quietly, without marking
/// anything failed or writing a partial result.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct StageInterruptedError;

impl std::fmt::Display for StageInterruptedError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("StageInterruptedError")
    }
}

impl std::error::Error for StageInterruptedError {}

/// How [`run_cancellable`] ended without the work's value.
#[derive(Debug)]
pub enum CancellableError<E> {
    /// The predicate said to stop; the work was dropped (cancelled).
    Interrupted(StageInterruptedError),
    /// `poll_seconds` was not positive: Python's `ValueError`.
    InvalidPoll,
    /// The work itself failed.
    Work(E),
}

impl<E: std::fmt::Display> std::fmt::Display for CancellableError<E> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Interrupted(error) => write!(formatter, "{error}"),
            Self::InvalidPoll => formatter.write_str("poll_seconds must be positive"),
            Self::Work(error) => write!(formatter, "{error}"),
        }
    }
}

impl<E: std::fmt::Debug + std::fmt::Display> std::error::Error for CancellableError<E> {}

/// A cancellation predicate: `true` means stop. An `Err` (a database blip)
/// skips that round instead of stopping the work.
pub type Interrupted = Arc<dyn Fn() -> BoxFuture<'static, Result<bool, BoxError>> + Send + Sync>;

/// Sets the stop event when [`run_cancellable`] leaves without the work's
/// value: interrupted, or itself dropped mid-poll (a worker shutting down).
struct StopOnDrop(Option<Arc<AtomicBool>>);

impl Drop for StopOnDrop {
    fn drop(&mut self) {
        if let Some(event) = &self.0 {
            event.store(true, Ordering::SeqCst);
        }
    }
}

/// Run `work`, dropping it as soon as `interrupted` says to: Python's
/// `run_cancellable`.
///
/// Waits `poll_seconds` for the work, then asks the predicate, and so on.
/// A predicate error is logged and the next round retries. `stop_event`,
/// when given, is set before the work is dropped, for work running on a
/// thread that watches it.
///
/// # Errors
///
/// [`CancellableError::Interrupted`] when the predicate said to stop,
/// [`CancellableError::InvalidPoll`] for a `poll_seconds` that is not
/// positive (the work is never started), [`CancellableError::Work`] with
/// the work's own error.
pub async fn run_cancellable<T, E, W>(
    work: W,
    interrupted: Interrupted,
    poll_seconds: f64,
    stop_event: Option<Arc<AtomicBool>>,
) -> Result<T, CancellableError<E>>
where
    W: Future<Output = Result<T, E>>,
{
    if poll_seconds.is_nan() || poll_seconds <= 0.0 {
        return Err(CancellableError::InvalidPoll);
    }
    let poll: Duration = Duration::try_from_secs_f64(poll_seconds).unwrap_or(Duration::MAX);
    let mut work = std::pin::pin!(work);
    let mut guard: StopOnDrop = StopOnDrop(stop_event);
    loop {
        if let Ok(outcome) = tokio::time::timeout(poll, work.as_mut()).await {
            guard.0 = None;
            return outcome.map_err(CancellableError::Work);
        }
        match interrupted().await {
            Ok(true) => {
                return Err(CancellableError::Interrupted(StageInterruptedError));
            }
            Ok(false) => {}
            Err(error) => {
                tracing::warn!("Cancellation check failed; work continues: {error}");
            }
        }
    }
}
