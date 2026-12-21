//! Background tasks: Python's `tempest_fastapi_sdk.tasks`, wire-compatible
//! with `TaskIQ`.
//!
//! A [`TaskQueue`] registers tasks, enqueues calls and runs the worker and
//! the scheduler. Every byte that crosses a process boundary is the one
//! `TaskIQ` writes: the message (`json.dumps` of `TaskiqMessage`), the
//! `RabbitMQ` topology and headers of `taskiq_aio_pika`, the Redis Streams
//! entries of `taskiq_redis`, the stored result and the scheduler lease of
//! `redis-py`. A Python worker runs a task a Rust service enqueued, a Rust
//! worker runs one Python enqueued, and a Python and a Rust scheduler
//! replica contend for the same lease.
//!
//! - feature `tasks`: the queue over memory or `RabbitMQ`, cron matching
//!   (a port of `pycron`, D44), schedules, retries, dead letters,
//!   cancellation, progress and heartbeat files;
//! - feature `tasks-redis`: Redis Streams transport and Redis result
//!   backend; with `cache`, [`RedisSchedulerLock`].

mod cancellation;
mod cron;
mod error;
mod heartbeat;
mod labels;
mod lock;
mod message;
mod observability;
mod progress;
mod queue;
mod result;
mod schedule;
mod scheduler;
mod transport;
mod worker;

pub use cancellation::{
    CancellableError, DEFAULT_POLL_SECONDS, Interrupted, StageInterruptedError, run_cancellable,
};
pub use cron::{
    CronEnum, CronOffsetEnum, CronValueError, WeekdayEnum, daily, every_minute, every_n_minutes,
    hourly, is_cron_task_now, is_now, monthly, normalize_cron_offset, weekdays, weekends, weekly,
};
pub use error::{TaskError, TaskQueueError};
pub use heartbeat::{
    DEFAULT_HEARTBEAT_EVERY, HEARTBEAT_FILE_MODE, HEARTBEAT_FUTURE_TOLERANCE_SECONDS,
    HEARTBEAT_SCHEDULE_ID, HEARTBEAT_TASK_NAME, HeartbeatLoop, HeartbeatWriter, heartbeat_age,
    heartbeat_payload, is_heartbeat_fresh, read_heartbeat, validate_max_age, write_heartbeat,
};
pub use labels::{LabelType, LabelValue, Labels, parse_label, prepare_label};
#[cfg(feature = "cache")]
pub use lock::RedisSchedulerLock;
pub use lock::{DEFAULT_LOCK_NAME, DEFAULT_LOCK_TTL_SECONDS, SchedulerLock};
pub use message::TaskiqMessage;
pub use observability::{
    DeadLetter, DeadLetterSink, RetryPolicy, UNKNOWN_TASK_ERROR, is_terminal_failure,
    unknown_task_error,
};
pub use observability::{TaskInfo, task_inventory};
pub use progress::{DEFAULT_CEILING_MARGIN, Phase, PhasePlan, ProgressSink, ProgressTracker};
pub use queue::{IdGenerator, Task, TaskCall, TaskHandle, TaskHandler, TaskOptions, TaskQueue};
#[cfg(feature = "tasks-redis")]
pub use result::RedisResultBackend;
pub use result::{
    DEFAULT_RESULT_PREFIX, DEFAULT_RESULT_TTL_SECONDS, ExceptionRepr, MEMORY_MAX_STORED_RESULTS,
    MemoryResultBackend, ResultBackend, TaskiqResult,
};
pub use schedule::{
    ScheduleEntry, ScheduleTracker, ScheduledTask, datetime_repr, next_runs, timedelta_repr,
};
pub use scheduler::SCHEDULER_TICK;
pub use worker::DEFAULT_MAX_ASYNC_TASKS;
