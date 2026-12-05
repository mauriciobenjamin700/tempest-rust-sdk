//! `TaskIqSettings`: the `TaskIQ` broker, result backend and heartbeats.

use crate::python::strip;
use crate::settings::Settings;

/// `TaskIQ` configuration: the Python `TaskIQSettings`. Use it when the task
/// broker is not the instance of [`RabbitMqSettings`](super::RabbitMqSettings)
/// or [`RedisSettings`](super::RedisSettings). Each field reads the
/// variable of the same name in upper case.
///
/// In `ENV=production` (see
/// [`EnvironmentSettings`](super::EnvironmentSettings)) the broker URL
/// must not be empty: an empty one selects the in-memory broker, which
/// runs the task inside the web process.
#[derive(Debug, Clone, PartialEq, Eq, Settings)]
#[settings(production_violations = Self::in_memory_broker_in_production)]
pub struct TaskIqSettings {
    /// `TASKIQ_BROKER_URL`: the broker (AMQP, Redis, in-memory). Default:
    /// `amqp://guest:guest@localhost:5672/`.
    #[settings(default = "amqp://guest:guest@localhost:5672/")]
    pub taskiq_broker_url: String,
    /// `TASKIQ_RESULT_BACKEND_URL`: the result backend; `None` keeps
    /// results in memory. Default: `None`.
    pub taskiq_result_backend_url: Option<String>,
    /// `TASKIQ_STORE_RESULTS`: store task results at all; `false` suits a
    /// cron-only service, where nobody waits on a return value. Default:
    /// `true`.
    #[settings(default = true)]
    pub taskiq_store_results: bool,
    /// `TASKIQ_RESULT_TTL_SECONDS`: how long a stored result survives; `0`
    /// keeps it forever. Default: `86400`.
    #[settings(default = 86_400, ge = 0)]
    pub taskiq_result_ttl_seconds: i64,
    /// `TASKIQ_WORKER_HEARTBEAT_FILE`: file the worker rewrites on each
    /// heartbeat task; empty turns the worker heartbeat off. Default: `""`.
    #[settings(default)]
    pub taskiq_worker_heartbeat_file: String,
    /// `TASKIQ_SCHEDULER_HEARTBEAT_FILE`: file the scheduler rewrites each
    /// time it sends the heartbeat task; empty turns it off. Default: `""`.
    #[settings(default)]
    pub taskiq_scheduler_heartbeat_file: String,
    /// `TASKIQ_HEARTBEAT_SECONDS`: the heartbeat period; a healthcheck's
    /// maximum age should be about three times it. Default: `30`.
    #[settings(default = 30, ge = 1)]
    pub taskiq_heartbeat_seconds: i64,
}

impl TaskIqSettings {
    /// Refuse the in-memory broker.
    fn in_memory_broker_in_production(&self, mut violations: Vec<String>) -> Vec<String> {
        if strip(&self.taskiq_broker_url).is_empty() {
            violations
                .push("TASKIQ_BROKER_URL: empty, which selects the in-memory broker".to_owned());
        }
        violations
    }
}
