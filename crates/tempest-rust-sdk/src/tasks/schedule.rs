//! Schedules and the decision of `TaskIQ`'s scheduler loop.
//!
//! A [`ScheduleEntry`] is one trigger of a periodic task (Python's
//! `schedule=[{...}]` entry); [`ScheduledTask`] is what the label schedule
//! source builds from it; [`ScheduleTracker`] is `SchedulerLoop`'s
//! last-run bookkeeping and `_is_schedule_ready_to_send`, tick for tick.

use std::collections::HashMap;
use std::fmt::Write as _;

use chrono::{DateTime, Datelike, TimeDelta, Timelike, Utc};
use serde_json::{Map, Value};

use super::cron::{is_cron_task_now, round_half_even, seconds_between};
use super::labels::Labels;
use crate::python::{repr_str, repr_value};

/// One trigger of a periodic task: Python's schedule entry dictionary.
///
/// Exactly one of `cron`, `interval` and `time` is the usual shape; an
/// entry with several fires on whichever is due first, as in `TaskIQ`.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ScheduleEntry {
    /// A cron expression, matched minute by minute.
    pub cron: Option<String>,
    /// Added to UTC before the cron is matched (a normalized
    /// `cron_offset`).
    pub cron_offset: Option<TimeDelta>,
    /// Run every this long, first on the first tick.
    pub interval: Option<TimeDelta>,
    /// Run once, on the first tick at or after this instant.
    pub time: Option<DateTime<Utc>>,
    /// Positional arguments of the scheduled call.
    pub args: Option<Vec<Value>>,
    /// Keyword arguments of the scheduled call.
    pub kwargs: Option<Map<String, Value>>,
    /// Labels of the scheduled call, under the task's own.
    pub labels: Option<Labels>,
    /// A fixed schedule id; a random hex id otherwise.
    pub schedule_id: Option<String>,
}

impl ScheduleEntry {
    /// A cron trigger.
    #[must_use]
    pub fn cron(expression: impl Into<String>) -> Self {
        Self {
            cron: Some(expression.into()),
            ..Self::default()
        }
    }

    /// An interval trigger.
    #[must_use]
    pub fn interval(every: TimeDelta) -> Self {
        Self {
            interval: Some(every),
            ..Self::default()
        }
    }

    /// A one-shot trigger.
    #[must_use]
    pub fn at(time: DateTime<Utc>) -> Self {
        Self {
            time: Some(time),
            ..Self::default()
        }
    }

    /// The same entry with a `cron_offset`.
    #[must_use]
    pub fn with_offset(mut self, offset: TimeDelta) -> Self {
        self.cron_offset = Some(offset);
        self
    }

    /// Python's `repr` of the entry dictionary, which is what the
    /// `schedule` label of the task carries on the wire.
    #[must_use]
    pub fn python_repr(&self) -> String {
        let mut parts: Vec<String> = Vec::new();
        if let Some(cron) = &self.cron {
            parts.push(format!("'cron': {}", repr_str(cron)));
        }
        if let Some(offset) = &self.cron_offset {
            parts.push(format!("'cron_offset': {}", timedelta_repr(*offset)));
        }
        if let Some(interval) = &self.interval {
            parts.push(format!("'interval': {}", timedelta_repr(*interval)));
        }
        if let Some(time) = &self.time {
            parts.push(format!("'time': {}", datetime_repr(time)));
        }
        if let Some(args) = &self.args {
            parts.push(format!(
                "'args': {}",
                repr_value(&Value::Array(args.clone()))
            ));
        }
        if let Some(kwargs) = &self.kwargs {
            parts.push(format!(
                "'kwargs': {}",
                repr_value(&Value::Object(kwargs.clone()))
            ));
        }
        if let Some(labels) = &self.labels {
            let rendered: Vec<String> = labels
                .iter()
                .map(|(name, value)| {
                    format!("{}: {}", repr_str(name), repr_value(&value.to_json()))
                })
                .collect();
            parts.push(format!("'labels': {{{}}}", rendered.join(", ")));
        }
        if let Some(schedule_id) = &self.schedule_id {
            parts.push(format!("'schedule_id': {}", repr_str(schedule_id)));
        }
        format!("{{{}}}", parts.join(", "))
    }
}

/// Python's `repr(datetime.timedelta)`: `days`, `seconds`, `microseconds`
/// normalized as Python stores them, zero fields left out.
#[must_use]
pub fn timedelta_repr(delta: TimeDelta) -> String {
    let micros: i128 = delta
        .num_microseconds()
        .map_or_else(|| i128::from(delta.num_seconds()) * 1_000_000, i128::from);
    let day: i128 = 86_400 * 1_000_000;
    let days: i128 = micros.div_euclid(day);
    let rest: i128 = micros.rem_euclid(day);
    let seconds: i128 = rest / 1_000_000;
    let microseconds: i128 = rest % 1_000_000;
    let mut parts: Vec<String> = Vec::new();
    if days != 0 {
        parts.push(format!("days={days}"));
    }
    if seconds != 0 {
        parts.push(format!("seconds={seconds}"));
    }
    if microseconds != 0 {
        parts.push(format!("microseconds={microseconds}"));
    }
    if parts.is_empty() {
        "datetime.timedelta(0)".to_owned()
    } else {
        format!("datetime.timedelta({})", parts.join(", "))
    }
}

/// Python's `repr` of an aware UTC `datetime`.
#[must_use]
pub fn datetime_repr(moment: &DateTime<Utc>) -> String {
    let mut fields: String = format!(
        "{}, {}, {}, {}, {}",
        moment.year(),
        moment.month(),
        moment.day(),
        moment.hour(),
        moment.minute()
    );
    let micros: u32 = moment.nanosecond() / 1000;
    if micros != 0 {
        let _ = write!(fields, ", {}, {micros}", moment.second());
    } else if moment.second() != 0 {
        let _ = write!(fields, ", {}", moment.second());
    }
    format!("datetime.datetime({fields}, tzinfo=datetime.timezone.utc)")
}

/// The `schedule` label of a task: the `repr` of its entry list.
pub(crate) fn schedule_label(entries: &[ScheduleEntry]) -> String {
    let rendered: Vec<String> = entries.iter().map(ScheduleEntry::python_repr).collect();
    format!("[{}]", rendered.join(", "))
}

/// One schedule the scheduler loop watches: `TaskIQ`'s `ScheduledTask`.
#[derive(Debug, Clone, PartialEq)]
pub struct ScheduledTask {
    /// The task the schedule sends.
    pub task_name: String,
    /// The labels of the sent message (before `schedule_id`).
    pub labels: Labels,
    /// The schedule's id, sent as the `schedule_id` label.
    pub schedule_id: String,
    /// Positional arguments of the call.
    pub args: Vec<Value>,
    /// Keyword arguments of the call.
    pub kwargs: Map<String, Value>,
    /// Cron trigger.
    pub cron: Option<String>,
    /// Offset added to UTC before matching the cron.
    pub cron_offset: Option<TimeDelta>,
    /// Interval trigger.
    pub interval: Option<TimeDelta>,
    /// One-shot trigger.
    pub time: Option<DateTime<Utc>>,
    /// A fixed task id for every send; a fresh one otherwise.
    pub task_id: Option<String>,
}

impl ScheduledTask {
    /// The schedule the label source builds for `entry` of `task_name`:
    /// the entry's labels with the task's labels over them, `schedule`
    /// left out.
    #[must_use]
    pub fn from_entry(task_name: &str, task_labels: &Labels, entry: &ScheduleEntry) -> Self {
        let mut labels: Labels = entry.labels.clone().unwrap_or_default();
        for (name, value) in task_labels {
            if name != "schedule" {
                labels.insert(name.clone(), value.clone());
            }
        }
        Self {
            task_name: task_name.to_owned(),
            labels,
            schedule_id: entry
                .schedule_id
                .clone()
                .unwrap_or_else(|| uuid::Uuid::new_v4().simple().to_string()),
            args: entry.args.clone().unwrap_or_default(),
            kwargs: entry.kwargs.clone().unwrap_or_default(),
            cron: entry.cron.clone(),
            cron_offset: entry.cron_offset,
            interval: entry.interval,
            time: entry.time,
            task_id: None,
        }
    }
}

/// The last-run bookkeeping of `TaskIQ`'s `SchedulerLoop`.
#[derive(Debug, Clone, Default)]
pub struct ScheduleTracker {
    cron: HashMap<String, DateTime<Utc>>,
    interval: HashMap<String, DateTime<Utc>>,
    time: HashMap<String, DateTime<Utc>>,
}

impl ScheduleTracker {
    /// No schedule has run.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Whether `task` is sent on the tick at `now`, recording the run:
    /// `SchedulerLoop._is_schedule_ready_to_send`.
    ///
    /// A cron the matcher refuses is logged and does not fire; the other
    /// triggers of the entry still get their turn.
    pub fn is_ready(&mut self, task: &ScheduledTask, now: &DateTime<Utc>) -> bool {
        let id: &str = &task.schedule_id;
        if let Some(cron) = &task.cron {
            match is_cron_task_now(cron, now, task.cron_offset, self.cron.get(id)) {
                Ok(true) => {
                    self.cron.insert(id.to_owned(), *now);
                    return true;
                }
                Ok(false) => {}
                Err(_) => tracing::warn!(
                    "Cannot parse cron: {cron} for task: {}, schedule_id: {id}.",
                    task.task_name
                ),
            }
        }
        if let Some(interval) = &task.interval {
            let ready: bool = self.interval.get(id).is_none_or(|last| {
                #[expect(
                    clippy::cast_precision_loss,
                    reason = "Python's total_seconds() is a float too"
                )]
                let every: f64 = interval.num_microseconds().map_or_else(
                    || interval.num_seconds() as f64,
                    |micros| micros as f64 / 1_000_000.0,
                );
                round_half_even(seconds_between(last, now)) >= round_half_even(every)
            });
            if ready {
                self.interval.insert(id.to_owned(), *now);
                return true;
            }
        }
        if let Some(time) = &task.time
            && !self.time.contains_key(id)
            && time <= now
        {
            self.time.insert(id.to_owned(), *now);
            return true;
        }
        false
    }

    /// Mark every cron schedule as run on the current minute, so none fires
    /// before the next one: `skip_first_run`.
    pub fn skip_current_minute(&mut self, tasks: &[ScheduledTask], now: &DateTime<Utc>) {
        let minute: DateTime<Utc> = now
            .with_second(0)
            .and_then(|moment| moment.with_nanosecond(0))
            .unwrap_or(*now);
        for task in tasks.iter().filter(|task| task.cron.is_some()) {
            self.cron.insert(task.schedule_id.clone(), minute);
        }
    }
}

/// The next `count` instants a cron schedule fires, from `start`, minute by
/// minute within `horizon`, as the scheduler loop sends them.
///
/// # Errors
///
/// [`CronValueError`](super::CronValueError) for an expression the matcher
/// refuses.
pub fn next_runs(
    expression: &str,
    offset: Option<TimeDelta>,
    start: &DateTime<Utc>,
    count: usize,
    horizon: TimeDelta,
) -> Result<Vec<DateTime<Utc>>, super::cron::CronValueError> {
    let mut runs: Vec<DateTime<Utc>> = Vec::with_capacity(count);
    let mut last: Option<DateTime<Utc>> = None;
    let mut moment: DateTime<Utc> = *start;
    let limit: DateTime<Utc> = *start + horizon;
    while runs.len() < count && moment < limit {
        if is_cron_task_now(expression, &moment, offset, last.as_ref())? {
            runs.push(moment);
            last = Some(moment);
        }
        moment += TimeDelta::minutes(1);
    }
    Ok(runs)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timedelta_repr_matches_python() {
        assert_eq!(
            timedelta_repr(TimeDelta::seconds(30)),
            "datetime.timedelta(seconds=30)"
        );
        assert_eq!(
            timedelta_repr(TimeDelta::hours(-3)),
            "datetime.timedelta(days=-1, seconds=75600)"
        );
        assert_eq!(timedelta_repr(TimeDelta::zero()), "datetime.timedelta(0)");
        assert_eq!(
            timedelta_repr(TimeDelta::days(2) + TimeDelta::microseconds(5)),
            "datetime.timedelta(days=2, microseconds=5)"
        );
    }

    #[test]
    fn datetime_repr_drops_trailing_zeros() {
        let moment: DateTime<Utc> = DateTime::from_timestamp(1_767_225_690, 0).expect("valid");
        assert_eq!(
            datetime_repr(&moment),
            "datetime.datetime(2026, 1, 1, 0, 1, 30, tzinfo=datetime.timezone.utc)"
        );
    }

    #[test]
    fn a_time_schedule_fires_on_its_exact_moment_once() {
        let moment: DateTime<Utc> = DateTime::from_timestamp(1_767_225_690, 0).expect("valid");
        let task: ScheduledTask =
            ScheduledTask::from_entry("t", &Labels::new(), &ScheduleEntry::at(moment));
        let mut tracker: ScheduleTracker = ScheduleTracker::new();
        assert!(!tracker.is_ready(&task, &(moment - TimeDelta::microseconds(1))));
        assert!(tracker.is_ready(&task, &moment));
        assert!(!tracker.is_ready(&task, &(moment + TimeDelta::seconds(1))));
    }
}
