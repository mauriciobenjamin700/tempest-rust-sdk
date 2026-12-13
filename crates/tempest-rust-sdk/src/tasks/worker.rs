//! The worker side: `TaskIQ`'s `Receiver.callback` and the middlewares a
//! `TaskQueue` installs (registered labels, retries, dead letters).

use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::{Map, Value};

use super::error::{TaskError, TaskQueueError};
use super::labels::{LabelValue, Labels, label_flag, merge_under};
use super::message::TaskiqMessage;
use super::observability::{
    DeadLetter, DeadLetterSink, attempt, is_terminal_failure, max_retries, unknown_task_error,
};
use super::queue::{TaskCall, TaskHandler, TaskQueue, Transport, read, write};
use super::result::{ResultBackend, TaskiqResult, round_seconds};
use super::transport::{Ack, Deliveries};
use crate::core::BoxFuture;

/// Calls one worker runs at once: `Receiver`'s `max_async_tasks`.
pub const DEFAULT_MAX_ASYNC_TASKS: usize = 100;

/// When a worker acknowledges a message: `TaskIQ`'s `AcknowledgeType`,
/// read from the `ack_type` label.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AckTime {
    Received,
    Executed,
    Saved,
}

impl AckTime {
    fn of(labels: &Labels) -> Option<Self> {
        match labels.get("ack_type") {
            None => Some(Self::Saved),
            Some(LabelValue::Str(text)) => match text.as_str() {
                "when_received" => Some(Self::Received),
                "when_executed" => Some(Self::Executed),
                "when_saved" => Some(Self::Saved),
                _ => None,
            },
            Some(_) => None,
        }
    }
}

/// Python's `float(label)` for the `timeout` label.
fn label_seconds(value: &LabelValue) -> Option<f64> {
    match value {
        LabelValue::Float(seconds) => Some(*seconds),
        #[expect(
            clippy::cast_precision_loss,
            reason = "Python's float() of an int rounds too"
        )]
        LabelValue::Int(seconds) => Some(*seconds as f64),
        LabelValue::Bool(flag) => Some(f64::from(u8::from(*flag))),
        LabelValue::Str(text) => crate::python::parse_float(text),
        LabelValue::Bytes(_) | LabelValue::Json(_) | LabelValue::Repr(_) => None,
    }
}

async fn settle(ack: &mut Option<Ack>) {
    if let Some(ack) = ack.take() {
        ack().await;
    }
}

impl TaskQueue {
    /// Process one message body as a worker does: Python's
    /// `Receiver.callback`, public so a test (or a custom transport) can
    /// feed a worker bytes directly.
    ///
    /// A message the worker cannot run is settled as Python's
    /// `install_undeliverable_guard` settles it: a body that does not
    /// parse goes to every dead-letter sink (`ValueError`, empty
    /// `task_name`, `retries` `0`) and is acknowledged, with or without a
    /// sink; a task name not registered goes to the sinks as
    /// [`unknown_task_error`] and is acknowledged only when a sink exists,
    /// otherwise it stays unacknowledged for a newer worker and a warning
    /// is logged once per task name. Otherwise the task runs with the
    /// registered labels merged under the message's, under its `timeout`;
    /// a failure goes through the dead-letter and retry behaviour; the
    /// result is stored unless a retry was sent.
    pub async fn process(&self, body: &[u8]) {
        self.handle_message(body, None).await;
    }

    pub(crate) fn handle_message<'a>(
        &'a self,
        body: &'a [u8],
        ack: Option<Ack>,
    ) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            let mut ack: Option<Ack> = ack;
            let Some(mut message) = TaskiqMessage::decode(body) else {
                let letter: DeadLetter = DeadLetter {
                    task_name: String::new(),
                    task_id: String::new(),
                    exception: TaskError::value_error(format!(
                        "Cannot parse message: {}",
                        String::from_utf8_lossy(body)
                    )),
                    retries: 0,
                    args: Vec::new(),
                    kwargs: Map::new(),
                };
                self.settle_undeliverable(letter, &mut ack).await;
                return;
            };
            let found: Option<(Labels, TaskHandler)> = read(&self.inner.tasks)
                .get(&message.task_name)
                .map(|task| (task.labels.clone(), Arc::clone(&task.handler)));
            let Some((registered, handler)) = found else {
                if read(&self.inner.dead_letters).is_empty() {
                    if write(&self.inner.unknown_warned).insert(message.task_name.clone()) {
                        tracing::warn!(
                            "Task {} is not registered on this worker and no dead-letter sink is \
                             set; leaving its messages unacknowledged for the broker to redeliver. \
                             Logged once per task name.",
                            crate::python::repr_str(&message.task_name)
                        );
                    }
                    return;
                }
                let letter: DeadLetter = DeadLetter {
                    task_name: message.task_name.clone(),
                    task_id: message.task_id.clone(),
                    exception: unknown_task_error(&message.task_name),
                    retries: 0,
                    args: message.args.clone(),
                    kwargs: message.kwargs.clone(),
                };
                self.settle_undeliverable(letter, &mut ack).await;
                return;
            };
            message.labels = merge_under(&registered, &message.labels);
            let Some(ack_time) = AckTime::of(&message.labels) else {
                tracing::error!(
                    "Invalid ack_type label {:?} for task {}.",
                    message.labels.get("ack_type"),
                    message.task_name
                );
                return;
            };
            if ack_time == AckTime::Received {
                settle(&mut ack).await;
            }
            let mut result: TaskiqResult = self.run_task(&message, handler).await;
            if ack_time == AckTime::Executed {
                settle(&mut ack).await;
            }
            let mut stored: bool = true;
            if let Some(error) = result.error.clone().map(TaskError::from) {
                let retried: bool = self.on_error(&message, &error).await;
                stored = !error.is_no_result() && !retried;
                if !stored {
                    result.error = Some(TaskError::no_result().repr().clone());
                }
            }
            let backend: Option<Arc<dyn ResultBackend>> = read(&self.inner.backend).clone();
            if stored
                && let Some(backend) = backend
                && let Err(error) = backend.set_result(&message.task_id, &result).await
            {
                tracing::error!("Can't set result in result backend: {error}");
            }
            if ack_time == AckTime::Saved {
                settle(&mut ack).await;
            }
        })
    }

    async fn run_task(&self, message: &TaskiqMessage, handler: TaskHandler) -> TaskiqResult {
        let call: TaskCall = TaskCall {
            task_id: message.task_id.clone(),
            task_name: message.task_name.clone(),
            labels: message.labels.clone(),
            args: message.args.clone(),
            kwargs: message.kwargs.clone(),
        };
        let started: Instant = Instant::now();
        let timeout: Option<Duration> = message
            .labels
            .get("timeout")
            .and_then(label_seconds)
            .map(|seconds| Duration::try_from_secs_f64(seconds.max(0.0)).unwrap_or(Duration::MAX));
        let outcome: Result<Value, TaskError> = match timeout {
            Some(limit) => tokio::time::timeout(limit, handler(call))
                .await
                .unwrap_or_else(|_| Err(TaskError::timeout())),
            None => handler(call).await,
        };
        let execution_time: f64 = round_seconds(started.elapsed().as_secs_f64());
        if let Err(error) = &outcome {
            if error.is_no_result() {
                tracing::warn!(
                    "Task {} with id {} skipped setting result.",
                    message.task_name,
                    message.task_id
                );
            } else {
                tracing::error!("Exception found while executing function: {error}");
            }
        }
        let labels: Map<String, Value> = message
            .labels
            .iter()
            .map(|(name, value)| (name.clone(), value.to_json()))
            .collect();
        match outcome {
            Ok(value) => TaskiqResult {
                is_err: false,
                log: None,
                return_value: value,
                execution_time,
                labels,
                error: None,
            },
            Err(error) => TaskiqResult {
                is_err: true,
                log: None,
                return_value: Value::Null,
                execution_time,
                labels,
                error: Some(error.repr().clone()),
            },
        }
    }

    /// Hand `letter` to every sink, in installation order, then acknowledge:
    /// Python's `_settle`. A failing sink is logged and does not stop the
    /// acknowledgement.
    async fn settle_undeliverable(&self, letter: DeadLetter, ack: &mut Option<Ack>) {
        tracing::warn!(
            "Undeliverable task message settled without running (task {}): {}",
            crate::python::repr_str(&letter.task_name),
            letter.exception.repr().exc_type
        );
        let sinks: Vec<(Arc<dyn DeadLetterSink>, i64)> = read(&self.inner.dead_letters).clone();
        for (sink, _) in &sinks {
            if let Err(failure) = sink.send(letter.clone()).await {
                tracing::error!(
                    "Dead-letter sink failed for undeliverable task {}: {failure}",
                    crate::python::repr_str(&letter.task_name)
                );
            }
        }
        settle(ack).await;
    }

    /// The `on_error` middlewares, last installed first: dead letters, then
    /// the retry. Whether a retry was sent (so no result is stored).
    async fn on_error(&self, message: &TaskiqMessage, error: &TaskError) -> bool {
        let sinks: Vec<(Arc<dyn DeadLetterSink>, i64)> = read(&self.inner.dead_letters).clone();
        for (sink, default_max_retries) in sinks.iter().rev() {
            if !is_terminal_failure(&message.labels, *default_max_retries) {
                continue;
            }
            let dead_letter: DeadLetter = DeadLetter {
                task_name: message.task_name.clone(),
                task_id: message.task_id.clone(),
                exception: error.clone(),
                retries: attempt(&message.labels),
                args: message.args.clone(),
                kwargs: message.kwargs.clone(),
            };
            if let Err(failure) = sink.send(dead_letter).await {
                tracing::error!(
                    "Dead-letter sink failed for task '{}': {failure}",
                    message.task_name
                );
            }
        }
        let Some(default_max_retries) = *read(&self.inner.retries) else {
            return false;
        };
        if error.is_no_result()
            || !label_flag(message.labels.get("retry_on_error")).unwrap_or(false)
        {
            return false;
        }
        let retries: i64 = attempt(&message.labels);
        if retries >= max_retries(&message.labels, default_max_retries) {
            tracing::warn!(
                "Task '{}' invocation failed. Maximum retries count is reached.",
                message.task_name
            );
            return false;
        }
        tracing::info!("Task '{}' invocation failed. Retrying.", message.task_name);
        let mut retry: TaskiqMessage = message.clone();
        retry
            .labels
            .insert("_retries".to_owned(), LabelValue::Int(retries));
        if let Err(failure) = self.kick(retry).await {
            tracing::error!(
                "Retry of task '{}' could not be sent: {failure}",
                message.task_name
            );
        }
        true
    }

    /// Consume the transport and run tasks until `shutdown` completes:
    /// Python's `taskiq worker` process, at most `max_async_tasks` calls at
    /// once. The worker heartbeat, when enabled, is written meanwhile.
    ///
    /// # Errors
    ///
    /// [`TaskQueueError::Runtime`] on the in-memory queue, which has
    /// nothing to consume (`InMemoryBroker.listen`); the transport's error.
    pub async fn run_worker(
        &self,
        max_async_tasks: usize,
        shutdown: impl Future<Output = ()> + Send,
    ) -> Result<(), TaskQueueError> {
        self.connect().await?;
        let mut deliveries: Deliveries = match &self.inner.transport {
            Transport::Memory => {
                return Err(TaskQueueError::runtime("Inmemory broker cannot listen."));
            }
            Transport::Amqp(amqp) => amqp.listen().await?,
            #[cfg(feature = "tasks-redis")]
            Transport::Stream(stream) => stream.listen().await?,
        };
        let heartbeat: Option<super::heartbeat::HeartbeatLoop> =
            read(&self.inner.heartbeat).as_ref().and_then(|files| {
                files.worker.as_ref().map(|path| {
                    super::heartbeat::HeartbeatLoop::new(
                        super::heartbeat::HeartbeatWriter::new(path.clone()),
                        files.every,
                    )
                })
            });
        if let Some(heartbeat) = &heartbeat {
            heartbeat.start();
        }
        let slots: Arc<tokio::sync::Semaphore> =
            Arc::new(tokio::sync::Semaphore::new(max_async_tasks.max(1)));
        let mut running: tokio::task::JoinSet<()> = tokio::task::JoinSet::new();
        let mut shutdown = std::pin::pin!(shutdown);
        loop {
            tokio::select! {
                () = &mut shutdown => break,
                delivery = deliveries.recv() => {
                    let Some(delivery) = delivery else { break };
                    let Ok(permit) = Arc::clone(&slots).acquire_owned().await else { break };
                    let queue: Self = self.clone();
                    running.spawn(async move {
                        queue.handle_message(&delivery.data, delivery.ack).await;
                        drop(permit);
                    });
                }
            }
        }
        drop(deliveries);
        while running.join_next().await.is_some() {}
        if let Some(heartbeat) = &heartbeat {
            heartbeat.stop();
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;
    use crate::tasks::{MemoryResultBackend, Task, TaskOptions};

    type Events = Arc<Mutex<Vec<String>>>;

    fn push(events: &Events, event: &str) {
        events
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(event.to_owned());
    }

    fn taken(events: &Events) -> Vec<String> {
        events
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    async fn ack_order(ack_type: &str) -> Vec<String> {
        let queue: TaskQueue = TaskQueue::memory();
        let backend: Arc<MemoryResultBackend> = Arc::new(MemoryResultBackend::new());
        queue.with_result_backend(backend.clone());
        let events: Events = Arc::new(Mutex::new(Vec::new()));
        let ran: Events = Arc::clone(&events);
        let task: Task = queue
            .task(
                TaskOptions::new("t").label("ack_type", ack_type),
                move |_call: TaskCall| {
                    let ran: Events = Arc::clone(&ran);
                    async move {
                        push(&ran, "run");
                        Ok(Value::Null)
                    }
                },
            )
            .expect("registered");
        let mut message: TaskiqMessage = task.message(Vec::new(), Map::new());
        message.task_id = "id".to_owned();
        let acked: Events = Arc::clone(&events);
        let ack: Ack = Box::new(move || {
            Box::pin(async move {
                let stored: bool = backend.is_result_ready("id").await.unwrap_or(false);
                push(&acked, if stored { "ack-after-save" } else { "ack" });
            })
        });
        queue.handle_message(&message.encode(), Some(ack)).await;
        taken(&events)
    }

    #[tokio::test]
    async fn the_ack_lands_where_ack_type_says() {
        assert_eq!(ack_order("when_received").await, ["ack", "run"]);
        assert_eq!(ack_order("when_executed").await, ["run", "ack"]);
        assert_eq!(ack_order("when_saved").await, ["run", "ack-after-save"]);
    }

    #[tokio::test]
    async fn dead_letter_sinks_run_last_installed_first() {
        let queue: TaskQueue = TaskQueue::memory();
        let events: Events = Arc::new(Mutex::new(Vec::new()));
        for name in ["first", "second"] {
            let seen: Events = Arc::clone(&events);
            let sink = move |_letter: DeadLetter| {
                let seen: Events = Arc::clone(&seen);
                async move {
                    push(&seen, name);
                    Ok(())
                }
            };
            queue.dead_letter(Arc::new(sink), 1);
        }
        let task: Task = queue
            .task(TaskOptions::new("fails"), |_call: TaskCall| async {
                Err(TaskError::value_error("boom"))
            })
            .expect("registered");
        queue
            .process(&task.message(Vec::new(), Map::new()).encode())
            .await;
        assert_eq!(taken(&events), ["second", "first"]);
    }

    fn recording_ack(events: &Events) -> Ack {
        let acked: Events = Arc::clone(events);
        Box::new(move || Box::pin(async move { push(&acked, "ack") }))
    }

    fn ghost() -> Vec<u8> {
        TaskiqMessage {
            task_id: "g".to_owned(),
            task_name: "ghost".to_owned(),
            labels: Labels::new(),
            args: vec![Value::from(1)],
            kwargs: Map::new(),
        }
        .encode()
    }

    #[tokio::test]
    async fn an_unknown_task_waits_for_a_sink_and_bad_bodies_never_do() {
        let queue: TaskQueue = TaskQueue::memory();
        let events: Events = Arc::new(Mutex::new(Vec::new()));
        queue
            .handle_message(&ghost(), Some(recording_ack(&events)))
            .await;
        assert!(taken(&events).is_empty());
        queue
            .handle_message(b"not json", Some(recording_ack(&events)))
            .await;
        assert_eq!(taken(&events), ["ack"]);
        let seen: Events = Arc::clone(&events);
        let sink = move |letter: DeadLetter| {
            let seen: Events = Arc::clone(&seen);
            async move {
                push(
                    &seen,
                    &format!(
                        "{}:{}:{}",
                        letter.task_name,
                        letter.exception.repr().exc_type,
                        letter.retries
                    ),
                );
                Ok(())
            }
        };
        queue.dead_letter(Arc::new(sink), 3);
        queue
            .handle_message(&ghost(), Some(recording_ack(&events)))
            .await;
        queue
            .handle_message(b"[]", Some(recording_ack(&events)))
            .await;
        assert_eq!(
            taken(&events),
            [
                "ack",
                "ghost:UnknownTaskError:0",
                "ack",
                ":ValueError:0",
                "ack"
            ]
        );
        assert_eq!(
            unknown_task_error("ghost").repr().exc_message,
            [Value::from(
                "task 'ghost' is not registered on this worker; was it renamed, removed, or not \
                 imported by the worker module?"
            )]
        );
    }
}
