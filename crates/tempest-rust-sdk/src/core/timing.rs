//! Per-layer execution timing: the Python `core.timing`.

use std::cell::RefCell;
use std::fmt;
use std::future::Future;
use std::time::Instant;

use tracing::Level;

#[cfg(feature = "otel")]
use super::otel::TimedSpan;
#[cfg(not(feature = "otel"))]
use noop::TimedSpan;

/// The `logger` of every timing line by default.
pub const DEFAULT_TIMING_LOGGER: &str = "tempest.timing";

tokio::task_local! {
    static LAYER_TIMINGS: RefCell<Vec<(String, f64)>>;
}

/// Run `future` with a fresh per-request layer accumulator bound, and
/// return its output with what was recorded, in first-recorded order.
///
/// The Python `start_layer_timings` / `clear_layer_timings` pair, as a
/// scope: [`AccessLogMiddleware`](crate::api::AccessLogMiddleware) with
/// `include_layer_timings` binds it around each request.
///
/// ```
/// use tempest_rust_sdk::core::{record_layer_timing, with_layer_timings};
///
/// # tokio::runtime::Builder::new_current_thread().build().unwrap().block_on(async {
/// let ((), timings) = with_layer_timings(async {
///     record_layer_timing("service", 1.5);
///     record_layer_timing("repository", 0.5);
///     record_layer_timing("service", 1.0);
/// })
/// .await;
/// assert_eq!(timings, vec![("service".to_owned(), 2.5), ("repository".to_owned(), 0.5)]);
/// # });
/// ```
pub async fn with_layer_timings<F: Future>(future: F) -> (F::Output, Vec<(String, f64)>) {
    LAYER_TIMINGS
        .scope(RefCell::new(Vec::new()), async move {
            let output: F::Output = future.await;
            let timings: Vec<(String, f64)> = LAYER_TIMINGS.with(|cell| cell.borrow().clone());
            (output, timings)
        })
        .await
}

/// Add `duration_ms` to `layer` in the active accumulator.
///
/// Does nothing outside [`with_layer_timings`], as in Python.
pub fn record_layer_timing(layer: &str, duration_ms: f64) {
    let _ = LAYER_TIMINGS.try_with(|cell| {
        let mut timings = cell.borrow_mut();
        if let Some(entry) = timings.iter_mut().find(|(name, _)| name == layer) {
            entry.1 += duration_ms;
        } else {
            timings.push((layer.to_owned(), duration_ms));
        }
    });
}

/// A snapshot of the active accumulator, or `None` outside
/// [`with_layer_timings`].
#[must_use]
pub fn get_layer_timings() -> Option<Vec<(String, f64)>> {
    LAYER_TIMINGS.try_with(|cell| cell.borrow().clone()).ok()
}

/// [`Timed::new`] was given a blank layer or a negative threshold.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TimingConfigError(pub String);

impl fmt::Display for TimingConfigError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for TimingConfigError {}

/// Time a layer's operation and log it: the Python `@timed`.
///
/// [`run`](Self::run) measures a future that returns a `Result`, adds the
/// duration to the request's accumulator (see [`with_layer_timings`]) and
/// logs `"<layer>.<op> <outcome> <ms>ms"` with the fields `layer`, `op`,
/// `duration_ms` (rounded to 3 places), `outcome` (`"ok"` or `"error"`)
/// and, on `Err`, `error` with the error type's name. A success faster
/// than the threshold is recorded but not logged; an error always is.
///
/// With the `otel` feature, [`run`](Self::run) also opens an OpenTelemetry
/// span `"<layer>.<op>"` (scope `tempest.timing`, attributes
/// `tempest.layer` and `tempest.op`) as a child of the current one. The log
/// line is written inside it, so it carries the span's `trace_id` and
/// `span_id`; an `Err` adds an `exception` event and the `ERROR` status
/// `"<type>: <message>"`.
///
/// ```
/// use tempest_rust_sdk::core::Timed;
///
/// # tokio::runtime::Builder::new_current_thread().build().unwrap().block_on(async {
/// let timed: Timed = Timed::new("service").unwrap().threshold_ms(5.0).unwrap();
/// let total: Result<u64, std::io::Error> = timed.run("count", async { Ok(3) }).await;
/// assert_eq!(total.unwrap(), 3);
/// # });
/// ```
#[derive(Debug, Clone)]
pub struct Timed {
    layer: String,
    threshold_ms: f64,
    level: Level,
    error_level: Level,
    logger_name: String,
}

impl Timed {
    /// Time operations of `layer` (`"controller"`, `"service"`,
    /// `"repository"`, ...), logging every call at `INFO` and errors at
    /// `ERROR` under `tempest.timing`.
    ///
    /// # Errors
    ///
    /// [`TimingConfigError`] when `layer` is blank after trimming.
    pub fn new(layer: &str) -> Result<Self, TimingConfigError> {
        let cleaned: &str = crate::python::strip(layer);
        if cleaned.is_empty() {
            return Err(TimingConfigError(
                "layer must be a non-empty string".to_owned(),
            ));
        }
        Ok(Self {
            layer: cleaned.to_owned(),
            threshold_ms: 0.0,
            level: Level::INFO,
            error_level: Level::ERROR,
            logger_name: DEFAULT_TIMING_LOGGER.to_owned(),
        })
    }

    /// Log a success only when it took at least `threshold_ms`.
    ///
    /// # Errors
    ///
    /// [`TimingConfigError`] when `threshold_ms` is negative.
    pub fn threshold_ms(mut self, threshold_ms: f64) -> Result<Self, TimingConfigError> {
        if threshold_ms < 0.0 {
            return Err(TimingConfigError("threshold_ms must be >= 0".to_owned()));
        }
        self.threshold_ms = threshold_ms;
        Ok(self)
    }

    /// The level of a logged success.
    #[must_use]
    pub const fn level(mut self, level: Level) -> Self {
        self.level = level;
        self
    }

    /// The level of a failure.
    #[must_use]
    pub const fn error_level(mut self, level: Level) -> Self {
        self.error_level = level;
        self
    }

    /// The `logger` key of the lines. The `tracing` target stays
    /// `tempest.timing`, as for the access log.
    #[must_use]
    pub fn logger_name(mut self, logger_name: &str) -> Self {
        logger_name.clone_into(&mut self.logger_name);
        self
    }

    /// Run `future` as the operation `op` and record it.
    ///
    /// The error's [`Display`](fmt::Display) is the `exception.message` of
    /// the span (feature `otel`), Python's `str(exc)`.
    ///
    /// # Errors
    ///
    /// The future's own error, unchanged.
    pub async fn run<T, E, F>(&self, op: &str, future: F) -> Result<T, E>
    where
        F: Future<Output = Result<T, E>>,
        E: fmt::Display,
    {
        let span: TimedSpan = TimedSpan::start(&self.layer, op);
        let started: Instant = Instant::now();
        let result: Result<T, E> = span.instrument(future).await;
        let elapsed_ms: f64 = started.elapsed().as_secs_f64() * 1000.0;
        let error: Option<&str> = result.as_ref().err().map(|_| short_type_name::<E>());
        if let Err(failure) = &result {
            span.fail(short_type_name::<E>(), &failure.to_string());
        }
        span.in_scope(|| self.record(op, elapsed_ms, error));
        span.end();
        result
    }

    /// Record an operation measured elsewhere: add `elapsed_ms` to the
    /// accumulator and log it, as [`run`](Self::run) does. `error` is the
    /// error name of a failed call. No span is opened: the operation
    /// already happened.
    pub fn record(&self, op: &str, elapsed_ms: f64, error: Option<&str>) {
        record_layer_timing(&self.layer, elapsed_ms);
        if error.is_none() && elapsed_ms < self.threshold_ms {
            return;
        }
        let outcome: &str = if error.is_some() { "error" } else { "ok" };
        let message: String = format!("{}.{op} {outcome} {elapsed_ms:.1}ms", self.layer);
        let duration_ms: f64 = round_to(elapsed_ms, 3);
        let level: Level = if error.is_some() {
            self.error_level
        } else {
            self.level
        };
        macro_rules! timing_event {
            ($level:expr) => {
                tracing::event!(
                    target: "tempest.timing",
                    $level,
                    logger = self.logger_name.as_str(),
                    layer = self.layer.as_str(),
                    op = op,
                    duration_ms = duration_ms,
                    outcome = outcome,
                    error = error,
                    "{message}"
                )
            };
        }
        match level {
            Level::TRACE => timing_event!(Level::TRACE),
            Level::DEBUG => timing_event!(Level::DEBUG),
            Level::INFO => timing_event!(Level::INFO),
            Level::WARN => timing_event!(Level::WARN),
            Level::ERROR => timing_event!(Level::ERROR),
        }
    }
}

#[cfg(not(feature = "otel"))]
mod noop {
    use std::future::Future;

    /// Without the `otel` feature a timed call opens no span.
    pub(crate) struct TimedSpan;

    impl TimedSpan {
        pub(crate) const fn start(_layer: &str, _op: &str) -> Self {
            Self
        }

        pub(crate) const fn instrument<F: Future>(&self, future: F) -> F {
            future
        }

        pub(crate) const fn fail(&self, _type_name: &str, _message: &str) {}

        pub(crate) fn in_scope<R>(&self, body: impl FnOnce() -> R) -> R {
            body()
        }

        pub(crate) const fn end(self) {}
    }
}

/// Python's `round(value, digits)`: the correctly rounded decimal, ties to
/// even, read back as a float.
pub(crate) fn round_to(value: f64, digits: usize) -> f64 {
    format!("{value:.digits$}").parse().unwrap_or(value)
}

pub(crate) fn short_type_name<T>() -> &'static str {
    let full: &'static str = std::any::type_name::<T>();
    let base: &'static str = full.split('<').next().unwrap_or(full);
    base.rsplit("::").next().unwrap_or(base)
}

#[cfg(test)]
mod tests {
    use super::{Timed, round_to};

    #[test]
    fn round_to_is_python_round() {
        assert!((round_to(0.0625, 3) - 0.062).abs() < f64::EPSILON);
        assert!((round_to(1.23456, 3) - 1.235).abs() < f64::EPSILON);
        assert!((round_to(2.0, 3) - 2.0).abs() < f64::EPSILON);
    }

    #[test]
    fn the_arguments_are_checked_as_in_python() {
        assert_eq!(
            Timed::new("  ").expect_err("blank").0,
            "layer must be a non-empty string"
        );
        assert_eq!(
            Timed::new(" service ")
                .expect("layer")
                .threshold_ms(-1.0)
                .expect_err("negative")
                .0,
            "threshold_ms must be >= 0"
        );
    }
}
