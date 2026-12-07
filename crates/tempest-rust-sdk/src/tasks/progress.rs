//! A percentage for work that has none of its own: Python's
//! `tempest_fastapi_sdk.tasks.progress`.
//!
//! The caller measures its phases once ([`Phase`]), the plan normalises the
//! weights ([`PhasePlan`]), and [`ProgressTracker`] interpolates inside the
//! running phase, never claiming a phase is done before it is.

use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use indexmap::IndexMap;
use uuid::Uuid;

use super::cancellation::{CancellableError, DEFAULT_POLL_SECONDS, Interrupted, run_cancellable};
use super::error::TaskQueueError;
use crate::core::{BoxError, BoxFuture, Clock, monotonic};

/// One measured step of a longer job: Python's `Phase`.
#[derive(Debug, Clone, PartialEq)]
pub struct Phase {
    /// What the step is called.
    pub name: String,
    /// Its share of the job, relative to the other phases.
    pub weight: f64,
    /// Median seconds it takes; `0.0` means unmeasured (no interpolation).
    pub seconds: f64,
    /// Seconds each thousand characters of input add.
    pub seconds_per_kilochar: f64,
}

impl Phase {
    /// A phase with a weight and no measured duration.
    #[must_use]
    pub fn new(name: impl Into<String>, weight: f64) -> Self {
        Self {
            name: name.into(),
            weight,
            seconds: 0.0,
            seconds_per_kilochar: 0.0,
        }
    }

    /// The same phase with its median duration.
    #[must_use]
    pub fn seconds(mut self, seconds: f64) -> Self {
        self.seconds = seconds;
        self
    }

    /// The same phase with its fitted slope per thousand characters.
    #[must_use]
    pub fn seconds_per_kilochar(mut self, slope: f64) -> Self {
        self.seconds_per_kilochar = slope;
        self
    }
}

/// Measured phases turned into the fraction to write: Python's `PhasePlan`.
#[derive(Debug, Clone, PartialEq)]
pub struct PhasePlan {
    ceiling_margin: f64,
    phases: Vec<Phase>,
    bounds: IndexMap<String, (f64, f64)>,
}

/// Default share of a phase's span the interpolation may reach.
pub const DEFAULT_CEILING_MARGIN: f64 = 0.95;

impl PhasePlan {
    /// A plan over `phases`, in run order.
    ///
    /// # Errors
    ///
    /// [`TaskQueueError::Value`] with Python's message when there are no
    /// phases, a name repeats, a weight is not positive, or
    /// `ceiling_margin` is outside `(0, 1]`.
    pub fn new(phases: Vec<Phase>, ceiling_margin: f64) -> Result<Self, TaskQueueError> {
        if phases.is_empty() {
            return Err(TaskQueueError::value("a plan needs at least one phase"));
        }
        let mut seen: std::collections::HashSet<&str> = std::collections::HashSet::new();
        if !phases.iter().all(|phase| seen.insert(phase.name.as_str())) {
            return Err(TaskQueueError::value("phase names must be unique"));
        }
        if phases
            .iter()
            .any(|phase| phase.weight.is_nan() || phase.weight <= 0.0)
        {
            return Err(TaskQueueError::value("every phase weight must be positive"));
        }
        if ceiling_margin.is_nan() || ceiling_margin <= 0.0 || ceiling_margin > 1.0 {
            return Err(TaskQueueError::value(
                "ceiling_margin must be within (0, 1]",
            ));
        }
        let total: f64 = python_sum(phases.iter().map(|phase| phase.weight));
        let mut bounds: IndexMap<String, (f64, f64)> = IndexMap::with_capacity(phases.len());
        let mut floor: f64 = 0.0;
        for phase in &phases {
            let ceiling: f64 = floor + phase.weight / total;
            bounds.insert(phase.name.clone(), (floor, ceiling));
            floor = ceiling;
        }
        Ok(Self {
            ceiling_margin,
            phases,
            bounds,
        })
    }

    /// A plan straight from a measurement run: each median is both weight
    /// and expected duration. Python's `from_seconds`.
    ///
    /// # Errors
    ///
    /// As [`new`](Self::new); a median that is not positive is a weight
    /// that is not positive.
    pub fn from_seconds(
        medians: &[(&str, f64)],
        per_kilochar: &[(&str, f64)],
        ceiling_margin: f64,
    ) -> Result<Self, TaskQueueError> {
        let phases: Vec<Phase> = medians
            .iter()
            .map(|(name, seconds)| {
                let slope: f64 = per_kilochar
                    .iter()
                    .find(|(slope_name, _)| slope_name == name)
                    .map_or(0.0, |(_, slope)| *slope);
                Phase::new(*name, *seconds)
                    .seconds(*seconds)
                    .seconds_per_kilochar(slope)
            })
            .collect();
        Self::new(phases, ceiling_margin)
    }

    /// How far into a phase's span the interpolation may climb.
    #[must_use]
    pub fn ceiling_margin(&self) -> f64 {
        self.ceiling_margin
    }

    /// The phase names, in order.
    #[must_use]
    pub fn names(&self) -> Vec<&str> {
        self.phases
            .iter()
            .map(|phase| phase.name.as_str())
            .collect()
    }

    /// Where `phase` starts and ends on the bar; `None` for an unknown
    /// phase (Python's `KeyError`).
    #[must_use]
    pub fn bounds(&self, phase: &str) -> Option<(f64, f64)> {
        self.bounds.get(phase).copied()
    }

    /// Seconds `phase` should take for an input of `size` characters;
    /// `None` for an unknown phase.
    #[must_use]
    pub fn expected(&self, phase: &str, size: Option<f64>) -> Option<f64> {
        let measured: &Phase = self
            .phases
            .iter()
            .find(|candidate| candidate.name == phase)?;
        Some(match size {
            Some(size) if measured.seconds_per_kilochar > 0.0 => {
                measured.seconds + measured.seconds_per_kilochar * size / 1000.0
            }
            _ => measured.seconds,
        })
    }

    /// The fraction of the whole job to write now: Python's `fraction`.
    ///
    /// `done`, a real count of the phase, wins and may reach the phase
    /// ceiling; otherwise `elapsed` over the expected duration, capped at
    /// [`ceiling_margin`](Self::ceiling_margin) of the span. `None` for an
    /// unknown phase.
    #[must_use]
    pub fn fraction(
        &self,
        phase: &str,
        elapsed: f64,
        size: Option<f64>,
        done: Option<f64>,
    ) -> Option<f64> {
        let (floor, ceiling) = self.bounds(phase)?;
        let span: f64 = ceiling - floor;
        if let Some(done) = done {
            return Some(floor + span * done.clamp(0.0, 1.0));
        }
        let expected: f64 = self.expected(phase, size)?;
        if expected <= 0.0 || elapsed <= 0.0 {
            return Some(floor);
        }
        let share: f64 = (elapsed / expected).min(1.0) * self.ceiling_margin;
        Some(floor + span * share)
    }
}

/// What a tracker needs from a job store: Python's `ProgressSink`.
pub trait ProgressSink: Send + Sync {
    /// Move the recorded progress forward; whether the row moved.
    fn report_progress<'a>(
        &'a self,
        job_id: Uuid,
        progress: f64,
        stage: Option<&'a str>,
    ) -> BoxFuture<'a, Result<bool, BoxError>>;

    /// Whether the user stopped the job (or it is gone).
    fn is_cancelled(&self, job_id: Uuid) -> BoxFuture<'_, Result<bool, BoxError>>;
}

/// Runs a job's phases, writing how far each has got: Python's
/// `ProgressTracker`.
#[derive(Clone)]
pub struct ProgressTracker {
    plan: PhasePlan,
    interval: f64,
    sink: Arc<dyn ProgressSink>,
    job_id: Uuid,
    clock: Clock,
}

impl std::fmt::Debug for ProgressTracker {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ProgressTracker")
            .field("plan", &self.plan)
            .field("interval", &self.interval)
            .field("job_id", &self.job_id)
            .finish_non_exhaustive()
    }
}

impl ProgressTracker {
    /// A tracker of `job_id` over `plan`, ticking every
    /// [`DEFAULT_POLL_SECONDS`] on the monotonic clock.
    #[must_use]
    pub fn new(sink: Arc<dyn ProgressSink>, job_id: Uuid, plan: PhasePlan) -> Self {
        Self {
            plan,
            interval: DEFAULT_POLL_SECONDS,
            sink,
            job_id,
            clock: Arc::new(monotonic),
        }
    }

    /// The same tracker ticking every `interval` seconds.
    #[must_use]
    pub fn with_interval(mut self, interval: f64) -> Self {
        self.interval = interval;
        self
    }

    /// The same tracker on another clock, so a test need not wait.
    #[must_use]
    pub fn with_clock(mut self, clock: Clock) -> Self {
        self.clock = clock;
        self
    }

    /// The plan being followed.
    #[must_use]
    pub fn plan(&self) -> &PhasePlan {
        &self.plan
    }

    /// Announce `phase` at its floor.
    ///
    /// # Errors
    ///
    /// [`TaskQueueError::Value`] for an unknown phase; the sink's error as
    /// [`TaskQueueError::Decode`].
    pub async fn enter(&self, phase: &str) -> Result<(), TaskQueueError> {
        let (floor, _) = self.known(phase)?;
        self.write(phase, floor).await
    }

    /// Write a phase's own count of how far it has got.
    ///
    /// # Errors
    ///
    /// As [`enter`](Self::enter).
    pub async fn report(&self, phase: &str, done: f64) -> Result<(), TaskQueueError> {
        self.known(phase)?;
        let fraction: f64 = self
            .plan
            .fraction(phase, 0.0, None, Some(done))
            .unwrap_or(0.0);
        self.write(phase, fraction).await
    }

    /// Run `work` as `phase`, ticking the bar and honouring cancellation.
    ///
    /// # Errors
    ///
    /// [`CancellableError::Interrupted`] when the job was cancelled,
    /// [`CancellableError::Work`] with the work's error, or the entry
    /// write's [`TaskQueueError`] as [`CancellableError::Work`] when `E`
    /// can hold it.
    pub async fn run<T, E, W>(
        &self,
        phase: &str,
        work: W,
        size: Option<f64>,
        stop_event: Option<Arc<AtomicBool>>,
    ) -> Result<T, CancellableError<E>>
    where
        W: std::future::Future<Output = Result<T, E>>,
        E: From<TaskQueueError>,
    {
        self.enter(phase)
            .await
            .map_err(|error| CancellableError::Work(E::from(error)))?;
        let started: f64 = (self.clock)();
        let tracker: Self = self.clone();
        let name: String = phase.to_owned();
        let tick: Interrupted = Arc::new(move || {
            let tracker: Self = tracker.clone();
            let name: String = name.clone();
            Box::pin(async move {
                let elapsed: f64 = (tracker.clock)() - started;
                let fraction: f64 = tracker
                    .plan
                    .fraction(&name, elapsed, size, None)
                    .unwrap_or(0.0);
                tracker
                    .sink
                    .report_progress(tracker.job_id, fraction, Some(&name))
                    .await?;
                tracker.sink.is_cancelled(tracker.job_id).await
            })
        });
        run_cancellable(work, tick, self.interval, stop_event).await
    }

    fn known(&self, phase: &str) -> Result<(f64, f64), TaskQueueError> {
        self.plan.bounds(phase).ok_or_else(|| {
            TaskQueueError::value(format!("unknown phase {}", crate::python::repr_str(phase)))
        })
    }

    async fn write(&self, phase: &str, progress: f64) -> Result<(), TaskQueueError> {
        self.sink
            .report_progress(self.job_id, progress, Some(phase))
            .await
            .map(|_| ())
            .map_err(TaskQueueError::Decode)
    }
}

/// Python's `sum()` of floats, which since 3.12 compensates the rounding
/// error (Neumaier) instead of adding left to right.
fn python_sum(values: impl Iterator<Item = f64>) -> f64 {
    let mut total: f64 = 0.0;
    let mut compensation: f64 = 0.0;
    for value in values {
        let next: f64 = total + value;
        compensation += if total.abs() >= value.abs() {
            (total - next) + value
        } else {
            (value - next) + total
        };
        total = next;
    }
    if compensation != 0.0 && compensation.is_finite() {
        total + compensation
    } else {
        total
    }
}

#[cfg(test)]
mod tests {
    use super::python_sum;

    #[test]
    fn sum_compensates_like_python() {
        assert_eq!(
            python_sum([0.1; 10].into_iter()).to_bits(),
            1.0_f64.to_bits()
        );
        assert_eq!(
            python_sum([1e100, 1.0, -1e100, 1.0].into_iter()).to_bits(),
            2.0_f64.to_bits()
        );
        assert_eq!(python_sum(std::iter::empty()).to_bits(), 0.0_f64.to_bits());
    }
}
