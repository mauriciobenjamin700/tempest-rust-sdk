//! The task panel's data source: Python's `tempest_fastapi_sdk.admin.tasks`.
//!
//! Two halves, either optional. The **schedule** is read off a
//! [`TaskQueue`](crate::tasks::TaskQueue)'s registry (feature `tasks`), so
//! it is what the process would run, not what a queue holds. The **runs**
//! come from an [`AdminJobStore`], one row per unit of long work, written
//! by the workers. Live queue depth is never shown: `TaskIQ` exposes none.

use std::fmt;
use std::sync::Arc;

use chrono::{DateTime, TimeDelta, Utc};
use uuid::Uuid;

use crate::core::BoxFuture;
use crate::exceptions::AppError;

/// Lifecycle of a unit of long-running work: Python's `JobStatusEnum`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum JobStatusEnum {
    /// The row exists; nobody picked it up.
    Queued,
    /// A worker claimed it.
    Running,
    /// Finished; `result_id` points at what it produced.
    Done,
    /// Stopped; `error` says why.
    Failed,
    /// The user asked it to stop. Terminal, but not a failure.
    Cancelled,
}

impl JobStatusEnum {
    /// Every status sorted by value, as Python's `sorted(JobStatusEnum)`
    /// lists them in the panel's filter.
    pub const SORTED: [Self; 5] = [
        Self::Cancelled,
        Self::Done,
        Self::Failed,
        Self::Queued,
        Self::Running,
    ];

    /// The Python enum value.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Running => "running",
            Self::Done => "done",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }

    /// The status whose value is `value`.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        Self::SORTED
            .into_iter()
            .find(|status| status.as_str() == value)
    }
}

impl fmt::Display for JobStatusEnum {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// Statuses with work left to stop: Python's `CANCELLABLE_JOB_STATUSES`.
pub const CANCELLABLE_JOB_STATUSES: [JobStatusEnum; 2] =
    [JobStatusEnum::Queued, JobStatusEnum::Running];

/// One job row as the panel reads it: the columns of Python's
/// `BaseJobModel` the task pages render.
#[derive(Debug, Clone, PartialEq)]
pub struct AdminJob {
    /// The row id.
    pub id: Uuid,
    /// The kind of work.
    pub kind: String,
    /// Where the job is in its lifecycle.
    pub status: JobStatusEnum,
    /// The stage the worker last reported.
    pub stage: Option<String>,
    /// Progress from `0.0` to `1.0`.
    pub progress: f64,
    /// Claims made so far.
    pub attempts: i64,
    /// The claim budget.
    pub max_attempts: i64,
    /// When the job was requested.
    pub created_at: DateTime<Utc>,
    /// When a worker first claimed it.
    pub started_at: Option<DateTime<Utc>>,
    /// When it reached a terminal status.
    pub finished_at: Option<DateTime<Utc>>,
    /// What a finished job produced.
    pub result_id: Option<String>,
    /// Why it failed, or who cancelled it.
    pub error: Option<String>,
}

/// Where the panel reads job rows: the three methods of Python's
/// `JobStore` that `TaskPanelService` calls.
///
/// The Rust crate does not port `JobStore` itself (D44), so the panel
/// takes this trait: implement it over your job table.
pub trait AdminJobStore: Send + Sync {
    /// Python's `list_recent(status=..., limit=...)`: the rows whose
    /// status is `status` (any status when `None`), newest first, at most
    /// `limit`. An empty list when nothing matches. `status` is the raw
    /// query value, as Python passes it on: a value no row has matches
    /// nothing.
    fn list_recent<'a>(
        &'a self,
        status: Option<&'a str>,
        limit: u64,
    ) -> BoxFuture<'a, Result<Vec<AdminJob>, AppError>>;

    /// Python's `get`: the row, `None` where Python raises
    /// `JobNotFoundError`.
    fn get(&self, job_id: Uuid) -> BoxFuture<'_, Result<Option<AdminJob>, AppError>>;

    /// Python's `cancel`: move a queued or running row to `cancelled` and
    /// return it; `None` when there was nothing to stop.
    fn cancel(&self, job_id: Uuid) -> BoxFuture<'_, Result<Option<AdminJob>, AppError>>;
}

/// `value` as the offset text a panel row shows: Python's
/// `_format_offset` of a `timedelta`, `"±HH:MM"`.
fn format_offset(value: TimeDelta) -> String {
    let total: i64 = value.num_seconds();
    let sign: char = if total < 0 { '-' } else { '+' };
    let hours: i64 = total.abs() / 3600;
    let minutes: i64 = total.abs() % 3600 / 60;
    format!("{sign}{hours:02}:{minutes:02}")
}

/// One declared trigger of a registered task: Python's `TaskTrigger`.
///
/// Python keeps the entry's other keys in `extra`, which it never renders;
/// the Rust schedule entry has no free-form keys to keep.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct TaskTrigger {
    /// The cron expression, for a cron trigger.
    pub cron: Option<String>,
    /// The offset the expression is anchored to.
    pub cron_offset: Option<TimeDelta>,
    /// The interval in seconds, for an interval trigger.
    pub interval_seconds: Option<f64>,
    /// The instant, for a one-shot trigger.
    pub run_at: Option<DateTime<Utc>>,
}

impl TaskTrigger {
    /// The offset as display text: `"±HH:MM"`, or `None` when the trigger
    /// declares none.
    #[must_use]
    pub fn cron_offset_label(&self) -> Option<String> {
        self.cron_offset.map(format_offset)
    }
}

/// One registered task, as the schedule source reads it: Python's
/// `admin.tasks.ScheduledTask`. The flat fields summarize the first
/// trigger of each kind; [`triggers`](Self::triggers) is the whole
/// declaration.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ScheduledTask {
    /// The registered task name.
    pub name: String,
    /// The first cron expression the task declares.
    pub cron: Option<String>,
    /// The first interval, in seconds.
    pub interval_seconds: Option<f64>,
    /// Whether the task opts into retries.
    pub retry_on_error: bool,
    /// The attempt cap, when the task set one.
    pub max_retries: Option<i64>,
    /// The offset paired with [`cron`](Self::cron).
    pub cron_offset: Option<TimeDelta>,
    /// The instant of the first one-shot trigger.
    pub run_at: Option<DateTime<Utc>>,
    /// Every declared trigger, in registry order; empty for an on-demand
    /// task.
    pub triggers: Vec<TaskTrigger>,
}

impl ScheduledTask {
    /// Whether the task runs on its own (any trigger), rather than on
    /// demand.
    #[must_use]
    pub fn is_scheduled(&self) -> bool {
        !self.triggers.is_empty()
            || self.cron.is_some()
            || self.interval_seconds.is_some()
            || self.run_at.is_some()
    }

    /// The offset paired with [`cron`](Self::cron), as display text.
    #[must_use]
    pub fn cron_offset_label(&self) -> Option<String> {
        self.cron_offset.map(format_offset)
    }

    /// The row of one registered task, its flat fields read off
    /// `triggers`: Python's loop body in `TaskPanelService.schedule`.
    #[must_use]
    pub fn from_triggers(
        name: String,
        retry_on_error: bool,
        max_retries: Option<i64>,
        triggers: Vec<TaskTrigger>,
    ) -> Self {
        let cron_trigger: Option<&TaskTrigger> = triggers.iter().find(|item| item.cron.is_some());
        Self {
            cron: cron_trigger.and_then(|item| item.cron.clone()),
            cron_offset: cron_trigger.and_then(|item| item.cron_offset),
            interval_seconds: triggers.iter().find_map(|item| item.interval_seconds),
            run_at: triggers.iter().find_map(|item| item.run_at),
            name,
            retry_on_error,
            max_retries,
            triggers,
        }
    }
}

/// Reads what the task panel renders: Python's `TaskPanelService`.
///
/// Built from at least one half, so the panel always has something to
/// show (Python raises `ValueError` given neither): [`from_job_store`]
/// and, with the `tasks` feature, `from_queue`; add the other half with
/// [`with_job_store`] or `with_queue`.
///
/// [`from_job_store`]: Self::from_job_store
/// [`with_job_store`]: Self::with_job_store
#[derive(Clone)]
pub struct TaskPanelService {
    #[cfg(feature = "tasks")]
    queue: Option<crate::tasks::TaskQueue>,
    job_store: Option<Arc<dyn AdminJobStore>>,
    /// How many runs the list shows. Defaults to `25`.
    pub recent_limit: u64,
}

impl fmt::Debug for TaskPanelService {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("TaskPanelService")
            .field("shows_schedule", &self.shows_schedule())
            .field("shows_runs", &self.shows_runs())
            .field("recent_limit", &self.recent_limit)
            .finish_non_exhaustive()
    }
}

impl TaskPanelService {
    /// A panel showing the runs of `job_store`.
    #[must_use]
    pub fn from_job_store(job_store: Arc<dyn AdminJobStore>) -> Self {
        Self {
            #[cfg(feature = "tasks")]
            queue: None,
            job_store: Some(job_store),
            recent_limit: 25,
        }
    }

    /// The same panel, reading runs from `job_store`.
    #[must_use]
    pub fn with_job_store(mut self, job_store: Arc<dyn AdminJobStore>) -> Self {
        self.job_store = Some(job_store);
        self
    }

    /// The same panel, listing `recent_limit` runs.
    #[must_use]
    pub fn with_recent_limit(mut self, recent_limit: u64) -> Self {
        self.recent_limit = recent_limit;
        self
    }

    /// Whether the schedule section has a source.
    #[must_use]
    pub fn shows_schedule(&self) -> bool {
        #[cfg(feature = "tasks")]
        {
            self.queue.is_some()
        }
        #[cfg(not(feature = "tasks"))]
        {
            false
        }
    }

    /// Whether the runs section has a source.
    #[must_use]
    pub fn shows_runs(&self) -> bool {
        self.job_store.is_some()
    }

    /// Every registered task, scheduled ones first, each group by name;
    /// empty without a queue. Reads the registry: nothing is contacted or
    /// run.
    #[must_use]
    pub fn schedule(&self) -> Vec<ScheduledTask> {
        #[cfg(feature = "tasks")]
        if let Some(queue) = &self.queue {
            let mut rows: Vec<ScheduledTask> = crate::tasks::task_inventory(queue)
                .into_iter()
                .map(|info| {
                    let triggers: Vec<TaskTrigger> =
                        info.schedule.iter().map(trigger_from_entry).collect();
                    ScheduledTask::from_triggers(
                        info.name,
                        info.retry_on_error,
                        info.max_retries,
                        triggers,
                    )
                })
                .collect();
            rows.sort_by(|left, right| {
                (!left.is_scheduled(), &left.name).cmp(&(!right.is_scheduled(), &right.name))
            });
            return rows;
        }
        Vec::new()
    }

    /// The most recent job rows, newest first; empty without a store.
    ///
    /// # Errors
    ///
    /// What the store raises.
    pub async fn recent_runs(&self, status: Option<&str>) -> Result<Vec<AdminJob>, AppError> {
        match &self.job_store {
            None => Ok(Vec::new()),
            Some(store) => store.list_recent(status, self.recent_limit).await,
        }
    }

    /// One job row, `None` without a store or when it is gone.
    ///
    /// # Errors
    ///
    /// What the store raises.
    pub async fn run(&self, job_id: Uuid) -> Result<Option<AdminJob>, AppError> {
        match &self.job_store {
            None => Ok(None),
            Some(store) => store.get(job_id).await,
        }
    }

    /// Ask a queued or running job to stop: `true` when the row moved to
    /// `cancelled`. Cooperative: the worker notices at its next tick.
    ///
    /// # Errors
    ///
    /// What the store raises.
    pub async fn cancel(&self, job_id: Uuid) -> Result<bool, AppError> {
        match &self.job_store {
            None => Ok(false),
            Some(store) => Ok(store.cancel(job_id).await?.is_some()),
        }
    }
}

#[cfg(feature = "tasks")]
impl TaskPanelService {
    /// A panel showing the schedule `queue` declares.
    #[must_use]
    pub fn from_queue(queue: crate::tasks::TaskQueue) -> Self {
        Self {
            queue: Some(queue),
            job_store: None,
            recent_limit: 25,
        }
    }

    /// The same panel, reading the schedule off `queue`.
    #[must_use]
    pub fn with_queue(mut self, queue: crate::tasks::TaskQueue) -> Self {
        self.queue = Some(queue);
        self
    }
}

/// The trigger one registry entry declares: Python's
/// `_trigger_from_entry`.
#[cfg(feature = "tasks")]
fn trigger_from_entry(entry: &crate::tasks::ScheduleEntry) -> TaskTrigger {
    #[expect(
        clippy::cast_precision_loss,
        reason = "Python's timedelta.total_seconds() is a float too"
    )]
    let interval_seconds: Option<f64> = entry.interval.map(|every| {
        every
            .num_microseconds()
            .map_or_else(|| every.num_seconds() as f64, |micros| micros as f64 / 1e6)
    });
    TaskTrigger {
        cron: entry.cron.clone(),
        cron_offset: entry.cron_offset,
        interval_seconds,
        run_at: entry.time,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn offsets_are_formatted_as_python() {
        assert_eq!(format_offset(TimeDelta::hours(-3)), "-03:00");
        assert_eq!(format_offset(TimeDelta::minutes(330)), "+05:30");
        assert_eq!(format_offset(TimeDelta::zero()), "+00:00");
    }

    #[test]
    fn flat_fields_summarize_the_first_trigger_of_each_kind() {
        let row: ScheduledTask = ScheduledTask::from_triggers(
            "sync".to_owned(),
            false,
            None,
            vec![
                TaskTrigger {
                    interval_seconds: Some(60.0),
                    ..TaskTrigger::default()
                },
                TaskTrigger {
                    cron: Some("*/5 * * * *".to_owned()),
                    cron_offset: Some(TimeDelta::hours(1)),
                    ..TaskTrigger::default()
                },
            ],
        );
        assert_eq!(row.cron.as_deref(), Some("*/5 * * * *"));
        assert_eq!(row.cron_offset_label().as_deref(), Some("+01:00"));
        assert_eq!(row.interval_seconds, Some(60.0));
        assert!(row.is_scheduled());
        assert!(!ScheduledTask::default().is_scheduled());
    }

    #[test]
    fn statuses_round_trip_and_sort_by_value() {
        for status in JobStatusEnum::SORTED {
            assert_eq!(JobStatusEnum::parse(status.as_str()), Some(status));
        }
        assert_eq!(JobStatusEnum::parse("bogus"), None);
        let values: Vec<&str> = JobStatusEnum::SORTED.map(JobStatusEnum::as_str).to_vec();
        let mut sorted: Vec<&str> = values.clone();
        sorted.sort_unstable();
        assert_eq!(values, sorted);
    }
}
