//! The task queue's own behaviour, without a broker: the in-memory
//! transport, registration, settings, the scheduler loop and its lease
//! supervisor, and the deviations from Python (D11) this port pins.

#![cfg(feature = "tasks")]

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::TimeDelta;
use serde_json::{Map, Value, json};
use tempest_rust_sdk::core::BoxFuture;
use tempest_rust_sdk::tasks::{
    MemoryResultBackend, ScheduleEntry, SchedulerLock, TaskCall, TaskError, TaskHandle,
    TaskOptions, TaskQueue, TaskQueueError, TaskiqResult,
};

fn kwargs(value: &Value) -> Map<String, Value> {
    value.as_object().expect("an object").clone()
}

#[tokio::test]
async fn the_memory_queue_runs_the_task_in_process() {
    let queue: TaskQueue = TaskQueue::memory();
    queue.with_result_backend(Arc::new(MemoryResultBackend::new()));
    let add = queue
        .task(TaskOptions::new("math:add"), |call: TaskCall| async move {
            Ok(json!(
                call.kwargs["a"].as_i64().unwrap_or(0) + call.kwargs["b"].as_i64().unwrap_or(0)
            ))
        })
        .expect("registered");
    let handle: TaskHandle = add
        .enqueue(Vec::new(), kwargs(&json!({"a": 2, "b": 3})))
        .await
        .expect("sent");
    let result: TaskiqResult = handle
        .wait_result(Duration::from_millis(5), Duration::from_secs(5))
        .await
        .expect("stored");
    assert_eq!(result.return_value, json!(5));
    assert_eq!(
        add.run(Vec::new(), kwargs(&json!({"a": 1, "b": 1})))
            .await
            .expect("ran"),
        json!(2)
    );
    let by_name: TaskHandle = queue
        .enqueue_by_name("math:add", Vec::new(), kwargs(&json!({"a": 4, "b": 4})))
        .await
        .expect("sent");
    let result: TaskiqResult = by_name
        .wait_result(Duration::from_millis(5), Duration::from_secs(5))
        .await
        .expect("stored");
    assert_eq!(result.return_value, json!(8));
}

#[tokio::test]
async fn the_memory_queue_refuses_an_unknown_task_as_taskiq() {
    let queue: TaskQueue = TaskQueue::memory();
    let refused: TaskQueueError = queue
        .enqueue_by_name("ghost", Vec::new(), Map::new())
        .await
        .expect_err("unknown");
    assert_eq!(
        refused.to_string(),
        "Cannot send unknown task to the queue, task name - ghost"
    );
    assert!(matches!(refused, TaskQueueError::Send(_)));
}

#[tokio::test]
async fn a_result_never_stored_times_out_and_no_backend_is_said() {
    let queue: TaskQueue = TaskQueue::memory();
    let task = queue
        .task(TaskOptions::new("t"), |_call: TaskCall| async {
            Ok(Value::Null)
        })
        .expect("registered");
    let handle: TaskHandle = task.enqueue(Vec::new(), Map::new()).await.expect("sent");
    assert!(!handle.is_ready().await.expect("asked"));
    assert!(matches!(
        handle
            .wait_result(Duration::from_millis(1), Duration::from_millis(5))
            .await,
        Err(TaskQueueError::Runtime(_))
    ));
    queue.with_result_backend(Arc::new(MemoryResultBackend::new()));
    let silent = queue
        .task(TaskOptions::new("silent"), |_call: TaskCall| async {
            Err(TaskError::no_result())
        })
        .expect("registered");
    let handle: TaskHandle = silent.enqueue(Vec::new(), Map::new()).await.expect("sent");
    let waited = handle
        .wait_result(Duration::from_millis(5), Duration::from_millis(200))
        .await
        .expect_err("NoResultError stores nothing");
    assert_eq!(
        waited.to_string(),
        "Waiting for task results has timed out, timeout=0.2"
    );
}

#[test]
fn task_names_are_explicit_and_unique() {
    let queue: TaskQueue = TaskQueue::memory();
    let body = |_call: TaskCall| async { Ok(Value::Null) };
    assert!(matches!(
        queue.task(TaskOptions::new(""), body),
        Err(TaskQueueError::Value(_))
    ));
    queue
        .task(TaskOptions::new("once"), body)
        .expect("registered");
    let twice: TaskQueueError = queue
        .task(TaskOptions::new("once"), body)
        .expect_err("taken");
    assert_eq!(
        twice.to_string(),
        "a task named 'once' is already registered"
    );
    assert_eq!(queue.task_names(), vec!["once".to_owned()]);
}

#[test]
fn schedules_come_from_the_registered_tasks() {
    let queue: TaskQueue = TaskQueue::memory();
    let body = |_call: TaskCall| async { Ok(Value::Null) };
    queue
        .cron(
            "*/5 * * * *",
            None,
            TaskOptions::new("sweep").label("queue_name", "fast"),
            body,
        )
        .expect("registered");
    queue
        .task(
            TaskOptions::new("both")
                .schedule(ScheduleEntry::interval(TimeDelta::seconds(10)))
                .schedule(ScheduleEntry::default()),
            body,
        )
        .expect("registered");
    queue
        .task(TaskOptions::new("plain"), body)
        .expect("registered");
    let scheduled = queue.scheduled_tasks();
    assert_eq!(scheduled.len(), 2);
    assert_eq!(scheduled[0].task_name, "sweep");
    assert_eq!(scheduled[0].cron.as_deref(), Some("*/5 * * * *"));
    assert!(!scheduled[0].labels.contains_key("schedule"));
    assert!(scheduled[0].labels.contains_key("queue_name"));
    assert_eq!(scheduled[1].interval, Some(TimeDelta::seconds(10)));
    assert_eq!(scheduled[1].schedule_id.len(), 32);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_scheduler_loop_sends_due_schedules_with_their_id() {
    let queue: TaskQueue = TaskQueue::memory();
    let seen: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let sink: Arc<Mutex<Vec<Value>>> = Arc::clone(&seen);
    queue
        .interval(
            TimeDelta::seconds(1),
            TaskOptions::new("tick"),
            move |call: TaskCall| {
                let sink: Arc<Mutex<Vec<Value>>> = Arc::clone(&sink);
                async move {
                    let id: Value = call.labels["schedule_id"].to_json();
                    sink.lock().expect("seen").push(id);
                    Ok(Value::Null)
                }
            },
        )
        .expect("registered");
    let directory: std::path::PathBuf =
        std::env::temp_dir().join(format!("trs-scheduler-{}", uuid::Uuid::new_v4().simple()));
    std::fs::create_dir_all(&directory).expect("a directory");
    let beat: std::path::PathBuf = directory.join("beat");
    queue
        .enable_heartbeat(None, Some(beat.clone()), TimeDelta::seconds(1))
        .expect("enabled");
    queue
        .run_scheduler(tokio::time::sleep(Duration::from_millis(2600)))
        .await
        .expect("ran");
    tokio::time::sleep(Duration::from_millis(50)).await;
    let seen: Vec<Value> = seen.lock().expect("seen").clone();
    assert!(seen.len() >= 2, "{seen:?}");
    assert_eq!(seen[0].as_str().map(str::len), Some(32));
    assert!(seen.iter().all(|id| id == &seen[0]));
    assert!(tempest_rust_sdk::tasks::read_heartbeat(&beat).is_some());
    std::fs::remove_dir_all(&directory).expect("cleaned");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_one_shot_schedule_fires_once() {
    let queue: TaskQueue = TaskQueue::memory();
    let count: Arc<AtomicUsize> = Arc::new(AtomicUsize::new(0));
    let counter: Arc<AtomicUsize> = Arc::clone(&count);
    queue
        .task(
            TaskOptions::new("once").schedule(ScheduleEntry::at(chrono::Utc::now())),
            move |_call: TaskCall| {
                let counter: Arc<AtomicUsize> = Arc::clone(&counter);
                async move {
                    counter.fetch_add(1, Ordering::SeqCst);
                    Ok(Value::Null)
                }
            },
        )
        .expect("registered");
    queue
        .run_scheduler(tokio::time::sleep(Duration::from_millis(2300)))
        .await
        .expect("ran");
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(count.load(Ordering::SeqCst), 1);
}

#[derive(Default)]
struct ScriptedLock {
    renewals: Vec<bool>,
    renewed: AtomicUsize,
    acquired: AtomicUsize,
    released: AtomicBool,
}

impl SchedulerLock for ScriptedLock {
    fn acquire(&self) -> BoxFuture<'_, bool> {
        self.acquired.fetch_add(1, Ordering::SeqCst);
        Box::pin(async { true })
    }

    fn renew(&self) -> BoxFuture<'_, bool> {
        let made: usize = self.renewed.fetch_add(1, Ordering::SeqCst);
        let answer: bool = self.renewals.get(made).copied().unwrap_or(true);
        Box::pin(async move { answer })
    }

    fn release(&self) -> BoxFuture<'_, ()> {
        self.released.store(true, Ordering::SeqCst);
        Box::pin(async {})
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_lease_supervisor_stands_down_and_takes_over_again() {
    let queue: TaskQueue = TaskQueue::memory();
    let lock: Arc<ScriptedLock> = Arc::new(ScriptedLock {
        renewals: vec![true, false],
        ..ScriptedLock::default()
    });
    queue
        .run_scheduler_with_lease(
            lock.clone(),
            Duration::from_millis(20),
            tokio::time::sleep(Duration::from_millis(150)),
        )
        .await
        .expect("ran");
    assert!(
        lock.acquired.load(Ordering::SeqCst) >= 2,
        "re-acquired after losing the lease"
    );
    assert!(lock.renewed.load(Ordering::SeqCst) >= 2);
    assert!(lock.released.load(Ordering::SeqCst));
}

#[test]
fn only_a_broker_with_redis_derives_a_lease() {
    assert!(
        TaskQueue::memory()
            .scheduler_lock(None, 30.0)
            .expect("memory")
            .is_none()
    );
    let refused = TaskQueue::rabbitmq("amqp://localhost")
        .scheduler_lock(None, 30.0)
        .err()
        .expect("no Redis to hold a lease");
    assert!(
        refused
            .to_string()
            .starts_with("lifespan(scheduler=True) needs a lease")
    );
}

#[cfg(feature = "settings")]
fn settings(url: &str) -> tempest_rust_sdk::settings::TaskIqSettings {
    tempest_rust_sdk::settings::TaskIqSettings {
        taskiq_broker_url: url.to_owned(),
        taskiq_result_backend_url: None,
        taskiq_store_results: true,
        taskiq_result_ttl_seconds: 86_400,
        taskiq_worker_heartbeat_file: String::new(),
        taskiq_scheduler_heartbeat_file: String::new(),
        taskiq_heartbeat_seconds: 30,
    }
}

#[cfg(feature = "settings")]
#[test]
fn settings_pick_the_transport_from_the_url() {
    let memory: TaskQueue = TaskQueue::from_settings(&settings("  ")).expect("memory");
    assert!(format!("{memory:?}").contains("\"memory\""));
    let amqp: TaskQueue =
        TaskQueue::from_settings(&settings("amqp://guest:guest@localhost:5672/")).expect("amqp");
    assert!(format!("{amqp:?}").contains("\"amqp\""));
    let refused: TaskQueueError =
        TaskQueue::from_settings(&settings("kafka://broker")).expect_err("unsupported");
    assert_eq!(
        refused.to_string(),
        "TASKIQ_BROKER_URL has an unsupported scheme 'kafka'. Use redis:// or rediss:// for \
         Redis Streams, amqp:// or amqps:// for RabbitMQ, or leave it empty for the in-memory \
         broker."
    );
    let mut beating = settings("");
    beating.taskiq_worker_heartbeat_file = "/tmp/beat".to_owned();
    let queue: TaskQueue = TaskQueue::from_settings(&beating).expect("memory");
    assert!(matches!(
        queue.enable_heartbeat(Some("x".into()), None, TimeDelta::seconds(30)),
        Err(TaskQueueError::Runtime(_))
    ));
}

#[cfg(all(feature = "settings", feature = "tasks-redis"))]
#[test]
fn redis_settings_store_results_and_hold_the_lease_there() {
    let queue: TaskQueue =
        TaskQueue::from_settings(&settings("redis://localhost:6379/3")).expect("redis");
    assert_eq!(
        queue.lock_url().as_deref(),
        Some("redis://localhost:6379/3")
    );
    let mut amqp = settings("amqp://localhost");
    amqp.taskiq_result_backend_url = Some("redis://localhost:6379/4".to_owned());
    let queue: TaskQueue = TaskQueue::from_settings(&amqp).expect("amqp");
    assert_eq!(
        queue.lock_url().as_deref(),
        Some("redis://localhost:6379/4")
    );
}
