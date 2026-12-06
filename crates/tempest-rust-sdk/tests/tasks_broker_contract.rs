//! Contract tests: the task queue declares, publishes and works on a real
//! `RabbitMQ` and a real Redis as Python's `TaskQueue` does over `TaskIQ`,
//! and the scheduler lease and cancellation behave the same.
//!
//! `tests/fixtures/tasks_broker.json` is recorded by
//! `scripts/python_tasks_broker_fixtures.py` (pinned v0.385.0, `TaskIQ`
//! 0.12.6, `taskiq-aio-pika` 0.6.0, `taskiq-redis` 1.2.3) against the
//! disposable brokers of `make test`: Redis databases 12 (results of the
//! `RabbitMQ` worker), 13 (Streams) and 14 (lease), one vhost per
//! scenario.

#![cfg(all(feature = "tasks-redis", feature = "http"))]

mod rabbitmq_support;
mod redis_support;

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;

use serde_json::{Map, Value, json};
use tempest_rust_sdk::cache::redis;
use tempest_rust_sdk::core::BoxError;
use tempest_rust_sdk::tasks::{
    CancellableError, DeadLetter, DeadLetterSink, Interrupted, RedisResultBackend,
    RedisSchedulerLock, ResultBackend as _, RetryPolicy, SchedulerLock, StageInterruptedError,
    Task, TaskCall, TaskError, TaskOptions, TaskQueue, TaskQueueError, run_cancellable,
};

use rabbitmq_support::{broker_state, create_vhost, drop_vhost, take, until};
use redis_support::{dump, flush, raw, redis_url};

const FIXTURES: &str = include_str!("fixtures/tasks_broker.json");

static FIXTURE: LazyLock<Value> =
    LazyLock::new(|| serde_json::from_str(FIXTURES).expect("valid JSON"));

const RESULT_DB: u8 = 12;
const STREAM_DB: u8 = 13;
const LOCK_DB: u8 = 14;

/// The `exc_context` Python's `TimeoutError` carries (anyio's cancelled
/// scope), which the Rust worker does not write (D11).
const TIMEOUT_CONTEXT: &str = "{\"exc_type\": \"CancelledError\", \"exc_message\": \
     [\"Cancelled via cancel scope <scope>; reason: deadline exceeded\"], \"exc_module\": \
     \"asyncio.exceptions\", \"exc_cause\": null, \"exc_context\": null, \
     \"exc_suppress_context\": false}";

type Call = (&'static str, Vec<Value>, Map<String, Value>, bool);

fn calls() -> Vec<Call> {
    let kwargs = |value: Value| value.as_object().expect("an object").clone();
    vec![
        ("math:add", vec![], kwargs(json!({"a": 2, "b": 3})), false),
        (
            "echo",
            vec![json!("x"), json!(1.5)],
            kwargs(json!({"k": "café"})),
            false,
        ),
        ("fail:value", vec![json!(7)], Map::new(), false),
        ("fail:noretry", vec![], Map::new(), false),
        ("slow:timeout", vec![], Map::new(), false),
        ("ghost:task", vec![json!(1)], Map::new(), true),
        ("math:add", vec![], kwargs(json!({"a": 10, "b": -4})), true),
    ]
}

fn counted(queue: &TaskQueue) {
    let counter: Arc<AtomicUsize> = Arc::new(AtomicUsize::new(1));
    queue.with_id_generator(Arc::new(move || {
        format!("{:032x}", counter.fetch_add(1, Ordering::SeqCst))
    }));
}

fn register(queue: &TaskQueue) -> Vec<Task> {
    let add = |call: TaskCall| async move {
        let a: i64 = call.kwargs["a"].as_i64().expect("an int");
        let b: i64 = call.kwargs["b"].as_i64().expect("an int");
        Ok(json!(a + b))
    };
    let echo =
        |call: TaskCall| async move { Ok(json!({"args": call.args, "kwargs": call.kwargs})) };
    let fail_value = |_call: TaskCall| async { Err(TaskError::value_error("boom")) };
    let fail_noretry = |_call: TaskCall| async { Err(TaskError::runtime_error("nope")) };
    let slow = |_call: TaskCall| async {
        tokio::time::sleep(Duration::from_secs(5)).await;
        Ok(Value::Null)
    };
    vec![
        queue
            .task(TaskOptions::new("math:add"), add)
            .expect("registered"),
        queue
            .task(TaskOptions::new("echo"), echo)
            .expect("registered"),
        queue
            .task(
                TaskOptions::new("fail:value").retry(RetryPolicy {
                    max_retries: 3,
                    ..RetryPolicy::default()
                }),
                fail_value,
            )
            .expect("registered"),
        queue
            .task(TaskOptions::new("fail:noretry"), fail_noretry)
            .expect("registered"),
        queue
            .task(TaskOptions::new("slow:timeout").timeout(0.2), slow)
            .expect("registered"),
    ]
}

async fn enqueue_all(queue: &TaskQueue, tasks: &[Task]) {
    for (name, args, kwargs, by_name) in calls() {
        if by_name {
            queue
                .enqueue_by_name(name, args, kwargs)
                .await
                .expect("sent");
        } else {
            let task: &Task = tasks
                .iter()
                .find(|task| task.task_name() == name)
                .expect("registered");
            task.enqueue(args, kwargs).await.expect("sent");
        }
    }
}

type Letters = Arc<Mutex<Vec<Value>>>;

fn sink(letters: &Letters) -> Arc<dyn DeadLetterSink> {
    let letters: Letters = Arc::clone(letters);
    Arc::new(move |dead: DeadLetter| {
        let letters: Letters = Arc::clone(&letters);
        async move {
            let repr = dead.exception.repr();
            let args: Vec<String> = repr
                .exc_message
                .iter()
                .map(|arg| arg.as_str().map_or_else(|| arg.to_string(), str::to_owned))
                .collect();
            letters.lock().expect("letters").push(json!({
                "task_name": dead.task_name,
                "task_id": dead.task_id,
                "exception": [repr.exc_type, args],
                "retries": dead.retries,
                "args": dead.args,
                "kwargs": dead.kwargs,
            }));
            Ok::<(), BoxError>(())
        }
    })
}

/// The recorder's `SECONDS_RE` substitution.
fn without_seconds(value: &str) -> String {
    let marker: &str = "\"execution_time\": ";
    let Some(start) = value.find(marker) else {
        return value.to_owned();
    };
    let rest: &str = &value[start + marker.len()..];
    let end: usize = rest
        .find(|character: char| !matches!(character, '-' | '0'..='9' | '.' | 'e' | '+'))
        .unwrap_or(rest.len());
    format!("{}{marker}\"<seconds>\"{}", &value[..start], &rest[end..])
}

fn normalized_dump(dumped: &Value) -> Value {
    let mut entries: Vec<Value> = dumped.as_array().expect("entries").clone();
    for entry in &mut entries {
        if let Some(text) = entry["value"].as_str() {
            entry["value"] = json!(without_seconds(text));
        }
    }
    Value::Array(entries)
}

/// The recorded dump with the timeout's `exc_context` written as Rust
/// writes it (D11).
fn expected_results(recorded: &Value) -> Value {
    let mut entries: Vec<Value> = recorded.as_array().expect("entries").clone();
    for entry in &mut entries {
        if let Some(text) = entry["value"].as_str() {
            entry["value"] = json!(text.replace(TIMEOUT_CONTEXT, "null"));
        }
    }
    Value::Array(entries)
}

fn spawn_worker(
    queue: &TaskQueue,
) -> (
    tokio::sync::oneshot::Sender<()>,
    tokio::task::JoinHandle<()>,
) {
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let worker: TaskQueue = queue.clone();
    let handle = tokio::spawn(async move {
        worker
            .run_worker(1, async {
                let _ = stopped.await;
            })
            .await
            .expect("the worker ran");
    });
    (stop, handle)
}

async fn result_keys(db: u8) -> usize {
    let mut connection = raw(db).await;
    let keys: Vec<String> = redis::cmd("KEYS")
        .arg("tempest:results:*")
        .query_async(&mut connection)
        .await
        .expect("KEYS");
    keys.len()
}

#[tokio::test(flavor = "multi_thread")]
async fn rabbitmq_topology_and_messages_are_taskiqs() {
    let vhost: &str = "rust-tasks";
    let url: String = create_vhost(vhost).await;
    let client: TaskQueue = TaskQueue::rabbitmq(&url);
    counted(&client);
    let tasks: Vec<Task> = register(&client);
    client.connect().await.expect("connected");
    assert_eq!(broker_state(vhost).await, FIXTURE["amqp"]["topology"]);
    enqueue_all(&client, &tasks).await;
    client.disconnect().await;
    assert_eq!(
        json!(take(vhost, "taskiq", 100).await),
        FIXTURE["amqp"]["publish"]
    );
    drop_vhost(vhost).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_rabbitmq_worker_stores_retries_and_dead_letters_as_taskiq() {
    let vhost: &str = "rust-tasks-worker";
    let url: String = create_vhost(vhost).await;
    flush(RESULT_DB).await;
    let queue: TaskQueue = TaskQueue::rabbitmq(&url);
    counted(&queue);
    queue.with_result_backend(Arc::new(
        RedisResultBackend::new(&redis_url(RESULT_DB), 86_400, "tempest:results").expect("a URL"),
    ));
    let tasks: Vec<Task> = register(&queue);
    queue.enable_retries(3);
    let letters: Letters = Arc::new(Mutex::new(Vec::new()));
    queue.dead_letter(sink(&letters), 3);
    queue.connect().await.expect("connected");
    enqueue_all(&queue, &tasks).await;
    let (stop, worker) = spawn_worker(&queue);
    until("six results and three dead letters", || {
        let letters: Letters = Arc::clone(&letters);
        async move { result_keys(RESULT_DB).await == 6 && letters.lock().expect("letters").len() == 3 }
    })
    .await;
    let _ = stop.send(());
    worker.await.expect("joined");
    queue.disconnect().await;
    let recorded: &Value = &FIXTURE["amqp"]["worker"];
    assert_eq!(
        normalized_dump(&dump(RESULT_DB).await),
        expected_results(&recorded["results"])
    );
    assert_eq!(
        json!(*letters.lock().expect("letters")),
        recorded["dead_letters"]
    );
    assert_eq!(json!(take(vhost, "taskiq", 100).await), recorded["left"]);
    assert_eq!(
        json!(take(vhost, "taskiq.dead_letter", 100).await),
        recorded["dead_letter_queue"]
    );
    drop_vhost(vhost).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failed_attempt_is_sent_again_with_its_retry_count() {
    let vhost: &str = "rust-tasks-retry";
    let url: String = create_vhost(vhost).await;
    let queue: TaskQueue = TaskQueue::rabbitmq(&url);
    counted(&queue);
    let backend: Arc<tempest_rust_sdk::tasks::MemoryResultBackend> =
        Arc::new(tempest_rust_sdk::tasks::MemoryResultBackend::new());
    queue.with_result_backend(backend.clone());
    let tasks: Vec<Task> = register(&queue);
    queue.enable_retries(3);
    queue.connect().await.expect("connected");
    let mut kwargs: Map<String, Value> = Map::new();
    kwargs.insert("flag".to_owned(), json!(true));
    tasks[2]
        .enqueue(vec![json!(7)], kwargs)
        .await
        .expect("sent");
    let sent: Vec<Value> = take(vhost, "taskiq", 1).await;
    let body: &str = sent[0]["payload"].as_str().expect("a payload");
    queue.process(body.as_bytes()).await;
    queue.disconnect().await;
    let recorded: &Value = &FIXTURE["amqp"]["retry_message"];
    assert_eq!(json!(take(vhost, "taskiq", 100).await), recorded["queued"]);
    let stored: bool = backend
        .is_result_ready(&format!("{:032x}", 1))
        .await
        .expect("asked");
    assert_eq!(
        json!(stored),
        json!(!recorded["results"].as_array().expect("results").is_empty())
    );
    drop_vhost(vhost).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn redis_streams_carry_and_work_tasks_as_taskiq() {
    flush(STREAM_DB).await;
    let url: String = redis_url(STREAM_DB);
    let recorded: &Value = &FIXTURE["stream"];
    let client: TaskQueue = TaskQueue::redis(&url, None).expect("a URL");
    counted(&client);
    let tasks: Vec<Task> = register(&client);
    client.connect().await.expect("connected");
    assert_eq!(dump(STREAM_DB).await, recorded["after_connect"]);
    enqueue_all(&client, &tasks).await;
    assert_eq!(dump(STREAM_DB).await, recorded["after_publish"]);
    client.disconnect().await;
    let worker: TaskQueue = TaskQueue::redis(&url, Some("worker-1".to_owned())).expect("a URL");
    counted(&worker);
    register(&worker);
    worker.enable_retries(3);
    let letters: Letters = Arc::new(Mutex::new(Vec::new()));
    worker.dead_letter(sink(&letters), 3);
    let (stop, running) = spawn_worker(&worker);
    until("six results and three dead letters", || {
        let letters: Letters = Arc::clone(&letters);
        async move { result_keys(STREAM_DB).await == 6 && letters.lock().expect("letters").len() == 3 }
    })
    .await;
    let _ = stop.send(());
    running.await.expect("joined");
    assert_eq!(
        normalized_dump(&dump(STREAM_DB).await),
        expected_results(&recorded["after_worker"])
    );
    assert_eq!(
        json!(*letters.lock().expect("letters")),
        recorded["dead_letters"]
    );
}

async fn lock_state(name: &str) -> Value {
    let mut connection = raw(LOCK_DB).await;
    let value: Option<String> = redis::cmd("GET")
        .arg(name)
        .query_async(&mut connection)
        .await
        .expect("GET");
    let pttl: i64 = redis::cmd("PTTL")
        .arg(name)
        .query_async(&mut connection)
        .await
        .expect("PTTL");
    let value: Option<String> = value.map(|text| {
        if text.len() == 32 && text.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            "<token>".to_owned()
        } else {
            text
        }
    });
    json!({"value": value, "pttl": pttl})
}

async fn command(arguments: &[&str]) {
    let mut connection = raw(LOCK_DB).await;
    let mut command: redis::Cmd = redis::cmd(arguments[0]);
    for argument in &arguments[1..] {
        command.arg(*argument);
    }
    command
        .query_async::<()>(&mut connection)
        .await
        .expect("a command");
}

#[tokio::test(flavor = "multi_thread")]
async fn the_scheduler_lease_is_redis_pys_lock() {
    flush(LOCK_DB).await;
    let url: String = redis_url(LOCK_DB);
    let name: &str = "tempest:tasks:scheduler";
    let first: RedisSchedulerLock = RedisSchedulerLock::from_url(&url).expect("a URL");
    let second: RedisSchedulerLock = RedisSchedulerLock::from_url(&url).expect("a URL");
    let custom: RedisSchedulerLock =
        RedisSchedulerLock::with_options(&url, "svc:lease", 2.5).expect("a URL");
    let mut steps: Vec<Value> = Vec::new();
    let mut step = async |what: &str, answer: Value, key: &str| {
        let mut entry: Value = json!({"step": what, "answer": answer});
        let state: Value = lock_state(key).await;
        entry["value"] = state["value"].clone();
        entry["pttl"] = state["pttl"].clone();
        steps.push(entry);
    };
    step(
        "first.renew before acquire",
        json!(first.renew().await),
        name,
    )
    .await;
    step("first.acquire", json!(first.acquire().await), name).await;
    step("second.acquire", json!(second.acquire().await), name).await;
    step("first.renew", json!(first.renew().await), name).await;
    step("second.renew", json!(second.renew().await), name).await;
    command(&["SET", name, "taken-over", "PX", "10000"]).await;
    step(
        "first.renew after takeover",
        json!(first.renew().await),
        name,
    )
    .await;
    step(
        "first.acquire after takeover",
        json!(first.acquire().await),
        name,
    )
    .await;
    command(&["DEL", name]).await;
    step(
        "second.acquire after expiry",
        json!(second.acquire().await),
        name,
    )
    .await;
    first.release().await;
    step("first.release (not held)", Value::Null, name).await;
    second.release().await;
    step("second.release", Value::Null, name).await;
    second.release().await;
    step("second.release again", Value::Null, name).await;
    step("custom.acquire", json!(custom.acquire().await), "svc:lease").await;
    command(&["PEXPIRE", "svc:lease", "1000"]).await;
    step("custom.renew", json!(custom.renew().await), "svc:lease").await;
    custom.release().await;
    step("custom.release", Value::Null, "svc:lease").await;
    assert_eq!(json!(steps), FIXTURE["lock"]["steps"]);
    for case in FIXTURE["lock"]["refused"].as_array().expect("cases") {
        let ttl: f64 = case["ttl_seconds"].as_f64().expect("a TTL");
        match RedisSchedulerLock::with_options(&url, name, ttl) {
            Err(TaskQueueError::Value(message)) => assert_eq!(message, case["error"]),
            other => panic!("not refused: {other:?}"),
        }
    }
}

#[derive(Debug)]
struct KeyError;

impl std::fmt::Display for KeyError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("'missing'")
    }
}

struct Cancelled(Arc<AtomicBool>);

impl Drop for Cancelled {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

async fn cancellation_case(
    name: &str,
    answers: Vec<Option<bool>>,
    finishes: bool,
    fails: bool,
    poll: f64,
) -> Value {
    let calls: Arc<AtomicUsize> = Arc::new(AtomicUsize::new(0));
    let cancelled: Arc<AtomicBool> = Arc::new(AtomicBool::new(false));
    let answers: Arc<Vec<Option<bool>>> = Arc::new(answers);
    let counter: Arc<AtomicUsize> = Arc::clone(&calls);
    let interrupted: Interrupted = Arc::new(move || {
        let made: usize = counter.fetch_add(1, Ordering::SeqCst);
        let answer: Option<bool> = answers[made.min(answers.len() - 1)];
        Box::pin(async move { answer.ok_or_else(|| BoxError::from("db")) })
    });
    let flag: Arc<AtomicBool> = Arc::clone(&cancelled);
    let work = async move {
        if finishes {
            return Ok("done");
        }
        if fails {
            return Err(KeyError);
        }
        let guard: Cancelled = Cancelled(flag);
        tokio::time::sleep(Duration::from_secs(3600)).await;
        std::mem::forget(guard);
        Ok("late")
    };
    let outcome: Value = match run_cancellable(work, interrupted, poll, None).await {
        Ok(value) => json!({"value": value}),
        Err(CancellableError::Interrupted(StageInterruptedError)) => json!({"interrupted": true}),
        Err(CancellableError::InvalidPoll) => {
            json!({"error": ["ValueError", "poll_seconds must be positive"]})
        }
        Err(CancellableError::Work(error)) => json!({"error": ["KeyError", error.to_string()]}),
    };
    let mut case: Value = json!({"case": name});
    for (key, value) in outcome.as_object().expect("an outcome") {
        case[key] = value.clone();
    }
    case["predicate_calls"] = json!(calls.load(Ordering::SeqCst));
    case["work_cancelled"] = json!(cancelled.load(Ordering::SeqCst));
    case
}

#[tokio::test]
async fn cancellation_stops_the_work_as_python_does() {
    let cases: Vec<Value> = vec![
        cancellation_case("finishes_first", vec![Some(false)], true, false, 0.01).await,
        cancellation_case(
            "stops_on_third_poll",
            vec![Some(false), Some(false), Some(true)],
            false,
            false,
            0.01,
        )
        .await,
        cancellation_case(
            "predicate_errors_are_skipped",
            vec![None, None, Some(true)],
            false,
            false,
            0.01,
        )
        .await,
        cancellation_case(
            "work_error_propagates",
            vec![Some(false)],
            false,
            true,
            0.01,
        )
        .await,
        cancellation_case("zero_poll_refused", vec![Some(false)], true, false, 0.0).await,
        cancellation_case(
            "negative_poll_refused",
            vec![Some(false)],
            true,
            false,
            -1.0,
        )
        .await,
    ];
    assert_eq!(json!(cases), FIXTURE["cancellation"]);
}

#[tokio::test]
async fn python_published_messages_run_on_a_rust_worker() {
    let queue: TaskQueue = TaskQueue::memory();
    let backend: Arc<tempest_rust_sdk::tasks::MemoryResultBackend> =
        Arc::new(tempest_rust_sdk::tasks::MemoryResultBackend::new());
    queue.with_result_backend(backend.clone());
    register(&queue);
    for message in FIXTURE["amqp"]["publish"].as_array().expect("messages") {
        queue
            .process(message["payload"].as_str().expect("a payload").as_bytes())
            .await;
    }
    let stored = async |id: u32| {
        let task_id: String = format!("{id:032x}");
        if backend.is_result_ready(&task_id).await.expect("asked") {
            let result = backend.get_result(&task_id).await.expect("stored");
            json!([result.is_err, result.return_value])
        } else {
            Value::Null
        }
    };
    assert_eq!(stored(1).await, json!([false, 5]));
    assert_eq!(
        stored(2).await,
        json!([false, {"args": ["x", 1.5], "kwargs": {"k": "café"}}])
    );
    assert_eq!(stored(3).await, json!([true, null]));
    assert_eq!(stored(6).await, Value::Null);
    assert_eq!(stored(7).await, json!([false, 6]));
}
