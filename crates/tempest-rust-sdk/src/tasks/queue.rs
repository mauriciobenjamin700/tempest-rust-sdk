//! The task queue facade: Python's `TaskQueue`, `Task` and the `TaskIQ`
//! kicker they wrap.
//!
//! A [`TaskQueue`] owns one transport (in-memory, `RabbitMQ` or Redis
//! Streams), the registered tasks, the optional result backend and the
//! opt-in retry and dead-letter behaviour. The same object enqueues,
//! runs the worker ([`TaskQueue::run_worker`]) and runs the scheduler
//! ([`TaskQueue::run_scheduler`]).

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock, RwLockReadGuard, RwLockWriteGuard};
use std::time::Duration;

use chrono::TimeDelta;
use indexmap::IndexMap;
use serde_json::{Map, Value};

use super::error::{TaskError, TaskQueueError};
use super::labels::{LabelValue, Labels};
use super::message::TaskiqMessage;
use super::observability::{DeadLetterSink, RetryPolicy};
use super::result::{ResultBackend, TaskiqResult};
use super::schedule::{ScheduleEntry, schedule_label};
use super::transport::AmqpTransport;
#[cfg(feature = "tasks-redis")]
use super::transport::StreamTransport;
use crate::core::BoxFuture;

/// What a task body receives: the call as the worker decoded it.
#[derive(Debug, Clone, PartialEq)]
pub struct TaskCall {
    /// The invocation id.
    pub task_id: String,
    /// The registered task name.
    pub task_name: String,
    /// The message labels, the registered ones merged under them.
    pub labels: Labels,
    /// Positional arguments.
    pub args: Vec<Value>,
    /// Keyword arguments.
    pub kwargs: Map<String, Value>,
}

/// A task body: the call in, the JSON return value (or the Python
/// exception a reader of the result sees) out.
pub type TaskHandler =
    Arc<dyn Fn(TaskCall) -> BoxFuture<'static, Result<Value, TaskError>> + Send + Sync>;

/// Makes the id of each sent call: `TaskIQ`'s `task_id_generator`,
/// `uuid4().hex` by default.
pub type IdGenerator = Arc<dyn Fn() -> String + Send + Sync>;

/// How a task is registered: the arguments of Python's `TaskQueue.task`.
///
/// The name is required: Python's `module:function` default has no Rust
/// counterpart (D11).
#[derive(Debug, Clone, PartialEq)]
pub struct TaskOptions {
    name: String,
    retry: Option<RetryPolicy>,
    labels: Labels,
    schedule: Vec<ScheduleEntry>,
}

impl TaskOptions {
    /// A task registered under `name`, without labels.
    #[must_use]
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            retry: None,
            labels: Labels::new(),
            schedule: Vec::new(),
        }
    }

    /// The same options with a retry policy: its labels come first.
    #[must_use]
    pub fn retry(mut self, policy: RetryPolicy) -> Self {
        self.retry = Some(policy);
        self
    }

    /// The same options with one more `TaskIQ` label (`timeout`,
    /// `ack_type`, `priority`, `queue_name`, or one of your own).
    #[must_use]
    pub fn label(mut self, name: impl Into<String>, value: impl Into<LabelValue>) -> Self {
        self.labels.insert(name.into(), value.into());
        self
    }

    /// The same options with a `timeout` label: the run fails with
    /// `TimeoutError` after `seconds`.
    #[must_use]
    pub fn timeout(self, seconds: f64) -> Self {
        self.label("timeout", seconds)
    }

    /// The same options with one more schedule entry (Python's
    /// `schedule=` list, for `time` triggers or several triggers).
    #[must_use]
    pub fn schedule(mut self, entry: ScheduleEntry) -> Self {
        self.schedule.push(entry);
        self
    }

    /// The registered name.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    fn task_labels(&self, schedule_first: bool) -> Labels {
        let mut labels: Labels = Labels::new();
        let schedule: Option<LabelValue> =
            (!self.schedule.is_empty()).then(|| LabelValue::Repr(schedule_label(&self.schedule)));
        if schedule_first && let Some(schedule) = schedule.clone() {
            labels.insert("schedule".to_owned(), schedule);
        }
        if let Some(retry) = &self.retry {
            labels.extend(retry.as_labels());
        }
        for (name, value) in &self.labels {
            labels.insert(name.clone(), value.clone());
        }
        if !schedule_first && let Some(schedule) = schedule {
            labels.insert("schedule".to_owned(), schedule);
        }
        labels
    }
}

/// One registered task as the worker keeps it.
pub(crate) struct Registered {
    pub(crate) labels: Labels,
    pub(crate) handler: TaskHandler,
    pub(crate) schedule: Vec<ScheduleEntry>,
}

/// The broker a queue talks to.
pub(crate) enum Transport {
    /// `taskiq.InMemoryBroker`: the sending process runs the task.
    Memory,
    /// `taskiq_aio_pika.AioPikaBroker`.
    Amqp(AmqpTransport),
    /// `taskiq_redis.RedisStreamBroker`.
    #[cfg(feature = "tasks-redis")]
    Stream(StreamTransport),
}

/// The heartbeat files a queue writes.
#[derive(Debug, Clone, Default)]
pub(crate) struct HeartbeatFiles {
    pub(crate) worker: Option<std::path::PathBuf>,
    pub(crate) scheduler: Option<std::path::PathBuf>,
    pub(crate) every: Duration,
}

pub(crate) struct Inner {
    pub(crate) transport: Transport,
    pub(crate) tasks: RwLock<IndexMap<String, Registered>>,
    pub(crate) backend: RwLock<Option<Arc<dyn ResultBackend>>>,
    pub(crate) retries: RwLock<Option<i64>>,
    pub(crate) dead_letters: RwLock<Vec<(Arc<dyn DeadLetterSink>, i64)>>,
    pub(crate) unknown_warned: RwLock<std::collections::HashSet<String>>,
    pub(crate) id_generator: RwLock<IdGenerator>,
    pub(crate) lock_url: RwLock<Option<String>>,
    pub(crate) heartbeat: RwLock<Option<HeartbeatFiles>>,
    pub(crate) started: AtomicBool,
}

pub(crate) fn read<T>(lock: &RwLock<T>) -> RwLockReadGuard<'_, T> {
    lock.read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

pub(crate) fn write<T>(lock: &RwLock<T>) -> RwLockWriteGuard<'_, T> {
    lock.write()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// A typed facade over a `TaskIQ`-compatible broker plus its scheduler:
/// Python's `TaskQueue`. Cheap to clone; clones share everything.
#[derive(Clone)]
pub struct TaskQueue {
    pub(crate) inner: Arc<Inner>,
}

impl std::fmt::Debug for TaskQueue {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let transport: &str = match self.inner.transport {
            Transport::Memory => "memory",
            Transport::Amqp(_) => "amqp",
            #[cfg(feature = "tasks-redis")]
            Transport::Stream(_) => "redis",
        };
        formatter
            .debug_struct("TaskQueue")
            .field("transport", &transport)
            .field("tasks", &self.task_names())
            .finish_non_exhaustive()
    }
}

impl TaskQueue {
    fn with_transport(transport: Transport, lock_url: Option<String>) -> Self {
        Self {
            inner: Arc::new(Inner {
                transport,
                tasks: RwLock::new(IndexMap::new()),
                backend: RwLock::new(None),
                retries: RwLock::new(None),
                dead_letters: RwLock::new(Vec::new()),
                unknown_warned: RwLock::new(std::collections::HashSet::new()),
                id_generator: RwLock::new(Arc::new(|| uuid::Uuid::new_v4().simple().to_string())),
                lock_url: RwLock::new(lock_url),
                heartbeat: RwLock::new(None),
                started: AtomicBool::new(false),
            }),
        }
    }

    /// The in-memory queue: Python's `TaskQueue.memory()`. Enqueueing runs
    /// the task in this process, in the background; for tests and a dev
    /// box without a broker.
    #[must_use]
    pub fn memory() -> Self {
        Self::with_transport(Transport::Memory, None)
    }

    /// A `RabbitMQ` queue: Python's `TaskQueue.rabbitmq(url)`. Results are
    /// not stored unless a backend is attached
    /// ([`with_result_backend`](Self::with_result_backend)).
    #[must_use]
    pub fn rabbitmq(url: &str) -> Self {
        Self::with_transport(Transport::Amqp(AmqpTransport::new(url)), None)
    }

    /// A Redis Streams queue storing results in the same Redis: Python's
    /// `TaskQueue.redis(url)` with its defaults.
    ///
    /// `consumer_name` names this worker in the consumer group (a random
    /// UUID by default).
    ///
    /// # Errors
    ///
    /// [`TaskQueueError::Redis`] when the URL does not parse.
    #[cfg(feature = "tasks-redis")]
    pub fn redis(url: &str, consumer_name: Option<String>) -> Result<Self, TaskQueueError> {
        let queue: Self = Self::with_transport(
            Transport::Stream(StreamTransport::new(url, consumer_name)?),
            Some(url.to_owned()),
        );
        queue.with_result_backend(Arc::new(super::result::RedisResultBackend::new(
            url,
            super::result::DEFAULT_RESULT_TTL_SECONDS,
            super::result::DEFAULT_RESULT_PREFIX,
        )?));
        Ok(queue)
    }

    /// Store results in `backend` (Python's `with_result_backend`, and
    /// `_attach_redis_results` for `RabbitMQ`).
    pub fn with_result_backend(&self, backend: Arc<dyn ResultBackend>) -> &Self {
        *write(&self.inner.backend) = Some(backend);
        self
    }

    /// Make task ids with `generator` instead of `uuid4().hex`.
    pub fn with_id_generator(&self, generator: IdGenerator) -> &Self {
        *write(&self.inner.id_generator) = generator;
        self
    }

    /// The Redis URL the scheduler lease lives on, when the queue has one
    /// (the Redis transport's, or the result backend's).
    #[must_use]
    pub fn lock_url(&self) -> Option<String> {
        read(&self.inner.lock_url).clone()
    }

    /// Set the Redis URL of the scheduler lease.
    pub fn with_lock_url(&self, url: impl Into<String>) -> &Self {
        *write(&self.inner.lock_url) = Some(url.into());
        self
    }

    /// The registered task names, in registration order.
    #[must_use]
    pub fn task_names(&self) -> Vec<String> {
        read(&self.inner.tasks).keys().cloned().collect()
    }

    /// Register `handler` as a task: Python's `TaskQueue.task`.
    ///
    /// The labels are the retry policy's, then the options' own, then the
    /// `schedule` (when entries were given), as Python orders them.
    ///
    /// # Errors
    ///
    /// [`TaskQueueError::Value`] when the name is empty or already taken.
    pub fn task<F, Fut>(&self, options: TaskOptions, handler: F) -> Result<Task, TaskQueueError>
    where
        F: Fn(TaskCall) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<Value, TaskError>> + Send + 'static,
    {
        let labels: Labels = options.task_labels(false);
        self.register(options, labels, handler)
    }

    /// Register `handler` as a task run on the cron `expression`
    /// (optionally shifted by `offset`): Python's `TaskQueue.cron`.
    ///
    /// # Errors
    ///
    /// As [`task`](Self::task).
    pub fn cron<F, Fut>(
        &self,
        expression: &str,
        offset: Option<TimeDelta>,
        options: TaskOptions,
        handler: F,
    ) -> Result<Task, TaskQueueError>
    where
        F: Fn(TaskCall) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<Value, TaskError>> + Send + 'static,
    {
        let mut entry: ScheduleEntry = ScheduleEntry::cron(expression);
        if let Some(offset) = offset {
            entry = entry.with_offset(offset);
        }
        let mut options: TaskOptions = options;
        options.schedule.insert(0, entry);
        let labels: Labels = options.task_labels(true);
        self.register(options, labels, handler)
    }

    /// Register `handler` as a task run every `every`: Python's
    /// `TaskQueue.interval`.
    ///
    /// # Errors
    ///
    /// As [`task`](Self::task).
    pub fn interval<F, Fut>(
        &self,
        every: TimeDelta,
        options: TaskOptions,
        handler: F,
    ) -> Result<Task, TaskQueueError>
    where
        F: Fn(TaskCall) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<Value, TaskError>> + Send + 'static,
    {
        let mut options: TaskOptions = options;
        options.schedule.insert(0, ScheduleEntry::interval(every));
        let labels: Labels = options.task_labels(true);
        self.register(options, labels, handler)
    }

    fn register<F, Fut>(
        &self,
        options: TaskOptions,
        labels: Labels,
        handler: F,
    ) -> Result<Task, TaskQueueError>
    where
        F: Fn(TaskCall) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<Value, TaskError>> + Send + 'static,
    {
        if options.name.is_empty() {
            return Err(TaskQueueError::value("a task needs a non-empty name"));
        }
        let mut tasks = write(&self.inner.tasks);
        if tasks.contains_key(&options.name) {
            return Err(TaskQueueError::value(format!(
                "a task named {} is already registered",
                crate::python::repr_str(&options.name)
            )));
        }
        let handler: TaskHandler = Arc::new(move |call: TaskCall| Box::pin(handler(call)));
        tasks.insert(
            options.name.clone(),
            Registered {
                labels: labels.clone(),
                handler,
                schedule: options.schedule,
            },
        );
        Ok(Task {
            queue: self.clone(),
            name: options.name,
            labels,
        })
    }

    /// The message a call to `name` with these arguments becomes, with no
    /// labels: what [`enqueue_by_name`](Self::enqueue_by_name) sends.
    #[must_use]
    pub fn message_by_name(
        &self,
        name: &str,
        args: Vec<Value>,
        kwargs: Map<String, Value>,
    ) -> TaskiqMessage {
        self.message(name, Labels::new(), args, kwargs)
    }

    pub(crate) fn message(
        &self,
        name: &str,
        labels: Labels,
        args: Vec<Value>,
        kwargs: Map<String, Value>,
    ) -> TaskiqMessage {
        let generator: IdGenerator = Arc::clone(&read(&self.inner.id_generator));
        TaskiqMessage {
            task_id: generator(),
            task_name: name.to_owned(),
            labels,
            args,
            kwargs,
        }
    }

    /// Send a call to the task registered under `name` without knowing
    /// it: Python's `enqueue_by_name`. The worker merges the labels the
    /// task was registered with under the (empty) message labels.
    ///
    /// # Errors
    ///
    /// [`TaskQueueError::Send`] when the in-memory queue knows no such
    /// task (`UnknownTaskError`); the transport's error otherwise.
    pub async fn enqueue_by_name(
        &self,
        name: &str,
        args: Vec<Value>,
        kwargs: Map<String, Value>,
    ) -> Result<TaskHandle, TaskQueueError> {
        self.kick(self.message_by_name(name, args, kwargs)).await
    }

    /// Hand `message` to the transport and return its handle.
    ///
    /// # Errors
    ///
    /// As [`enqueue_by_name`](Self::enqueue_by_name).
    pub async fn kick(&self, message: TaskiqMessage) -> Result<TaskHandle, TaskQueueError> {
        let handle: TaskHandle = TaskHandle {
            task_id: message.task_id.clone(),
            backend: read(&self.inner.backend).clone(),
        };
        match &self.inner.transport {
            Transport::Memory => {
                if !read(&self.inner.tasks).contains_key(&message.task_name) {
                    return Err(TaskQueueError::Send(format!(
                        "Cannot send unknown task to the queue, task name - {}",
                        message.task_name
                    )));
                }
                let queue: Self = self.clone();
                let body: Vec<u8> = message.encode();
                tokio::spawn(async move { queue.handle_message(&body, None).await });
            }
            Transport::Amqp(amqp) => {
                self.connect().await?;
                amqp.kick(&message).await?;
            }
            #[cfg(feature = "tasks-redis")]
            Transport::Stream(stream) => {
                self.connect().await?;
                stream.kick(&message).await?;
            }
        }
        Ok(handle)
    }

    /// Install the retry behaviour of `TaskIQ`'s `SimpleRetryMiddleware`:
    /// Python's `enable_retries`. A failing task whose labels ask for it
    /// (`RetryPolicy`) is sent again with the same id and `_retries`
    /// incremented, until `max_retries` (`default_max_retries` when the
    /// task sets none) attempts were made.
    pub fn enable_retries(&self, default_max_retries: i64) {
        *write(&self.inner.retries) = Some(default_max_retries);
    }

    /// Send every terminally failed call to `sink`: Python's
    /// `dead_letter`. `default_max_retries` must match
    /// [`enable_retries`](Self::enable_retries).
    pub fn dead_letter(&self, sink: Arc<dyn DeadLetterSink>, default_max_retries: i64) {
        write(&self.inner.dead_letters).push((sink, default_max_retries));
    }

    /// Write heartbeat files: Python's `enable_heartbeat`. The worker
    /// rewrites `worker_file` every `every` while
    /// [`run_worker`](Self::run_worker) runs; the scheduler rewrites
    /// `scheduler_file` as often from its loop.
    ///
    /// # Errors
    ///
    /// [`TaskQueueError::Value`] with Python's message when both files are
    /// missing or `every` is not a whole number of seconds of at least 1;
    /// [`TaskQueueError::Runtime`] when called twice.
    pub fn enable_heartbeat(
        &self,
        worker_file: Option<std::path::PathBuf>,
        scheduler_file: Option<std::path::PathBuf>,
        every: TimeDelta,
    ) -> Result<(), TaskQueueError> {
        if worker_file.is_none() && scheduler_file.is_none() {
            return Err(TaskQueueError::value(
                "enable_heartbeat() needs worker_file, scheduler_file or both",
            ));
        }
        let every: Duration = super::heartbeat::heartbeat_every(every)?;
        let mut heartbeat = write(&self.inner.heartbeat);
        if heartbeat.is_some() {
            return Err(TaskQueueError::runtime(
                "enable_heartbeat() was already called on this queue",
            ));
        }
        *heartbeat = Some(HeartbeatFiles {
            worker: worker_file,
            scheduler: scheduler_file,
            every,
        });
        Ok(())
    }

    /// Connect the transport and declare what it needs: the client side of
    /// Python's `connect` (`broker.startup()`). Idempotent; enqueueing
    /// connects on first use.
    ///
    /// # Errors
    ///
    /// The transport's error.
    pub async fn connect(&self) -> Result<(), TaskQueueError> {
        if self.inner.started.load(Ordering::Acquire) {
            return Ok(());
        }
        match &self.inner.transport {
            Transport::Memory => {}
            Transport::Amqp(amqp) => amqp.startup().await?,
            #[cfg(feature = "tasks-redis")]
            Transport::Stream(stream) => stream.startup().await?,
        }
        self.inner.started.store(true, Ordering::Release);
        Ok(())
    }

    /// Close the transport: Python's `disconnect`.
    pub async fn disconnect(&self) {
        if let Transport::Amqp(amqp) = &self.inner.transport {
            amqp.shutdown().await;
        }
        self.inner.started.store(false, Ordering::Release);
    }
}

impl TaskQueue {
    /// Build the queue the settings describe: Python's
    /// `TaskQueue.from_settings`.
    ///
    /// An empty `TASKIQ_BROKER_URL` is the in-memory queue (logged);
    /// `redis://`, `rediss://` and `unix://` are Redis Streams (feature
    /// `tasks-redis`), results there unless `TASKIQ_STORE_RESULTS` is off;
    /// `amqp://` and `amqps://` are `RabbitMQ`, results in
    /// `TASKIQ_RESULT_BACKEND_URL` when it is set (feature `tasks-redis`).
    /// The heartbeat settings call [`enable_heartbeat`](Self::enable_heartbeat).
    ///
    /// # Errors
    ///
    /// [`TaskQueueError::Value`] for a scheme no transport handles, with
    /// Python's message; the transport's error for a bad URL.
    #[cfg(feature = "settings")]
    pub fn from_settings(
        settings: &crate::settings::TaskIqSettings,
    ) -> Result<Self, TaskQueueError> {
        let url: &str = crate::python::strip(&settings.taskiq_broker_url);
        let queue: Self = if url.is_empty() {
            tracing::warn!(
                "TASKIQ_BROKER_URL is empty; using the in-memory broker, whose enqueue runs the \
                 task synchronously in this process instead of handing it to a worker."
            );
            Self::memory()
        } else {
            let scheme: String = url.split("://").next().unwrap_or_default().to_lowercase();
            match scheme.as_str() {
                "redis" | "rediss" | "unix" => Self::redis_from_settings(url, settings)?,
                "amqp" | "amqps" => {
                    let queue: Self = Self::rabbitmq(url);
                    Self::attach_settings_results(&queue, settings)?;
                    queue
                }
                _ => {
                    return Err(TaskQueueError::value(format!(
                        "TASKIQ_BROKER_URL has an unsupported scheme {}. Use redis:// or \
                         rediss:// for Redis Streams, amqp:// or amqps:// for RabbitMQ, or leave \
                         it empty for the in-memory broker.",
                        crate::python::repr_str(&scheme)
                    )));
                }
            }
        };
        let worker: &str = crate::python::strip(&settings.taskiq_worker_heartbeat_file);
        let scheduler: &str = crate::python::strip(&settings.taskiq_scheduler_heartbeat_file);
        if !worker.is_empty() || !scheduler.is_empty() {
            queue.enable_heartbeat(
                (!worker.is_empty()).then(|| worker.into()),
                (!scheduler.is_empty()).then(|| scheduler.into()),
                TimeDelta::seconds(settings.taskiq_heartbeat_seconds),
            )?;
        }
        Ok(queue)
    }

    #[cfg(all(feature = "settings", feature = "tasks-redis"))]
    fn redis_from_settings(
        url: &str,
        settings: &crate::settings::TaskIqSettings,
    ) -> Result<Self, TaskQueueError> {
        let queue: Self = Self::with_transport(
            Transport::Stream(StreamTransport::new(url, None)?),
            Some(url.to_owned()),
        );
        if settings.taskiq_store_results {
            let results: &str = settings
                .taskiq_result_backend_url
                .as_deref()
                .filter(|results| !results.is_empty())
                .unwrap_or(url);
            queue.attach_redis_results(results, settings)?;
        }
        Ok(queue)
    }

    #[cfg(all(feature = "settings", not(feature = "tasks-redis")))]
    fn redis_from_settings(
        url: &str,
        _settings: &crate::settings::TaskIqSettings,
    ) -> Result<Self, TaskQueueError> {
        Err(TaskQueueError::value(format!(
            "TASKIQ_BROKER_URL={} selects the Redis transport, which needs the tasks-redis feature",
            crate::python::repr_str(url)
        )))
    }

    #[cfg(feature = "settings")]
    fn attach_settings_results(
        queue: &Self,
        settings: &crate::settings::TaskIqSettings,
    ) -> Result<(), TaskQueueError> {
        let Some(results) = settings
            .taskiq_result_backend_url
            .as_deref()
            .filter(|results| settings.taskiq_store_results && !results.is_empty())
        else {
            return Ok(());
        };
        #[cfg(feature = "tasks-redis")]
        {
            queue.attach_redis_results(results, settings)
        }
        #[cfg(not(feature = "tasks-redis"))]
        {
            let _ = queue;
            Err(TaskQueueError::value(format!(
                "TASKIQ_RESULT_BACKEND_URL={} points at Redis, which needs the tasks-redis feature",
                crate::python::repr_str(results)
            )))
        }
    }

    #[cfg(all(feature = "settings", feature = "tasks-redis"))]
    fn attach_redis_results(
        &self,
        url: &str,
        settings: &crate::settings::TaskIqSettings,
    ) -> Result<(), TaskQueueError> {
        self.with_result_backend(Arc::new(super::result::RedisResultBackend::new(
            url,
            u64::try_from(settings.taskiq_result_ttl_seconds).unwrap_or(0),
            super::result::DEFAULT_RESULT_PREFIX,
        )?));
        self.with_lock_url(url);
        Ok(())
    }
}

/// A registered task: Python's `Task`.
#[derive(Clone)]
pub struct Task {
    queue: TaskQueue,
    name: String,
    labels: Labels,
}

impl std::fmt::Debug for Task {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Task")
            .field("name", &self.name)
            .field("labels", &self.labels)
            .finish_non_exhaustive()
    }
}

impl Task {
    /// The registered name.
    #[must_use]
    pub fn task_name(&self) -> &str {
        &self.name
    }

    /// The labels every call carries.
    #[must_use]
    pub fn labels(&self) -> &Labels {
        &self.labels
    }

    /// The message this call becomes: `kicker._prepare_message`.
    #[must_use]
    pub fn message(&self, args: Vec<Value>, kwargs: Map<String, Value>) -> TaskiqMessage {
        self.queue
            .message(&self.name, self.labels.clone(), args, kwargs)
    }

    /// Send this call to a worker: Python's `Task.enqueue`.
    ///
    /// # Errors
    ///
    /// The transport's error.
    pub async fn enqueue(
        &self,
        args: Vec<Value>,
        kwargs: Map<String, Value>,
    ) -> Result<TaskHandle, TaskQueueError> {
        self.queue.kick(self.message(args, kwargs)).await
    }

    /// Run the body here, without a broker: Python's `Task.run`.
    ///
    /// # Errors
    ///
    /// The body's [`TaskError`].
    pub async fn run(
        &self,
        args: Vec<Value>,
        kwargs: Map<String, Value>,
    ) -> Result<Value, TaskError> {
        let handler: Option<TaskHandler> = read(&self.queue.inner.tasks)
            .get(&self.name)
            .map(|task| Arc::clone(&task.handler));
        let Some(handler) = handler else {
            return Err(TaskError::runtime_error(format!(
                "task {} is gone",
                self.name
            )));
        };
        handler(TaskCall {
            task_id: String::new(),
            task_name: self.name.clone(),
            labels: self.labels.clone(),
            args,
            kwargs,
        })
        .await
    }
}

/// A sent call: `TaskIQ`'s `AsyncTaskiqTask`.
#[derive(Clone)]
pub struct TaskHandle {
    task_id: String,
    backend: Option<Arc<dyn ResultBackend>>,
}

impl std::fmt::Debug for TaskHandle {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("TaskHandle")
            .field("task_id", &self.task_id)
            .finish_non_exhaustive()
    }
}

impl TaskHandle {
    /// The invocation id.
    #[must_use]
    pub fn task_id(&self) -> &str {
        &self.task_id
    }

    /// Whether the result is stored (`False` with no backend, as
    /// `DummyResultBackend` answers).
    ///
    /// # Errors
    ///
    /// The backend's error.
    pub async fn is_ready(&self) -> Result<bool, TaskQueueError> {
        match &self.backend {
            Some(backend) => backend.is_result_ready(&self.task_id).await,
            None => Ok(false),
        }
    }

    /// Poll every `interval` until the result is stored, for at most
    /// `timeout`: `wait_result`.
    ///
    /// # Errors
    ///
    /// [`TaskQueueError::Runtime`] with `TaskIQ`'s message when `timeout`
    /// passes first or the queue stores no results; the backend's error.
    pub async fn wait_result(
        &self,
        interval: Duration,
        timeout: Duration,
    ) -> Result<TaskiqResult, TaskQueueError> {
        let Some(backend) = &self.backend else {
            return Err(TaskQueueError::runtime("the queue stores no results"));
        };
        let deadline: tokio::time::Instant = tokio::time::Instant::now() + timeout;
        while !backend.is_result_ready(&self.task_id).await? {
            if tokio::time::Instant::now() >= deadline {
                return Err(TaskQueueError::runtime(format!(
                    "Waiting for task results has timed out, timeout={}",
                    timeout.as_secs_f64()
                )));
            }
            tokio::time::sleep(interval).await;
        }
        backend.get_result(&self.task_id).await
    }
}
