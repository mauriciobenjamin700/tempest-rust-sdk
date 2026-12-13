//! `MessageBroker`: Python's `tempest_fastapi_sdk.queue.broker`, over
//! `lapin` instead of `FastStream` (D42).

mod consume;
mod declare;

use std::collections::HashSet;
use std::fmt;
use std::future::Future;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use indexmap::IndexMap;
use lapin::options::{BasicPublishOptions, ConfirmSelectOptions};
use lapin::types::{FieldTable, ShortString};
use lapin::{BasicProperties, Confirmation, Connection, ConnectionProperties};
use serde::de::DeserializeOwned;
use serde_json::{Map, Value};
use tokio::task::JoinHandle;
use uuid::Uuid;

pub use declare::{ReplayOptions, ReplaySource};

use super::consumer::{
    AckPolicy, Consumer, ConsumerOptions, Subscription, consumer_name, subscribe,
};
use super::dedup::{DEFAULT_DEDUP_TTL_SECONDS, DedupStore};
use super::error::QueueError;
use super::message::{Payload, json_to_table};
use super::middleware::{
    ConsumeMiddleware, DeadLetterMiddleware, DedupMiddleware, TracingMiddleware,
};
use super::propagation::inject_context;
use super::publisher::Publisher;
use super::reliability::{DEFAULT_MAX_ATTEMPTS, DeadLetterSink, RetryTopology};
use super::topology::{Channel, ExchangeSpec, QueueSpec, TransportEnum, require_supported};
use crate::core::BoxError;
use crate::python;

/// The broker's confirmation of a publish: `lapin`'s [`Confirmation`], the
/// AMQP `ConfirmationFrameType` Python returns.
pub type PublishResult = Confirmation;

/// The `app-id` property every message carries (D11: Python writes
/// `faststream-<version>`).
pub const APP_ID: &str = concat!("tempest-rust-sdk-", env!("CARGO_PKG_VERSION"));

const NOT_CONNECTED_PUBLISH: &str = "MessageBroker.connect() must be called before publishing.";

/// The knobs of [`MessageBroker::rabbitmq`], Python's keyword arguments.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RabbitOptions {
    /// Whether [`connect`](MessageBroker::connect) declares the dead-letter
    /// topology the specs name. `true`.
    pub declare_topology: bool,
    /// Connection-wide cap on unacknowledged messages per consumer (AMQP
    /// `basic.qos`). Without one, a slow handler accumulates the backlog in
    /// memory. Per-consumer overrides go on [`ConsumerOptions::prefetch`].
    pub prefetch: Option<u16>,
}

impl Default for RabbitOptions {
    fn default() -> Self {
        Self {
            declare_topology: true,
            prefetch: None,
        }
    }
}

/// Where [`MessageBroker::publish`] sends a message besides the queue named
/// by the channel: Python's `exchange=` argument.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PublishExchange {
    /// An exchange declared on the first publish to it, and not again until
    /// [`disconnect`](MessageBroker::disconnect).
    Spec(ExchangeSpec),
    /// An exchange that already exists, passed through undeclared.
    Name(String),
}

impl From<ExchangeSpec> for PublishExchange {
    fn from(spec: ExchangeSpec) -> Self {
        Self::Spec(spec)
    }
}

impl From<&str> for PublishExchange {
    fn from(name: &str) -> Self {
        Self::Name(name.to_owned())
    }
}

/// The options of one publish: Python's keyword arguments of `publish`,
/// `FastStream`'s included. `None` means the default.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PublishOptions {
    /// Publish to this exchange; the channel is then the routing key (the
    /// binding's key for a bound spec).
    pub exchange: Option<PublishExchange>,
    /// The id deduplication keys on; a fresh UUID when `None`.
    pub message_id: Option<String>,
    /// Message headers. The request id and trace context are added.
    pub headers: Option<Map<String, Value>>,
    /// The correlation id; a fresh UUID when `None`, as `FastStream` does.
    pub correlation_id: Option<String>,
    /// Persistent delivery mode (2) instead of transient (1).
    pub persist: Option<bool>,
    /// Message priority; `0` when `None`.
    pub priority: Option<u8>,
    /// The `reply-to` property.
    pub reply_to: Option<String>,
    /// Overrides the content type the payload implies.
    pub content_type: Option<String>,
    /// The `content-encoding` property.
    pub content_encoding: Option<String>,
    /// The `type` property (`FastStream`'s `message_type`).
    pub message_type: Option<String>,
    /// Per-message TTL. Python's `expiration` takes seconds; it travels in
    /// milliseconds.
    pub expiration: Option<Duration>,
    /// The `timestamp` property, in seconds; now when `None`.
    pub timestamp: Option<u64>,
}

impl PublishOptions {
    pub(crate) fn over(self, defaults: &Self) -> Self {
        let defaults: Self = defaults.clone();
        Self {
            exchange: self.exchange.or(defaults.exchange),
            message_id: self.message_id.or(defaults.message_id),
            headers: self.headers.or(defaults.headers),
            correlation_id: self.correlation_id.or(defaults.correlation_id),
            persist: self.persist.or(defaults.persist),
            priority: self.priority.or(defaults.priority),
            reply_to: self.reply_to.or(defaults.reply_to),
            content_type: self.content_type.or(defaults.content_type),
            content_encoding: self.content_encoding.or(defaults.content_encoding),
            message_type: self.message_type.or(defaults.message_type),
            expiration: self.expiration.or(defaults.expiration),
            timestamp: self.timestamp.or(defaults.timestamp),
        }
    }
}

#[derive(Default)]
struct Live {
    connection: Option<Arc<Connection>>,
    channel: Option<lapin::Channel>,
    consumers: Vec<JoinHandle<()>>,
    declared_exchanges: HashSet<String>,
}

pub(crate) struct Inner {
    url: String,
    options: RabbitOptions,
    live: tokio::sync::Mutex<Live>,
    connected: AtomicBool,
    specs: Mutex<IndexMap<String, QueueSpec>>,
    subscriptions: Mutex<Vec<Subscription>>,
    middlewares: Mutex<Vec<Arc<dyn ConsumeMiddleware>>>,
    retry_topologies: Mutex<IndexMap<String, RetryTopology>>,
}

fn locked<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Typed publish/subscribe over `RabbitMQ`: Python's `MessageBroker`.
///
/// A producer [`publish`](Self::publish)es to a **channel** and every
/// consumer subscribed to it with [`on`](Self::on) receives it. Delivery is
/// at-least-once, so handlers should be idempotent (see
/// [`deduplicate`](Self::deduplicate)). Clones share the connection.
///
/// ```
/// use tempest_rust_sdk::queue::{ConsumerOptions, MessageBroker, RabbitOptions};
///
/// let mq: MessageBroker = MessageBroker::rabbitmq("amqp://guest:guest@127.0.0.1:5672/%2f", RabbitOptions::default());
/// mq.on("orders.paid", ConsumerOptions::default(), |order_id: String| async move {
///     println!("paid {order_id}");
///     Ok(())
/// })
/// .unwrap();
/// assert!(!mq.is_connected());
/// ```
#[derive(Clone)]
pub struct MessageBroker {
    inner: Arc<Inner>,
}

impl fmt::Debug for MessageBroker {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("MessageBroker")
            .field("transport", &self.transport())
            .finish_non_exhaustive()
    }
}

impl MessageBroker {
    /// A `RabbitMQ` broker for `url` (`amqp://user:password@host:port/vhost`),
    /// Python's `MessageBroker.rabbitmq`. Nothing connects until
    /// [`connect`](Self::connect). `amqps://` is refused there: `lapin` is
    /// built without TLS (D42).
    #[must_use]
    pub fn rabbitmq(url: impl Into<String>, options: RabbitOptions) -> Self {
        Self {
            inner: Arc::new(Inner {
                url: url.into(),
                options,
                live: tokio::sync::Mutex::new(Live::default()),
                connected: AtomicBool::new(false),
                specs: Mutex::new(IndexMap::new()),
                subscriptions: Mutex::new(Vec::new()),
                middlewares: Mutex::new(Vec::new()),
                retry_topologies: Mutex::new(IndexMap::new()),
            }),
        }
    }

    /// The transport this broker speaks: always
    /// [`TransportEnum::Rabbitmq`] (D42).
    #[must_use]
    pub fn transport(&self) -> TransportEnum {
        TransportEnum::Rabbitmq
    }

    /// The topology declared through this broker, by channel name, in
    /// registration order: a copy.
    #[must_use]
    pub fn specs(&self) -> IndexMap<String, QueueSpec> {
        locked(&self.inner.specs).clone()
    }

    /// The retry chains [`declare_retry_topology`](Self::declare_retry_topology)
    /// declared, in declaration order.
    fn retry_chains(&self) -> Vec<RetryTopology> {
        locked(&self.inner.retry_topologies)
            .values()
            .cloned()
            .collect()
    }

    fn bind(&self, channel: &Channel) -> Result<(), QueueError> {
        if let Channel::Spec(spec) = channel {
            require_supported(spec, self.transport())?;
            locked(&self.inner.specs).insert(spec.name().to_owned(), spec.clone());
        }
        Ok(())
    }

    /// Register `handler` as a consumer of `channel`: Python's `@on`.
    ///
    /// The body is deserialized into `M` (see [`subscribe`]). A spec with a
    /// binding declares its exchange and binds the queue under the
    /// binding's key.
    ///
    /// # Errors
    ///
    /// [`QueueError::Value`] when the spec has a dead-letter exchange and
    /// the ack policy never sends a failed message there.
    pub fn on<M, F, Fut>(
        &self,
        channel: impl Into<Channel>,
        options: ConsumerOptions,
        handler: F,
    ) -> Result<(), QueueError>
    where
        M: DeserializeOwned + Send + 'static,
        F: Fn(M) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<(), BoxError>> + Send + 'static,
    {
        self.add_subscription(subscribe(channel, options, handler))
    }

    fn add_subscription(&self, mut subscription: Subscription) -> Result<(), QueueError> {
        subscription.options.ack_policy =
            subscriber_ack_policy(&subscription.channel, subscription.options.ack_policy)?;
        self.bind(&subscription.channel)?;
        locked(&self.inner.subscriptions).push(subscription);
        Ok(())
    }

    /// Wire every subscription of a [`Consumer`]: Python's `register`.
    ///
    /// A subscription without its own prefetch or ack policy takes the
    /// consumer's.
    ///
    /// # Errors
    ///
    /// [`QueueError::Value`] when the consumer declares no subscription, or
    /// as [`on`](Self::on).
    pub fn register<C: Consumer>(&self, consumer: Arc<C>) -> Result<(), QueueError> {
        let prefetch: Option<u16> = consumer.prefetch();
        let ack_policy: Option<AckPolicy> = consumer.ack_policy();
        let subscriptions: Vec<Subscription> = consumer.subscriptions();
        if subscriptions.is_empty() {
            return Err(QueueError::value(format!(
                "{} declares no subscription; return at least one from Consumer::subscriptions.",
                consumer_name::<C>()
            )));
        }
        for mut subscription in subscriptions {
            subscription.options.prefetch = subscription.options.prefetch.or(prefetch);
            subscription.options.ack_policy = subscription.options.ack_policy.or(ack_policy);
            self.add_subscription(subscription)?;
        }
        Ok(())
    }

    /// A typed publisher bound to `channel`: Python's `publisher_for`.
    ///
    /// A spec is validated and registered here, at startup, so a service
    /// that only publishes still declares the dead-letter exchange it names.
    ///
    /// # Errors
    ///
    /// [`QueueError::UnsupportedTopology`] when the spec sets a field the
    /// transport cannot honor.
    pub fn publisher_for<M: serde::Serialize>(
        &self,
        channel: impl Into<Channel>,
        options: PublishOptions,
    ) -> Result<Publisher<M>, QueueError> {
        let channel: Channel = channel.into();
        self.bind(&channel)?;
        Ok(Publisher::new(self, channel, options))
    }

    /// Add a consume middleware; the first added runs outermost. Call it
    /// before [`connect`](Self::connect). The escape hatch Python reaches
    /// through `mq.broker.add_middleware`.
    pub fn add_middleware(&self, middleware: Arc<dyn ConsumeMiddleware>) {
        locked(&self.inner.middlewares).push(middleware);
    }

    /// Route terminally-failed consumes to `sink`: Python's `dead_letter`.
    ///
    /// The sink runs once, on the delivery that reaches `max_attempts`
    /// (counted from `x-death`). On a queue of a chain declared with
    /// [`declare_retry_topology`](Self::declare_retry_topology) the message
    /// is then published to the chain's dead exchange and acknowledged, so
    /// it rests in the dead queue (D11: Python keeps retrying it and calls
    /// the sink on every later delivery). Elsewhere it is rejected as
    /// before. Call it before [`connect`](Self::connect).
    pub fn dead_letter(&self, sink: impl DeadLetterSink + 'static, max_attempts: Option<i64>) {
        self.add_middleware(Arc::new(DeadLetterMiddleware {
            sink: Arc::new(sink),
            max_attempts: max_attempts.unwrap_or(DEFAULT_MAX_ATTEMPTS),
            broker: Arc::downgrade(&self.inner),
        }));
    }

    /// Run each message id at most once across redeliveries: Python's
    /// `deduplicate`. Not exactly-once (see [`DedupStore`](super::DedupStore)). Call it
    /// before [`connect`](Self::connect).
    pub fn deduplicate(&self, store: Arc<dyn DedupStore>, ttl_seconds: Option<u64>) {
        self.add_middleware(Arc::new(DedupMiddleware {
            store,
            ttl_seconds: ttl_seconds.unwrap_or(DEFAULT_DEDUP_TTL_SECONDS),
        }));
    }

    /// Run each consume in a span linked to the publish, with the
    /// publisher's request id: Python's `enable_tracing`. Call it before
    /// [`connect`](Self::connect).
    pub fn enable_tracing(&self) {
        self.add_middleware(Arc::new(TracingMiddleware));
    }

    /// Connect, declare the topology and start the consumers: Python's
    /// `connect`. Idempotent.
    ///
    /// The dead-letter topology is declared **before** any consumer starts,
    /// so a message rejected on its first delivery already has somewhere to
    /// go; a declaration the broker refuses closes the connection and is
    /// returned.
    ///
    /// # Errors
    ///
    /// [`QueueError::Amqp`] when the connection or a declaration fails.
    pub async fn connect(&self) -> Result<(), QueueError> {
        let mut live = self.inner.live.lock().await;
        if live.connection.is_some() {
            return Ok(());
        }
        let connection: Arc<Connection> = Arc::new(
            Connection::connect(
                &default_vhost_url(&self.inner.url),
                ConnectionProperties::default(),
            )
            .await?,
        );
        let started: Result<(lapin::Channel, Vec<JoinHandle<()>>), QueueError> =
            self.start(&connection).await;
        match started {
            Ok((channel, consumers)) => {
                live.connection = Some(connection);
                self.inner.connected.store(true, Ordering::Release);
                live.channel = Some(channel);
                live.consumers = consumers;
                Ok(())
            }
            Err(error) => {
                let _ = connection.close(200, ShortString::from("OK")).await;
                Err(error)
            }
        }
    }

    async fn start(
        &self,
        connection: &Arc<Connection>,
    ) -> Result<(lapin::Channel, Vec<JoinHandle<()>>), QueueError> {
        let channel: lapin::Channel = connection.create_channel().await?;
        channel
            .confirm_select(ConfirmSelectOptions::default())
            .await?;
        if self.inner.options.declare_topology {
            declare::declare_dead_letters(&channel, &self.specs(), &self.retry_chains()).await?;
        }
        let subscriptions: Vec<Subscription> = locked(&self.inner.subscriptions).clone();
        let middlewares: Arc<[Arc<dyn ConsumeMiddleware>]> =
            locked(&self.inner.middlewares).clone().into();
        let mut consumers: Vec<JoinHandle<()>> = Vec::with_capacity(subscriptions.len());
        for subscription in subscriptions {
            match consume::start(
                connection,
                subscription,
                self.inner.options.prefetch,
                Arc::clone(&middlewares),
            )
            .await
            {
                Ok(handle) => consumers.push(handle),
                Err(error) => {
                    consumers.iter().for_each(JoinHandle::abort);
                    return Err(error);
                }
            }
        }
        Ok((channel, consumers))
    }

    /// Stop the consumers and close the connection: Python's `disconnect`.
    ///
    /// Forgets which exchanges [`publish`](Self::publish) declared.
    pub async fn disconnect(&self) {
        let mut live = self.inner.live.lock().await;
        for consumer in live.consumers.drain(..) {
            consumer.abort();
        }
        live.channel = None;
        live.declared_exchanges.clear();
        self.inner.connected.store(false, Ordering::Release);
        if let Some(connection) = live.connection.take()
            && let Err(error) = connection.close(200, ShortString::from("OK")).await
        {
            tracing::warn!("closing the AMQP connection failed: {error}");
        }
    }

    /// Whether [`connect`](Self::connect) succeeded and
    /// [`disconnect`](Self::disconnect) has not run since.
    #[must_use]
    pub fn is_connected(&self) -> bool {
        self.inner.connected.load(Ordering::Acquire)
    }

    /// Whether the connection is alive right now: Python's `health_check`,
    /// which on `RabbitMQ` reads the live connection state. `false` before
    /// [`connect`](Self::connect).
    pub async fn health_check(&self) -> bool {
        let live = self.inner.live.lock().await;
        live.connection
            .as_ref()
            .is_some_and(|connection| connection.status().connected())
    }

    /// Publish `message` to `channel`: Python's `publish`.
    ///
    /// Straight to the queue named by the channel, or with
    /// [`PublishOptions::exchange`] to that exchange under the channel (the
    /// binding's key for a bound spec). Every message gets a `message_id`
    /// (a fresh UUID unless given), a correlation id, the request id and
    /// trace context in its headers and the publisher's confirmation is
    /// awaited.
    ///
    /// # Errors
    ///
    /// [`QueueError::Runtime`] before [`connect`](Self::connect);
    /// [`QueueError::Amqp`] when the broker refuses it.
    pub async fn publish(
        &self,
        channel: impl Into<Channel>,
        message: impl Into<Payload>,
        options: PublishOptions,
    ) -> Result<PublishResult, QueueError> {
        let channel: Channel = channel.into();
        let amqp: lapin::Channel = self.inner.channel(NOT_CONNECTED_PUBLISH).await?;
        let mut headers: Map<String, Value> = options.headers.clone().unwrap_or_default();
        inject_context(&mut headers);
        let (body, generated) = message.into().encode();
        let properties: BasicProperties = properties(&options, generated, &headers);
        let (exchange, routing_key): (String, String) = match &options.exchange {
            None => (String::new(), channel.name().to_owned()),
            Some(target) => {
                let name: String = match target {
                    PublishExchange::Spec(spec) => {
                        self.declare_exchange_once(&amqp, spec).await?;
                        spec.name.clone()
                    }
                    PublishExchange::Name(name) => name.clone(),
                };
                let key: String = channel.spec().and_then(QueueSpec::binding).map_or_else(
                    || channel.name().to_owned(),
                    |binding| binding.routing_key.clone(),
                );
                (name, key)
            }
        };
        let confirmation: Confirmation = amqp
            .basic_publish(
                ShortString::from(exchange),
                ShortString::from(routing_key),
                BasicPublishOptions {
                    mandatory: true,
                    ..BasicPublishOptions::default()
                },
                &body,
                properties,
            )
            .await?
            .await?;
        Ok(confirmation)
    }

    async fn declare_exchange_once(
        &self,
        channel: &lapin::Channel,
        exchange: &ExchangeSpec,
    ) -> Result<(), QueueError> {
        if self
            .inner
            .live
            .lock()
            .await
            .declared_exchanges
            .contains(&exchange.name)
        {
            return Ok(());
        }
        declare::declare_exchange(channel, exchange).await?;
        self.inner
            .live
            .lock()
            .await
            .declared_exchanges
            .insert(exchange.name.clone());
        Ok(())
    }
}

impl Inner {
    async fn channel(&self, message: &str) -> Result<lapin::Channel, QueueError> {
        self.live
            .lock()
            .await
            .channel
            .clone()
            .ok_or_else(|| QueueError::Runtime(message.to_owned()))
    }
}

fn properties(
    options: &PublishOptions,
    generated: Option<&'static str>,
    headers: &Map<String, Value>,
) -> BasicProperties {
    let mut properties: BasicProperties = BasicProperties::default()
        .with_delivery_mode(if options.persist.unwrap_or(false) {
            2
        } else {
            1
        })
        .with_correlation_id(ShortString::from(
            options
                .correlation_id
                .clone()
                .unwrap_or_else(|| Uuid::new_v4().to_string()),
        ))
        .with_headers(json_to_table(headers))
        .with_priority(options.priority.unwrap_or(0))
        .with_message_id(ShortString::from(
            options
                .message_id
                .clone()
                .unwrap_or_else(|| Uuid::new_v4().to_string()),
        ))
        .with_timestamp(options.timestamp.unwrap_or_else(now_seconds))
        .with_app_id(ShortString::from(APP_ID));
    if let Some(content_type) = options.content_type.as_deref().or(generated) {
        properties = properties.with_content_type(ShortString::from(content_type));
    }
    if let Some(reply_to) = &options.reply_to {
        properties = properties.with_reply_to(ShortString::from(reply_to.as_str()));
    }
    if let Some(encoding) = &options.content_encoding {
        properties = properties.with_content_encoding(ShortString::from(encoding.as_str()));
    }
    if let Some(kind) = &options.message_type {
        properties = properties.with_type(ShortString::from(kind.as_str()));
    }
    if let Some(expiration) = options.expiration {
        properties =
            properties.with_expiration(ShortString::from(expiration.as_millis().to_string()));
    }
    properties
}

/// `url` with an empty vhost path (`amqp://host/`, `amqp://host//`)
/// dropped, so `lapin` connects to the default vhost `/`: `aiormq` reads
/// `path.strip("/") or "/"`, while `lapin` takes the `/` alone as the vhost
/// named `""`, which the broker refuses.
fn default_vhost_url(url: &str) -> String {
    let Some((scheme, rest)) = url.split_once("://") else {
        return url.to_owned();
    };
    let (location, query): (&str, Option<&str>) = match rest.split_once('?') {
        Some((location, query)) => (location, Some(query)),
        None => (rest, None),
    };
    let Some((authority, path)) = location.split_once('/') else {
        return url.to_owned();
    };
    if !path.trim_matches('/').is_empty() {
        return url.to_owned();
    }
    match query {
        Some(query) => format!("{scheme}://{authority}?{query}"),
        None => format!("{scheme}://{authority}"),
    }
}

fn now_seconds() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs())
}

/// The ack policy a consumer runs under: Python's `_subscriber_ack_policy`.
///
/// A spec with a dead-letter exchange pins [`AckPolicy::RejectOnError`]
/// when none is asked, and refuses one that never dead-letters.
fn subscriber_ack_policy(
    channel: &Channel,
    asked: Option<AckPolicy>,
) -> Result<Option<AckPolicy>, QueueError> {
    let Some(spec) = channel.spec().filter(|spec| spec.dead_letter().is_some()) else {
        return Ok(asked);
    };
    match asked {
        None | Some(AckPolicy::RejectOnError) => Ok(Some(AckPolicy::RejectOnError)),
        Some(policy) => Err(QueueError::value(format!(
            "QueueSpec({}) has a dead-letter exchange, but ack_policy={} never sends a failed \
             message there; use REJECT_ON_ERROR (the default).",
            python::repr_str(spec.name()),
            policy.name()
        ))),
    }
}

pub(crate) fn empty_table() -> FieldTable {
    FieldTable::default()
}

#[cfg(test)]
mod tests {
    use super::default_vhost_url;

    #[test]
    fn an_empty_vhost_path_is_the_default_vhost() {
        assert_eq!(
            default_vhost_url("amqp://g:pw@host:5672/"),
            "amqp://g:pw@host:5672"
        );
        assert_eq!(
            default_vhost_url("amqp://host//?heartbeat=10"),
            "amqp://host?heartbeat=10"
        );
        assert_eq!(default_vhost_url("amqp://host"), "amqp://host");
        assert_eq!(default_vhost_url("amqp://host/%2f"), "amqp://host/%2f");
        assert_eq!(
            default_vhost_url("amqp://host/tenant"),
            "amqp://host/tenant"
        );
    }
}
