//! Calls that arrive together merged into one: Python's `BatchScheduler`.

use std::collections::VecDeque;
use std::fmt;
use std::future::Future;
use std::num::NonZeroUsize;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use tokio::sync::{Notify, oneshot};
use tokio::time::Instant;

use crate::core::BoxFuture;

/// Why [`BatchScheduler::submit`] has no result.
#[derive(Debug)]
pub enum BatchError<E> {
    /// The scheduler was closed.
    Closed,
    /// The handler failed; every item of the batch shares its error.
    Handler(Arc<E>),
    /// The handler did not return one result per item.
    WrongCount {
        /// Results returned.
        results: usize,
        /// Items in the batch.
        items: usize,
    },
    /// The handler panicked or the runtime is going away, so the item has
    /// no answer.
    Cancelled,
}

impl<E> Clone for BatchError<E> {
    fn clone(&self) -> Self {
        match self {
            Self::Closed => Self::Closed,
            Self::Handler(error) => Self::Handler(Arc::clone(error)),
            Self::WrongCount { results, items } => Self::WrongCount {
                results: *results,
                items: *items,
            },
            Self::Cancelled => Self::Cancelled,
        }
    }
}

impl<E: fmt::Display> fmt::Display for BatchError<E> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Closed => formatter.write_str("BatchScheduler is closed"),
            Self::Handler(error) => error.fmt(formatter),
            Self::WrongCount { results, items } => {
                write!(
                    formatter,
                    "handler returned {results} results for {items} items"
                )
            }
            Self::Cancelled => formatter.write_str("the batch was cancelled"),
        }
    }
}

impl<E: fmt::Debug + fmt::Display> std::error::Error for BatchError<E> {}

/// The keyword arguments of [`BatchScheduler`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BatchSchedulerOptions {
    /// Items per call of the handler, at most. Default `32`.
    pub max_batch: NonZeroUsize,
    /// How long to wait for a batch to fill. Default 10 ms.
    pub max_wait: Duration,
}

impl Default for BatchSchedulerOptions {
    fn default() -> Self {
        Self {
            max_batch: NonZeroUsize::MIN.saturating_add(31),
            max_wait: Duration::from_millis(10),
        }
    }
}

type Reply<R, E> = oneshot::Sender<Result<R, BatchError<E>>>;
type Handler<I, R, E> = dyn Fn(Vec<I>) -> BoxFuture<'static, Result<Vec<R>, E>> + Send + Sync;

struct State<I, R, E> {
    queue: VecDeque<(I, Reply<R, E>)>,
    running: bool,
    closed: bool,
}

struct Shared<I, R, E> {
    handler: Box<Handler<I, R, E>>,
    options: BatchSchedulerOptions,
    state: Mutex<State<I, R, E>>,
    arrived: Notify,
    idle: Notify,
}

impl<I, R, E> Shared<I, R, E> {
    fn state(&self) -> MutexGuard<'_, State<I, R, E>> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Merges the items submitted around the same time into one call of an
/// async handler, and gives each caller its own result.
///
/// ```
/// use std::convert::Infallible;
///
/// use tempest_rust_sdk::genai::{BatchScheduler, BatchSchedulerOptions};
///
/// # #[tokio::main(flavor = "current_thread")]
/// # async fn main() {
/// let lengths: BatchScheduler<String, usize, Infallible> = BatchScheduler::new(
///     |texts: Vec<String>| async move { Ok(texts.iter().map(String::len).collect()) },
///     BatchSchedulerOptions::default(),
/// );
/// assert_eq!(lengths.submit("hello".to_owned()).await.unwrap(), 5);
/// lengths.aclose().await;
/// # }
/// ```
pub struct BatchScheduler<I, R, E> {
    shared: Arc<Shared<I, R, E>>,
}

impl<I, R, E> Clone for BatchScheduler<I, R, E> {
    fn clone(&self) -> Self {
        Self {
            shared: Arc::clone(&self.shared),
        }
    }
}

impl<I, R, E> fmt::Debug for BatchScheduler<I, R, E> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("BatchScheduler")
            .field("options", &self.shared.options)
            .finish_non_exhaustive()
    }
}

impl<I, R, E> BatchScheduler<I, R, E>
where
    I: Send + 'static,
    R: Send + 'static,
    E: Send + Sync + 'static,
{
    /// A scheduler over `handler`, which returns one result per item, in
    /// order.
    #[must_use]
    pub fn new<F>(
        handler: impl Fn(Vec<I>) -> F + Send + Sync + 'static,
        options: BatchSchedulerOptions,
    ) -> Self
    where
        F: Future<Output = Result<Vec<R>, E>> + Send + 'static,
    {
        Self {
            shared: Arc::new(Shared {
                handler: Box::new(move |batch| Box::pin(handler(batch))),
                options,
                state: Mutex::new(State {
                    queue: VecDeque::new(),
                    running: false,
                    closed: false,
                }),
                arrived: Notify::new(),
                idle: Notify::new(),
            }),
        }
    }

    /// Submit one item and wait for its result.
    ///
    /// # Errors
    ///
    /// [`BatchError`]. Every path answers every caller: none waits for a
    /// batch that is gone.
    pub async fn submit(&self, item: I) -> Result<R, BatchError<E>> {
        let (reply, answer) = oneshot::channel();
        let start: bool = {
            let mut state = self.shared.state();
            if state.closed {
                return Err(BatchError::Closed);
            }
            state.queue.push_back((item, reply));
            !std::mem::replace(&mut state.running, true)
        };
        if start {
            tokio::spawn(run(Worker {
                shared: Arc::clone(&self.shared),
                finished: false,
            }));
        } else {
            self.shared.arrived.notify_one();
        }
        answer.await.unwrap_or(Err(BatchError::Cancelled))
    }

    /// Refuse new items and wait for the ones already submitted.
    pub async fn aclose(&self) {
        self.shared.state().closed = true;
        loop {
            let idle = self.shared.idle.notified();
            if !self.shared.state().running {
                return;
            }
            idle.await;
        }
    }
}

/// The running worker. Dropped before the queue is empty (a panic of the
/// handler, a runtime shutting down), it drops what is queued, which
/// answers [`BatchError::Cancelled`] to each caller.
struct Worker<I, R, E> {
    shared: Arc<Shared<I, R, E>>,
    finished: bool,
}

impl<I, R, E> Drop for Worker<I, R, E> {
    fn drop(&mut self) {
        if !self.finished {
            let abandoned: VecDeque<(I, Reply<R, E>)> = {
                let mut state = self.shared.state();
                state.running = false;
                std::mem::take(&mut state.queue)
            };
            drop(abandoned);
        }
        self.shared.idle.notify_waiters();
    }
}

impl<I, R, E> Worker<I, R, E> {
    /// Take items until the batch is full or `max_wait` passed since the
    /// first. What is already queued is taken without waiting.
    async fn next_batch(&mut self) -> Option<(Vec<I>, Vec<Reply<R, E>>)> {
        let mut items: Vec<I> = Vec::new();
        let mut replies: Vec<Reply<R, E>> = Vec::new();
        let deadline: Instant = Instant::now() + self.shared.options.max_wait;
        loop {
            let arrived = self.shared.arrived.notified();
            {
                let mut state = self.shared.state();
                while items.len() < self.shared.options.max_batch.get() {
                    let Some((item, reply)) = state.queue.pop_front() else {
                        break;
                    };
                    items.push(item);
                    replies.push(reply);
                }
                if items.is_empty() {
                    state.running = false;
                    self.finished = true;
                    return None;
                }
            }
            if items.len() == self.shared.options.max_batch.get()
                || tokio::time::timeout_at(deadline, arrived).await.is_err()
            {
                return Some((items, replies));
            }
        }
    }
}

async fn run<I, R, E>(mut worker: Worker<I, R, E>)
where
    I: Send,
    R: Send,
    E: Send + Sync,
{
    while let Some((items, replies)) = worker.next_batch().await {
        let count: usize = items.len();
        let failure: BatchError<E> = match (worker.shared.handler)(items).await {
            Ok(results) if results.len() == count => {
                for (reply, result) in replies.into_iter().zip(results) {
                    let _ = reply.send(Ok(result));
                }
                continue;
            }
            Ok(results) => BatchError::WrongCount {
                results: results.len(),
                items: count,
            },
            Err(error) => BatchError::Handler(Arc::new(error)),
        };
        for reply in replies {
            let _ = reply.send(Err(failure.clone()));
        }
    }
}
