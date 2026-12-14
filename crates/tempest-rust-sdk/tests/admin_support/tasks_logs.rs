//! The `tasks_logs` and `tasks_logs_denied` scenarios: the task panel over
//! a fake job store and an in-memory queue, and the logs page over a
//! directory of JSON log files, as
//! `scripts/python_admin_tasks_logs_fixtures.py` declares them.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};

use chrono::{DateTime, Utc};
use serde_json::Value;
use tempest_rust_sdk::admin::{
    AdminJob, AdminJobStore, AdminRouterOptions, AdminSurface, CANCELLABLE_JOB_STATUSES,
    JobStatusEnum, TaskPanelService, UserModelAuthBackend,
};
use tempest_rust_sdk::core::BoxFuture;
use tempest_rust_sdk::exceptions::AppError;
use uuid::Uuid;

use super::models::users;
use super::{User, parse_now, text};

/// The scenario clock the fake store stamps `finished_at` with.
type SharedClock = Arc<Mutex<DateTime<Utc>>>;

/// Python's `FakeJobStore`: the three `JobStore` methods over a map.
struct FakeJobStore {
    jobs: Mutex<HashMap<Uuid, AdminJob>>,
    clock: SharedClock,
}

fn instant(value: &Value) -> Option<DateTime<Utc>> {
    (!value.is_null()).then(|| parse_now(value))
}

fn job(row: &Value) -> AdminJob {
    AdminJob {
        id: Uuid::parse_str(row["id"].as_str().expect("id")).expect("uuid"),
        kind: text(&row["kind"]).expect("kind"),
        status: JobStatusEnum::parse(row["status"].as_str().expect("status")).expect("status"),
        stage: text(&row["stage"]),
        progress: row["progress"].as_f64().expect("progress"),
        attempts: row["attempts"].as_i64().expect("attempts"),
        max_attempts: row["max_attempts"].as_i64().expect("max_attempts"),
        created_at: parse_now(&row["created_at"]),
        started_at: instant(&row["started_at"]),
        finished_at: instant(&row["finished_at"]),
        result_id: text(&row["result_id"]),
        error: text(&row["error"]),
    }
}

impl FakeJobStore {
    fn jobs(&self) -> std::sync::MutexGuard<'_, HashMap<Uuid, AdminJob>> {
        self.jobs.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl AdminJobStore for FakeJobStore {
    fn list_recent<'a>(
        &'a self,
        status: Option<&'a str>,
        limit: u64,
    ) -> BoxFuture<'a, Result<Vec<AdminJob>, AppError>> {
        Box::pin(async move {
            let mut rows: Vec<AdminJob> = self
                .jobs()
                .values()
                .filter(|job| status.is_none_or(|status| job.status.as_str() == status))
                .cloned()
                .collect();
            rows.sort_by_key(|job| std::cmp::Reverse(job.created_at));
            rows.truncate(usize::try_from(limit).expect("limit"));
            Ok(rows)
        })
    }

    fn get(&self, job_id: Uuid) -> BoxFuture<'_, Result<Option<AdminJob>, AppError>> {
        Box::pin(async move { Ok(self.jobs().get(&job_id).cloned()) })
    }

    fn cancel(&self, job_id: Uuid) -> BoxFuture<'_, Result<Option<AdminJob>, AppError>> {
        Box::pin(async move {
            let now: DateTime<Utc> = *self.clock.lock().unwrap_or_else(PoisonError::into_inner);
            let mut jobs = self.jobs();
            let Some(job) = jobs
                .get_mut(&job_id)
                .filter(|job| CANCELLABLE_JOB_STATUSES.contains(&job.status))
            else {
                return Ok(None);
            };
            job.status = JobStatusEnum::Cancelled;
            job.error = None;
            job.finished_at = Some(now);
            Ok(Some(job.clone()))
        })
    }
}

/// Python's `_queue`: an in-memory queue declaring every kind of trigger.
fn queue() -> tempest_rust_sdk::tasks::TaskQueue {
    use chrono::TimeDelta;
    use tempest_rust_sdk::tasks::{RetryPolicy, ScheduleEntry, TaskCall, TaskOptions, TaskQueue};

    let queue: TaskQueue = TaskQueue::memory();
    let noop = |_call: TaskCall| async { Ok(Value::Null) };
    let five: RetryPolicy = RetryPolicy {
        max_retries: 5,
        on_error: true,
    };
    let four: RetryPolicy = RetryPolicy {
        max_retries: 4,
        on_error: true,
    };
    let once: DateTime<Utc> = parse_now(&Value::from("2026-02-01T08:00:00+00:00"));
    queue
        .cron(
            "0 3 * * *",
            Some(TimeDelta::hours(-3)),
            TaskOptions::new("reports:nightly").retry(five),
            noop,
        )
        .expect("cron");
    queue
        .interval(
            TimeDelta::seconds(900),
            TaskOptions::new("metrics:flush"),
            noop,
        )
        .expect("interval");
    queue
        .task(
            TaskOptions::new("cleanup:once").schedule(ScheduleEntry::at(once)),
            noop,
        )
        .expect("once");
    queue
        .task(
            TaskOptions::new("sync:multi")
                .schedule(ScheduleEntry::cron("*/5 * * * *"))
                .schedule(ScheduleEntry::interval(TimeDelta::seconds(60))),
            noop,
        )
        .expect("multi");
    queue
        .task(TaskOptions::new("emails:send").retry(four), noop)
        .expect("emails");
    queue
        .task(
            TaskOptions::new("audit:rebuild").label("retry_on_error", true),
            noop,
        )
        .expect("audit");
    queue
        .task(TaskOptions::new("cache:clear"), noop)
        .expect("cache");
    queue
}

/// A fresh directory holding the scenario's log files.
fn log_dir(scenario: &Value) -> PathBuf {
    let name: &str = scenario["name"].as_str().expect("name");
    let directory: PathBuf = std::env::temp_dir().join(format!(
        "tempest-admin-{name}-{}-{}",
        std::process::id(),
        Uuid::new_v4().simple()
    ));
    std::fs::create_dir_all(&directory).expect("log dir");
    for (file, content) in scenario["log_files"].as_object().expect("log_files") {
        std::fs::write(directory.join(file), content.as_str().expect("content")).expect("writes");
    }
    directory
}

/// The task panel, logs page and surface policy of the two scenarios;
/// nothing for any other scenario.
pub fn tasks_logs_options(
    scenario: &Value,
    options: &mut AdminRouterOptions<UserModelAuthBackend<User>>,
    clock: &SharedClock,
) {
    let denied: bool = scenario["name"] == "tasks_logs_denied";
    if !denied && scenario["name"] != "tasks_logs" {
        return;
    }
    let store: Arc<FakeJobStore> = Arc::new(FakeJobStore {
        jobs: Mutex::new(
            scenario["jobs"]
                .as_array()
                .expect("jobs")
                .iter()
                .map(|row| {
                    let job: AdminJob = job(row);
                    (job.id, job)
                })
                .collect(),
        ),
        clock: Arc::clone(clock),
    });
    let directory: PathBuf = log_dir(scenario);
    options.show_logs = true;
    if denied {
        options.tasks = Some(TaskPanelService::from_job_store(store));
        options.log_dir = directory.join("missing");
        options.surface_policy = Some(Arc::new(
            |_principal: &users::Model, surface: AdminSurface| surface == AdminSurface::Logs,
        ));
    } else {
        options.tasks = Some(
            TaskPanelService::from_queue(queue())
                .with_job_store(store)
                .with_recent_limit(3),
        );
        options.log_dir = directory;
    }
}
