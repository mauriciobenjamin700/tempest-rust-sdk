//! Message queue primitives over `RabbitMQ`: Python's
//! `tempest_fastapi_sdk.queue`, behind the `queue` feature.
//!
//! [`MessageBroker`] is the typed facade: build it with
//! [`MessageBroker::rabbitmq`], declare consumers with
//! [`on`](MessageBroker::on) or a [`Consumer`], publish with
//! [`publish`](MessageBroker::publish) or a typed [`Publisher`].
//! [`QueueSpec`] carries the topology (dead-letter exchange, TTL, quorum,
//! exchange binding), [`retry_queues`] the delayed-retry chain, and
//! [`MessageBroker::dead_letter`], [`MessageBroker::deduplicate`] and
//! [`MessageBroker::enable_tracing`] the failure handling. Messages,
//! queues, exchanges and bindings are the ones the Python SDK declares and
//! publishes, so the two consume each other's events.
//!
//! The transport is `lapin` (D42). Python's `FastStream` also speaks Redis,
//! Kafka and NATS; those transports are not ported. `RedisDedupStore` needs
//! the `cache` feature, the trace context `otel`. The `lapin` crate is
//! re-exported for what the facade does not cover.

mod broker;
mod consumer;
mod dedup;
mod error;
mod message;
mod middleware;
mod propagation;
mod publisher;
mod reliability;
mod topology;

pub use broker::{
    APP_ID, MessageBroker, PublishExchange, PublishOptions, PublishResult, RabbitOptions,
    ReplayOptions, ReplaySource,
};
pub use consumer::{AckPolicy, Consumer, ConsumerOptions, Subscription, subscribe};
#[cfg(feature = "cache")]
pub use dedup::RedisDedupStore;
pub use dedup::{
    ConcurrentDeliveryError, DEFAULT_DEDUP_TTL_SECONDS, DONE, DedupStateEnum, DedupStore,
    IN_FLIGHT, MESSAGE_ID_HEADER, MemoryDedupStore, message_key,
};
pub use error::{QueueError, UnsupportedTopologyError};
pub use lapin;
#[cfg(feature = "tasks")]
pub(crate) use message::json_to_table;
pub use message::{Payload, QueueMessage};
pub use middleware::{ConsumeMiddleware, ConsumeResult, Next};
#[cfg(feature = "otel")]
pub use propagation::extract_context;
pub use propagation::{
    MESSAGING_SYSTEM, REQUEST_ID_HEADER, TRACEPARENT_HEADER, consume_span, inject_context,
};
pub use publisher::Publisher;
pub use reliability::{
    ConsumerRetryPolicy, DEAD_SUFFIX, DEATH_HEADERS, DEFAULT_MAX_ATTEMPTS, DEFAULT_REPLAY_LIMIT,
    DEFAULT_RETRY_DELAY_MS, DeadLetter, DeadLetterSink, EXPIRED_REASON, RETRY_SUFFIX,
    RetryQueuesOptions, RetryTopology, delivery_attempt, replay_headers, retry_queues,
};
pub use topology::{
    Channel, DEAD_LETTER_EXCHANGE_ARG, DEAD_LETTER_QUEUE_SUFFIX, DEAD_LETTER_ROUTING_KEY_ARG,
    DeadLetterSpec, ExchangeBinding, ExchangeKindEnum, ExchangeSpec, MAX_LENGTH_ARG,
    MAX_PRIORITY_ARG, MESSAGE_TTL_ARG, QUEUE_TYPE_ARG, QueueSpec, QueueSpecOptions, QueueTypeEnum,
    TransportEnum, channel_name, rabbit_arguments, require_supported, unsupported_fields,
};
