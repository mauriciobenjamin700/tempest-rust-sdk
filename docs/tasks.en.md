# Background tasks (TaskIQ)

The `tasks` feature brings the task queue: `TaskQueue` registers tasks,
hands calls to a worker, runs the worker and runs the scheduler (cron,
interval and one-shot), with retries, dead letters, cancellation, progress
and heartbeat files. It is the port of `tempest_fastapi_sdk.tasks`, which
runs on TaskIQ.

```toml
[dependencies]
tempest-rust-sdk = { version = "0.0.0", features = ["tasks"] }
```

| Feature | Python extra | What it brings |
| --- | --- | --- |
| `tasks` | `[tasks]` | In-memory and RabbitMQ queue, cron, scheduler, retries, dead letters, cancellation, progress, heartbeat. |
| `tasks-redis` | `[tasks-redis]` | Redis Streams transport, results in Redis and the scheduler lease (`RedisSchedulerLock`). |

!!! tip "One worker, two SDKs"
    What goes to the broker is TaskIQ's, byte for byte: the `json.dumps`
    of the `TaskiqMessage`, the headers and topology of `taskiq-aio-pika`,
    the Redis Streams entry of `taskiq-redis`. So are the stored result and
    the scheduler lease. A Rust service enqueues a task a Python worker
    runs, and the other way round; a Rust and a Python scheduler replica
    contend for the same lease. The contract test runs the same scenarios
    on both SDKs against a real RabbitMQ and Redis and compares what is
    left in them.

## Register and enqueue

A task is a name and an async function that takes the call (`TaskCall`:
id, name, labels, `args`, `kwargs`) and returns the JSON value or the error
the reader of the result sees (`TaskError`). The name is required: it is
what the worker on the other side looks up.

```rust
use serde_json::{Map, Value, json};
use tempest_rust_sdk::tasks::{
    MemoryResultBackend, RetryPolicy, Task, TaskCall, TaskError, TaskOptions, TaskQueue,
};

# async fn run() -> Result<(), tempest_rust_sdk::tasks::TaskQueueError> {
let tq: TaskQueue = TaskQueue::memory();
tq.with_result_backend(std::sync::Arc::new(MemoryResultBackend::new()));

let send_email: Task = tq.task(
    TaskOptions::new("emails:send")
        .retry(RetryPolicy { max_retries: 5, ..RetryPolicy::default() })
        .timeout(30.0),
    |call: TaskCall| async move {
        let to: &str = call.kwargs["to"].as_str().ok_or_else(|| TaskError::value_error("to"))?;
        Ok(json!({"sent": to}))
    },
)?;

let mut kwargs: Map<String, Value> = Map::new();
kwargs.insert("to".to_owned(), json!("ana@example.com"));
let handle = send_email.enqueue(Vec::new(), kwargs).await?;
let result = handle
    .wait_result(std::time::Duration::from_millis(50), std::time::Duration::from_secs(5))
    .await?;
assert_eq!(result.return_value, json!({"sent": "ana@example.com"}));
# Ok(())
# }
```

- `TaskOptions::label` sets any TaskIQ label: `ack_type`
  (`when_received`, `when_executed`, `when_saved`), `priority`,
  `queue_name`, or one of your own. `timeout` fails the run with
  `TimeoutError`.
- `Task::run` runs the body right here, without a broker, for tests.
- `enqueue_by_name("emails:send", args, kwargs)` sends without knowing the
  task: it is how the API enqueues what the worker registers. The worker
  merges the registered labels under the message's, so the retry policy
  applies to a by-name call too.
- `Task::message` and `TaskQueue::message_by_name` return the message
  (`TaskiqMessage`) without sending it; `encode()` is the broker bytes.

## Transports

| Constructor | Python | Broker |
| --- | --- | --- |
| `TaskQueue::memory()` | `TaskQueue.memory()` | None: `enqueue` runs the task in this process, in the background. An unknown name is `TaskQueueError::Send`. |
| `TaskQueue::rabbitmq(url)` | `TaskQueue.rabbitmq(url)` | Exchange `taskiq` (topic), quorum queue `taskiq` dead-lettering into `taskiq.dead_letter`, prefetch 10. No results unless you attach a backend. |
| `TaskQueue::redis(url, consumer)` | `TaskQueue.redis(url)` | Stream `taskiq`, group `taskiq`, results in the same Redis under `tempest:results:<id>` for 24 h (feature `tasks-redis`). |
| `TaskQueue::from_settings(&s)` | `TaskQueue.from_settings(s)` | The scheme of `TASKIQ_BROKER_URL` decides; empty is the in-memory queue (logged). |

`from_settings` (feature `settings`) reads `TaskIqSettings`: with Redis,
results go to `TASKIQ_RESULT_BACKEND_URL` or to the broker itself unless
`TASKIQ_STORE_RESULTS` is false; with RabbitMQ, only when
`TASKIQ_RESULT_BACKEND_URL` points at a Redis. The heartbeat files of the
settings call `enable_heartbeat`.

```rust
use tempest_rust_sdk::settings::TaskIqSettings;
use tempest_rust_sdk::tasks::TaskQueue;

# fn run(settings: &TaskIqSettings) -> Result<(), tempest_rust_sdk::tasks::TaskQueueError> {
let tq: TaskQueue = TaskQueue::from_settings(settings)?;
# Ok(())
# }
```

## Run the worker

`run_worker(max_async_tasks, shutdown)` consumes the transport and runs
tasks until `shutdown` completes, at most `max_async_tasks` at once
(`DEFAULT_MAX_ASYNC_TASKS` is TaskIQ's `100`).

```rust
use std::time::Duration;

use tempest_rust_sdk::tasks::{DEFAULT_MAX_ASYNC_TASKS, TaskQueue};

# async fn run(tq: TaskQueue) -> Result<(), tempest_rust_sdk::tasks::TaskQueueError> {
tq.run_worker(DEFAULT_MAX_ASYNC_TASKS, tokio::time::sleep(Duration::from_secs(3600)))
.await?;
# Ok(())
# }
```

Each message goes through TaskIQ's `Receiver`:

1. a body that is not a `TaskiqMessage`, or a task this worker does not
   know: logged and **not acknowledged** (the message goes back to the
   queue when the connection closes, as in Python);
2. the registered labels are merged under the message's;
3. the task runs under its `timeout` label;
4. a failure goes through the dead letters and the retry;
5. the result is stored (unless a retry was sent, or the task returns
   `TaskError::no_result()`);
6. the ack happens when `ack_type` says.

`process(body)` does the same on loose bytes, without a transport.

## Retries and dead letters

`enable_retries(3)` installs `SimpleRetryMiddleware`: a task with a
`RetryPolicy` that fails is sent again with the same id and `_retries`
incremented, until `max_retries` attempts were made. `dead_letter(sink, 3)`
receives every call that failed for the last time (`DeadLetter`: task, id,
exception, attempts, `args`, `kwargs`). Use the same `3` on both.

```rust
use std::sync::Arc;

use tempest_rust_sdk::core::BoxError;
use tempest_rust_sdk::tasks::{DeadLetter, TaskQueue};

# fn run(tq: &TaskQueue) {
tq.enable_retries(3);
tq.dead_letter(
    Arc::new(|dead: DeadLetter| async move {
        eprintln!("{} failed for good: {}", dead.task_name, dead.exception);
        Ok::<(), BoxError>(())
    }),
    3,
);
# }
```

## Schedule

`cron` and `interval` register a task with its schedule in the `schedule`
label, in the text Python writes. The builders give the expression without
writing cron by hand, and `CronOffsetEnum` gives the fixed offset.

```rust
use chrono::TimeDelta;
use serde_json::Value;
use tempest_rust_sdk::tasks::{CronOffsetEnum, TaskCall, TaskOptions, TaskQueue, weekdays};

# fn run(tq: &TaskQueue) -> Result<(), tempest_rust_sdk::tasks::TaskQueueError> {
tq.cron(
    &weekdays(9, 0)?,
    Some(CronOffsetEnum::Brasilia.offset()),
    TaskOptions::new("reports:daily"),
    |_call: TaskCall| async { Ok(Value::Null) },
)?;
tq.interval(
    TimeDelta::seconds(30),
    TaskOptions::new("poll:inbox"),
    |_call: TaskCall| async { Ok(Value::Null) },
)?;
# Ok(())
# }
```

Matching is a port of `pycron` (D44): day of month and day of week are
OR-ed when neither is `*`, `a-b/n` counts from `a`, and the offset is added
to UTC before matching. `next_runs` tells when an expression fires, minute
by minute, from an instant of yours.

`run_scheduler(shutdown)` is TaskIQ's `SchedulerLoop`: every wall-clock
second it sends what is due, with a `schedule_id` label. With more than one
replica use `run_scheduler_with_lease`: only the lease holder schedules.

```rust
use std::time::Duration;

use tempest_rust_sdk::tasks::{DEFAULT_LOCK_TTL_SECONDS, TaskQueue};

# async fn run(tq: TaskQueue) -> Result<(), tempest_rust_sdk::tasks::TaskQueueError> {
if let Some(lock) = tq.scheduler_lock(None, DEFAULT_LOCK_TTL_SECONDS)? {
    tq.run_scheduler_with_lease(
        lock,
        Duration::from_secs_f64(DEFAULT_LOCK_TTL_SECONDS / 3.0),
        std::future::pending(),
    )
    .await?;
}
# Ok(())
# }
```

`RedisSchedulerLock` sends `redis-py`'s lock commands (`SET NX PX`, and the
Lua scripts that renew and release after checking the token) on the key
`tempest:tasks:scheduler` for 30 s. Two services on one Redis need
different names (`with_options`).

## Cancellation and progress

`run_cancellable(work, interrupted, poll, stop_event)` waits for the work
and, every `poll` seconds, asks the predicate; `true` drops the work and
returns `CancellableError::Interrupted`. A predicate error (the database
blinked) is logged and the next round tries again.

`PhasePlan` turns measured phases (`Phase`: weight, seconds, seconds per
thousand characters) into the fraction to write; `ProgressTracker` runs a
phase writing progress to a `ProgressSink` of yours and honouring
cancellation.

## Heartbeat

`enable_heartbeat(worker_file, scheduler_file, every)` makes the worker and
the scheduler rewrite a file with the UTC time (`2026-01-01T12:00:00Z`).
`is_heartbeat_fresh(path, max_age, None)` is the container healthcheck; it
reads either SDK's file.

## Different from Python

| Where | Python | Rust |
| --- | --- | --- |
| `cron_offset` as an IANA key (`"America/Sao_Paulo"`) | Accepted when the image has `tzdata`. | Refused with Python's message: only `±HH:MM` and `CronOffsetEnum` (D44). |
| Zero cron step (`*/0`) | `ZeroDivisionError` kills the scheduler loop, and no task is scheduled any more. | `CronValueError`: the loop skips the expression and logs, the others go on. |
| Stored `TimeoutError` | Carries anyio's `CancelledError` as `exc_context`. | No `exc_context`. Same type, message and module. |
| Task name | `module:function` by default; registering a name again overwrites. | Required (`TaskOptions::new`); a repeat is `TaskQueueError::Value`. |
| Parameter validation | TaskIQ casts `args`/`kwargs` by the signature. | The body gets the JSON and converts it. |
| `pickle` serializer | Opt-in. | Not ported: reading a pickle runs code. |
| Redis Streams `XAUTOCLAIM` | Under an `autoclaim:<group>:<stream>` lock. | Without the lock: `XAUTOCLAIM` is atomic already. |
| Lease token | `uuid1().hex`. | `uuid4` in hex (32 digits, same shape). |
| `on_startup`/`on_shutdown`/`use`, `TaskDef`, `AsyncTaskScheduler`, `TaskMetrics`, `JobStore`, stages | Exist. | Not ported yet (see the CHANGELOG). |

## Recap

- `TaskQueue::memory`/`rabbitmq`/`redis`/`from_settings`; `task`, `cron`
  and `interval` register; `enqueue`/`enqueue_by_name` send.
- `run_worker` runs the tasks; `enable_retries` and `dead_letter` handle
  failure.
- `run_scheduler_with_lease` schedules on one replica only.
- `run_cancellable`, `ProgressTracker` and `enable_heartbeat` for long work
  and the healthcheck.
