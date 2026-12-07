//! The scheduler side: `TaskIQ`'s `LabelScheduleSource` and
//! `SchedulerLoop`, and the lease supervisor of Python's
//! `TaskQueue.lifespan(scheduler=True)`.

use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, SubsecRound, TimeDelta, Utc};

use super::error::TaskQueueError;
use super::heartbeat::{HEARTBEAT_SCHEDULE_ID, HEARTBEAT_TASK_NAME, HeartbeatWriter};
use super::labels::{LabelValue, Labels};
use super::lock::SchedulerLock;
use super::message::TaskiqMessage;
use super::queue::{TaskHandle, TaskQueue, Transport, read};
use super::schedule::{ScheduleTracker, ScheduledTask};

/// Seconds between two passes of the scheduler loop (`loop_interval`).
pub const SCHEDULER_TICK: Duration = Duration::from_secs(1);

impl TaskQueue {
    /// Every schedule the registered tasks carry, as `LabelScheduleSource`
    /// collects them at startup: one per entry with a `cron`, `interval`
    /// or `time` trigger, the task's labels (without `schedule`) over the
    /// entry's.
    #[must_use]
    pub fn scheduled_tasks(&self) -> Vec<ScheduledTask> {
        read(&self.inner.tasks)
            .iter()
            .flat_map(|(name, task)| {
                task.schedule
                    .iter()
                    .filter(|entry| {
                        entry.cron.is_some() || entry.interval.is_some() || entry.time.is_some()
                    })
                    .map(|entry| ScheduledTask::from_entry(name, &task.labels, entry))
                    .collect::<Vec<ScheduledTask>>()
            })
            .collect()
    }

    /// Send one schedule's call: `TaskiqScheduler.on_ready`. The message
    /// carries the schedule's labels plus `schedule_id`.
    ///
    /// # Errors
    ///
    /// The transport's error.
    pub async fn send_scheduled(&self, task: &ScheduledTask) -> Result<TaskHandle, TaskQueueError> {
        let mut labels: Labels = task.labels.clone();
        labels.insert(
            "schedule_id".to_owned(),
            LabelValue::Str(task.schedule_id.clone()),
        );
        let mut message: TaskiqMessage = self.message(
            &task.task_name,
            labels,
            task.args.clone(),
            task.kwargs.clone(),
        );
        if let Some(task_id) = &task.task_id {
            message.task_id.clone_from(task_id);
        }
        self.kick(message).await
    }

    /// Run the schedule in this process until `shutdown` completes: the
    /// raw `SchedulerLoop`, which fires in every process that calls it.
    /// With more than one replica prefer
    /// [`run_scheduler_with_lease`](Self::run_scheduler_with_lease).
    ///
    /// Each second (aligned on the wall clock) every schedule is checked
    /// as [`ScheduleTracker::is_ready`] decides, and a ready one is sent; a
    /// `time` schedule is dropped once sent. The scheduler heartbeat, when
    /// enabled, is one more interval schedule that writes its file.
    ///
    /// # Errors
    ///
    /// The transport's error when connecting.
    pub async fn run_scheduler(
        &self,
        shutdown: impl Future<Output = ()> + Send,
    ) -> Result<(), TaskQueueError> {
        self.connect().await?;
        let mut tasks: Vec<ScheduledTask> = self.scheduled_tasks();
        let writer: Option<HeartbeatWriter> =
            read(&self.inner.heartbeat).as_ref().and_then(|files| {
                files.scheduler.as_ref().map(|path| {
                    tasks.push(ScheduledTask {
                        task_name: HEARTBEAT_TASK_NAME.to_owned(),
                        labels: Labels::new(),
                        schedule_id: HEARTBEAT_SCHEDULE_ID.to_owned(),
                        args: Vec::new(),
                        kwargs: serde_json::Map::new(),
                        cron: None,
                        cron_offset: None,
                        interval: TimeDelta::from_std(files.every).ok(),
                        time: None,
                        task_id: None,
                    });
                    HeartbeatWriter::new(path.clone())
                })
            });
        let mut tracker: ScheduleTracker = ScheduleTracker::new();
        let mut shutdown = std::pin::pin!(shutdown);
        let mut wake: tokio::time::Instant = next_second(Utc::now());
        loop {
            tokio::select! {
                () = &mut shutdown => return Ok(()),
                () = tokio::time::sleep_until(wake) => {}
            }
            let now: DateTime<Utc> = Utc::now();
            wake = next_second(now);
            let mut sent: Vec<String> = Vec::new();
            for task in &tasks {
                if !tracker.is_ready(task, &now) {
                    continue;
                }
                if task.schedule_id == HEARTBEAT_SCHEDULE_ID
                    && let Some(writer) = &writer
                {
                    writer.write();
                    continue;
                }
                tracing::info!(
                    "Sending task {} with schedule_id {}.",
                    task.task_name,
                    task.schedule_id
                );
                if let Err(error) = self.send_scheduled(task).await {
                    tracing::error!("Cannot send scheduled task {}: {error}", task.task_name);
                }
                if task.cron.is_none() && task.time.is_some() {
                    sent.push(task.schedule_id.clone());
                }
            }
            tasks.retain(|task| !sent.contains(&task.schedule_id));
        }
    }

    /// The lease Python's `lifespan(scheduler=True)` derives: `None` for
    /// the in-memory queue, a [`RedisSchedulerLock`](super::RedisSchedulerLock)
    /// on [`lock_url`](Self::lock_url) otherwise.
    ///
    /// # Errors
    ///
    /// [`TaskQueueError::Value`] with Python's message when no lease can
    /// be derived; [`TaskQueueError::Redis`] for a bad URL.
    pub fn scheduler_lock(
        &self,
        lease_name: Option<&str>,
        lease_ttl_seconds: f64,
    ) -> Result<Option<Arc<dyn SchedulerLock>>, TaskQueueError> {
        if matches!(self.inner.transport, Transport::Memory) {
            return Ok(None);
        }
        #[cfg(feature = "cache")]
        if let Some(url) = self.lock_url() {
            let lock: super::RedisSchedulerLock = super::RedisSchedulerLock::with_options(
                &url,
                lease_name.unwrap_or(super::lock::DEFAULT_LOCK_NAME),
                lease_ttl_seconds,
            )?;
            return Ok(Some(Arc::new(lock)));
        }
        let _ = (lease_name, lease_ttl_seconds);
        Err(TaskQueueError::value(
            "lifespan(scheduler=True) needs a lease so only one replica runs the schedule, and \
             none could be derived from this broker. Pass scheduler_lock=RedisSchedulerLock.\
             from_url(...), build the queue with TaskQueue.from_settings(...) or \
             TaskQueue.redis(...), or ask for scheduler=\"unlocked\" if you accept every replica \
             firing every schedule.",
        ))
    }

    /// Run the schedule only while this process holds `lock`, until
    /// `shutdown` completes: Python's `_run_scheduler_under_lease`.
    ///
    /// Every `poll` (a third of the lease TTL in Python) the supervisor
    /// takes the lease when it has none and starts the loop, or renews it
    /// and stops the loop when the renewal fails. On shutdown the loop
    /// stops and the lease is released.
    ///
    /// # Errors
    ///
    /// The transport's error when connecting.
    pub async fn run_scheduler_with_lease(
        &self,
        lock: Arc<dyn SchedulerLock>,
        poll: Duration,
        shutdown: impl Future<Output = ()> + Send,
    ) -> Result<(), TaskQueueError> {
        self.connect().await?;
        let mut running: Option<tokio::task::JoinHandle<()>> = None;
        let mut shutdown = std::pin::pin!(shutdown);
        loop {
            match &running {
                None => {
                    if lock.acquire().await {
                        let queue: Self = self.clone();
                        running = Some(tokio::spawn(async move {
                            if let Err(error) = queue.run_scheduler(std::future::pending()).await {
                                tracing::error!("scheduler loop stopped: {error}");
                            }
                        }));
                        tracing::info!("scheduler lease acquired; running schedules");
                    }
                }
                Some(task) => {
                    if !lock.renew().await {
                        tracing::warn!("scheduler lease lost; stopping the schedule");
                        task.abort();
                        running = None;
                    }
                }
            }
            tokio::select! {
                () = &mut shutdown => break,
                () = tokio::time::sleep(poll) => {}
            }
        }
        if let Some(task) = running {
            task.abort();
        }
        lock.release().await;
        Ok(())
    }
}

/// The tokio instant of the next whole second after `now`.
fn next_second(now: DateTime<Utc>) -> tokio::time::Instant {
    let target: DateTime<Utc> = (now + TimeDelta::seconds(1)).trunc_subsecs(0);
    let wait: Duration = (target - Utc::now()).to_std().unwrap_or(Duration::ZERO);
    tokio::time::Instant::now() + wait
}
