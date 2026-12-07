//! Consume middlewares: `FastStream`'s `BaseMiddleware.consume_scope`, and the
//! three the SDK installs (dead letters, deduplication, tracing).

use std::fmt;
use std::sync::{Arc, Weak};

use serde_json::Value;

use super::broker::Inner;
use super::dedup::{ConcurrentDeliveryError, DedupStateEnum, DedupStore, message_key};
use super::message::QueueMessage;
use super::propagation::consume_span;
use super::reliability::{DeadLetter, DeadLetterSink, delivery_attempt};
use crate::core::{BoxError, BoxFuture};

/// What a consume ends in: `Ok` acknowledges, `Err` fails it under the
/// consumer's [`AckPolicy`](super::AckPolicy).
pub type ConsumeResult = Result<(), BoxError>;

type Handler<'a> = dyn Fn() -> BoxFuture<'a, ConsumeResult> + Send + Sync + 'a;

/// The rest of the chain after a middleware: the next middleware, then the
/// handler.
pub struct Next<'a> {
    middlewares: &'a [Arc<dyn ConsumeMiddleware>],
    handler: &'a Handler<'a>,
}

impl<'a> Next<'a> {
    pub(crate) fn new(
        middlewares: &'a [Arc<dyn ConsumeMiddleware>],
        handler: &'a Handler<'a>,
    ) -> Self {
        Self {
            middlewares,
            handler,
        }
    }

    /// Run the rest of the chain on `message`.
    #[must_use]
    pub fn run(self, message: &'a QueueMessage) -> BoxFuture<'a, ConsumeResult> {
        match self.middlewares.split_first() {
            Some((first, rest)) => first.consume(message, Next::new(rest, self.handler)),
            None => (self.handler)(),
        }
    }
}

impl fmt::Debug for Next<'_> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Next")
            .field("middlewares", &self.middlewares.len())
            .finish_non_exhaustive()
    }
}

/// Code around every consume: `FastStream`'s `BaseMiddleware.consume_scope`.
///
/// Added with [`MessageBroker::add_middleware`](super::MessageBroker::add_middleware);
/// the first added runs outermost, as in `FastStream`. The body is decoded
/// before the chain runs and deserialized into the handler's type inside
/// it, so a body that is not valid JSON never reaches a middleware and one
/// that does not fit the handler's type fails inside them, as in Python.
pub trait ConsumeMiddleware: Send + Sync {
    /// Handle `message`, calling `next` to go on.
    fn consume<'a>(
        &'a self,
        message: &'a QueueMessage,
        next: Next<'a>,
    ) -> BoxFuture<'a, ConsumeResult>;
}

/// Report a terminally-failed consume to a [`DeadLetterSink`]:
/// Python's `make_dead_letter_middleware`.
pub(crate) struct DeadLetterMiddleware {
    pub(crate) sink: Arc<dyn DeadLetterSink>,
    pub(crate) max_attempts: i64,
    pub(crate) broker: Weak<Inner>,
}

impl ConsumeMiddleware for DeadLetterMiddleware {
    fn consume<'a>(
        &'a self,
        message: &'a QueueMessage,
        next: Next<'a>,
    ) -> BoxFuture<'a, ConsumeResult> {
        Box::pin(async move {
            let error: BoxError = match next.run(message).await {
                Ok(()) => return Ok(()),
                Err(error) => error,
            };
            if error.is::<ConcurrentDeliveryError>()
                || delivery_attempt(&message.headers) < self.max_attempts
            {
                return Err(error);
            }
            let error: Arc<dyn std::error::Error + Send + Sync> = Arc::from(error);
            let letter: DeadLetter = DeadLetter {
                task_name: message.channel().to_owned(),
                task_id: message.message_id.clone(),
                exception: Arc::clone(&error),
                retries: self.max_attempts - 1,
                args: Vec::new(),
                kwargs: [("body".to_owned(), body_value(&message.body))]
                    .into_iter()
                    .collect(),
            };
            if let Err(sink_error) = self.sink.call(letter).await {
                tracing::error!(error = %sink_error, "dead-letter sink failed");
            }
            if let Some(broker) = self.broker.upgrade()
                && broker.route_to_dead_queue(message).await
            {
                return Ok(());
            }
            Err(Box::new(SharedError(error)))
        })
    }
}

fn body_value(body: &[u8]) -> Value {
    match std::str::from_utf8(body) {
        Ok(text) => Value::String(text.to_owned()),
        Err(_) => Value::Array(body.iter().map(|byte| Value::from(*byte)).collect()),
    }
}

#[derive(Debug)]
struct SharedError(Arc<dyn std::error::Error + Send + Sync>);

impl fmt::Display for SharedError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}", self.0)
    }
}

impl std::error::Error for SharedError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        self.0.source()
    }
}

/// Run each message id at most once: Python's `make_dedup_middleware`.
pub(crate) struct DedupMiddleware {
    pub(crate) store: Arc<dyn DedupStore>,
    pub(crate) ttl_seconds: u64,
}

impl ConsumeMiddleware for DedupMiddleware {
    fn consume<'a>(
        &'a self,
        message: &'a QueueMessage,
        next: Next<'a>,
    ) -> BoxFuture<'a, ConsumeResult> {
        Box::pin(async move {
            let Some(key) = message_key(message) else {
                return next.run(message).await;
            };
            match self.store.claim(&key, self.ttl_seconds).await? {
                DedupStateEnum::Done => return Ok(()),
                DedupStateEnum::InFlight => {
                    return Err(Box::new(ConcurrentDeliveryError::new(key)));
                }
                DedupStateEnum::New => {}
            }
            if let Err(error) = next.run(message).await {
                self.store.release(&key).await?;
                return Err(error);
            }
            self.store.complete(&key, self.ttl_seconds).await
        })
    }
}

/// Open a span per consume and restore the request id: Python's
/// `make_tracing_middleware`.
pub(crate) struct TracingMiddleware;

impl ConsumeMiddleware for TracingMiddleware {
    fn consume<'a>(
        &'a self,
        message: &'a QueueMessage,
        next: Next<'a>,
    ) -> BoxFuture<'a, ConsumeResult> {
        Box::pin(consume_span(
            message.channel(),
            &message.headers,
            next.run(message),
        ))
    }
}
