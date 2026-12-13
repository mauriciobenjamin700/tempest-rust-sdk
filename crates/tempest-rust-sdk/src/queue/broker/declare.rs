//! What the broker declares, replays and dead-letters over AMQP.

use indexmap::IndexMap;
use lapin::options::{
    BasicGetOptions, BasicNackOptions, BasicPublishOptions, ExchangeDeclareOptions,
    QueueBindOptions, QueueDeclareOptions,
};
use lapin::types::{AMQPValue, FieldTable, ShortString};
use lapin::{BasicProperties, ExchangeKind};
use serde_json::{Map, Value};
use uuid::Uuid;

use super::{APP_ID, Inner, MessageBroker, empty_table, locked, now_seconds};
use crate::python;
use crate::queue::error::QueueError;
use crate::queue::message::{QueueMessage, json_to_table};
use crate::queue::reliability::{DEATH_HEADERS, DEFAULT_REPLAY_LIMIT, RetryTopology};
use crate::queue::topology::{
    ExchangeKindEnum, ExchangeSpec, QUEUE_TYPE_ARG, QueueSpec, rabbit_arguments,
};

/// Where [`MessageBroker::replay_dead_letters`] reads from: Python's
/// `QueueSpec | RetryTopology | str`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReplaySource {
    /// A spec whose [`DeadLetterSpec`](crate::queue::DeadLetterSpec) names a
    /// queue: that queue is replayed into the spec's own.
    Spec(QueueSpec),
    /// A retry chain: its dead queue is replayed into its main one.
    Topology(Box<RetryTopology>),
    /// A bare dead-letter queue; needs `into`.
    Name(String),
}

impl From<QueueSpec> for ReplaySource {
    fn from(spec: QueueSpec) -> Self {
        Self::Spec(spec)
    }
}

impl From<RetryTopology> for ReplaySource {
    fn from(topology: RetryTopology) -> Self {
        Self::Topology(Box::new(topology))
    }
}

impl From<&str> for ReplaySource {
    fn from(name: &str) -> Self {
        Self::Name(name.to_owned())
    }
}

/// The options of [`MessageBroker::replay_dead_letters`], Python's keyword
/// arguments.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReplayOptions {
    /// The queue to return messages to; only for a bare name.
    pub into: Option<String>,
    /// Most messages to move in this call.
    pub limit: u64,
}

impl Default for ReplayOptions {
    fn default() -> Self {
        Self {
            into: None,
            limit: DEFAULT_REPLAY_LIMIT,
        }
    }
}

fn replay_route(source: &ReplaySource, into: Option<&str>) -> Result<(String, String), QueueError> {
    if let ReplaySource::Name(name) = source {
        return into.map_or_else(
            || {
                Err(QueueError::value(format!(
                    "replay_dead_letters({}) needs into=: a bare dead-letter queue does not say \
                     where its messages came from.",
                    python::repr_str(name)
                )))
            },
            |into| Ok((name.clone(), into.to_owned())),
        );
    }
    if into.is_some() {
        return Err(QueueError::value(
            "into= is only for a bare queue name; the spec or topology already names the origin \
             queue.",
        ));
    }
    match source {
        ReplaySource::Topology(topology) => Ok((
            topology.dead.name().to_owned(),
            topology.main.name().to_owned(),
        )),
        ReplaySource::Spec(spec) => spec
            .dead_letter()
            .and_then(|dead_letter| dead_letter.queue())
            .map(|queue| (queue.to_owned(), spec.name().to_owned()))
            .ok_or_else(|| {
                QueueError::value(format!(
                    "QueueSpec({}) names no dead-letter queue to replay from; build it with \
                     QueueSpec.consumer(..., dead_letter_exchange=...) or set \
                     DeadLetterSpec.queue.",
                    python::repr_str(spec.name())
                ))
            }),
        ReplaySource::Name(_) => unreachable!("handled above"),
    }
}

fn exchange_kind(kind: ExchangeKindEnum) -> ExchangeKind {
    match kind {
        ExchangeKindEnum::Topic => ExchangeKind::Topic,
        ExchangeKindEnum::Direct => ExchangeKind::Direct,
        ExchangeKindEnum::Fanout => ExchangeKind::Fanout,
        ExchangeKindEnum::Headers => ExchangeKind::Headers,
    }
}

pub(super) async fn declare_exchange(
    channel: &lapin::Channel,
    exchange: &ExchangeSpec,
) -> Result<(), QueueError> {
    channel
        .exchange_declare(
            ShortString::from(exchange.name.as_str()),
            exchange_kind(exchange.kind),
            ExchangeDeclareOptions {
                durable: exchange.durable,
                ..ExchangeDeclareOptions::default()
            },
            empty_table(),
        )
        .await?;
    Ok(())
}

pub(super) async fn declare_queue(
    channel: &lapin::Channel,
    name: &str,
    durable: bool,
    arguments: &Map<String, Value>,
) -> Result<(), QueueError> {
    channel
        .queue_declare(
            ShortString::from(name),
            QueueDeclareOptions {
                durable,
                ..QueueDeclareOptions::default()
            },
            json_to_table(arguments),
        )
        .await?;
    Ok(())
}

pub(super) async fn bind(
    channel: &lapin::Channel,
    queue: &str,
    exchange: &str,
    routing_key: &str,
) -> Result<(), QueueError> {
    channel
        .queue_bind(
            ShortString::from(queue),
            ShortString::from(exchange),
            ShortString::from(routing_key),
            QueueBindOptions::default(),
            empty_table(),
        )
        .await?;
    Ok(())
}

/// Declare a subscriber's queue the way `FastStream` does: the spec's
/// exchange and binding first, then the queue with its arguments.
pub(super) async fn declare_subscriber(
    channel: &lapin::Channel,
    spec: &QueueSpec,
) -> Result<(), QueueError> {
    if let Some(binding) = spec.binding() {
        declare_exchange(channel, &binding.exchange).await?;
    }
    declare_queue(
        channel,
        spec.name(),
        spec.durable(),
        &rabbit_arguments(spec),
    )
    .await?;
    if let Some(binding) = spec.binding() {
        bind(
            channel,
            spec.name(),
            &binding.exchange.name,
            &binding.routing_key,
        )
        .await?;
    }
    Ok(())
}

/// Declare the three exchanges and queues of a retry chain, and bind
/// them: Python's `_declare_chain`.
async fn declare_chain(
    channel: &lapin::Channel,
    topology: &RetryTopology,
) -> Result<(), QueueError> {
    for (spec, exchange) in [
        (&topology.main, &topology.main_exchange),
        (&topology.retry, &topology.retry_exchange),
        (&topology.dead, &topology.dead_exchange),
    ] {
        declare_exchange(channel, &ExchangeSpec::new(exchange.as_str())).await?;
        declare_queue(
            channel,
            spec.name(),
            spec.durable(),
            &rabbit_arguments(spec),
        )
        .await?;
        bind(channel, spec.name(), exchange, &topology.channel).await?;
        tracing::info!(
            "Bound {} to {exchange} (routing key {})",
            spec.name(),
            topology.channel
        );
    }
    Ok(())
}

/// Declare the dead-letter exchanges `specs` name and the exchanges of the
/// remembered retry `chains`, bind the dead-letter queues, then declare
/// each chain again: Python's `declare_topology`.
pub(super) async fn declare_dead_letters(
    channel: &lapin::Channel,
    specs: &IndexMap<String, QueueSpec>,
    chains: &[RetryTopology],
) -> Result<Vec<String>, QueueError> {
    let mut exchanges: Vec<String> = specs
        .values()
        .filter_map(|spec| spec.dead_letter().map(|dead| dead.exchange().to_owned()))
        .chain(chains.iter().flat_map(|topology| {
            [
                topology.main_exchange.clone(),
                topology.retry_exchange.clone(),
                topology.dead_exchange.clone(),
            ]
        }))
        .collect();
    exchanges.sort();
    exchanges.dedup();
    for name in &exchanges {
        declare_exchange(channel, &ExchangeSpec::new(name.as_str())).await?;
        tracing::info!("Declared dead-letter exchange {name}");
    }
    for spec in specs.values() {
        let Some(dead_letter) = spec.dead_letter() else {
            continue;
        };
        let (Some(queue), Some(routing_key)) = (dead_letter.queue(), dead_letter.routing_key())
        else {
            continue;
        };
        let arguments: Map<String, Value> = [(
            QUEUE_TYPE_ARG.to_owned(),
            Value::from(spec.queue_type().value()),
        )]
        .into_iter()
        .collect();
        declare_queue(channel, queue, true, &arguments).await?;
        bind(channel, queue, dead_letter.exchange(), routing_key).await?;
        tracing::info!(
            "Bound dead-letter queue {queue} to {} (routing key {routing_key})",
            dead_letter.exchange()
        );
    }
    for topology in chains {
        declare_chain(channel, topology).await?;
    }
    Ok(exchanges)
}

impl MessageBroker {
    /// Declare the dead-letter exchanges and queues the registered specs
    /// name, and the retry chains already declared: Python's
    /// `declare_topology`. [`connect`](Self::connect) runs it
    /// unless [`RabbitOptions::declare_topology`](super::RabbitOptions) is
    /// off. Idempotent.
    ///
    /// Returns the exchange names declared, sorted.
    ///
    /// # Errors
    ///
    /// [`QueueError::Runtime`] before [`connect`](Self::connect);
    /// [`QueueError::Amqp`] when the broker refuses a declaration.
    pub async fn declare_topology(&self) -> Result<Vec<String>, QueueError> {
        let channel: lapin::Channel = self
            .inner
            .channel("MessageBroker.connect() must be called before declaring.")
            .await?;
        declare_dead_letters(&channel, &self.specs(), &self.retry_chains()).await
    }

    /// Declare **and bind** the three queues of a retry chain: Python's
    /// `declare_retry_topology`. Idempotent.
    ///
    /// The chain is remembered, so [`dead_letter`](Self::dead_letter) can
    /// move a message whose budget is spent into its dead queue.
    ///
    /// # Errors
    ///
    /// [`QueueError::Runtime`] before [`connect`](Self::connect) (D11);
    /// [`QueueError::Amqp`] when the broker refuses a declaration.
    pub async fn declare_retry_topology(&self, topology: &RetryTopology) -> Result<(), QueueError> {
        let channel: lapin::Channel = self
            .inner
            .channel("MessageBroker.connect() must be called before declaring.")
            .await?;
        declare_chain(&channel, topology).await?;
        locked(&self.inner.retry_topologies)
            .insert(topology.main.name().to_owned(), topology.clone());
        Ok(())
    }

    /// Move dead-lettered messages back to the queue they failed on:
    /// Python's `replay_dead_letters`.
    ///
    /// Each message is read from the dead-letter queue, republished
    /// straight to the origin queue through the default exchange with its
    /// body and properties (persisted, without `expiration`, `app_id` and
    /// `user_id`, and without the broker's `x-death` bookkeeping, so it
    /// gets a fresh budget) and only then acknowledged. A failed publish
    /// puts the message back and stops the run. At least once: a lost
    /// `ack` after a good publish delivers it twice.
    ///
    /// Returns how many messages went back.
    ///
    /// # Errors
    ///
    /// [`QueueError::Value`] when `limit` is 0 or the source and `into`
    /// disagree; [`QueueError::Runtime`] before [`connect`](Self::connect);
    /// [`QueueError::Amqp`] when a queue does not exist (nothing is read)
    /// or the broker refuses the publish.
    pub async fn replay_dead_letters(
        &self,
        source: impl Into<ReplaySource>,
        options: ReplayOptions,
    ) -> Result<u64, QueueError> {
        if options.limit < 1 {
            return Err(QueueError::value(format!(
                "limit must be at least 1, got {}.",
                options.limit
            )));
        }
        let (dead, origin) = replay_route(&source.into(), options.into.as_deref())?;
        let live = self.inner.live.lock().await;
        let connection = live.connection.clone().ok_or_else(|| {
            QueueError::Runtime(
                "MessageBroker.connect() must be called before replaying.".to_owned(),
            )
        })?;
        drop(live);
        let channel: lapin::Channel = connection.create_channel().await?;
        channel
            .confirm_select(lapin::options::ConfirmSelectOptions::default())
            .await?;
        let passive: QueueDeclareOptions = QueueDeclareOptions {
            passive: true,
            ..QueueDeclareOptions::default()
        };
        channel
            .queue_declare(ShortString::from(origin.as_str()), passive, empty_table())
            .await?;
        channel
            .queue_declare(ShortString::from(dead.as_str()), passive, empty_table())
            .await?;
        let mut moved: u64 = 0;
        while moved < options.limit {
            let Some(raw) = channel
                .basic_get(ShortString::from(dead.as_str()), BasicGetOptions::default())
                .await?
            else {
                break;
            };
            let delivery = raw.delivery;
            let published: Result<(), QueueError> = async {
                channel
                    .basic_publish(
                        ShortString::from(""),
                        ShortString::from(origin.as_str()),
                        BasicPublishOptions {
                            mandatory: true,
                            ..BasicPublishOptions::default()
                        },
                        &delivery.data,
                        replay_properties(&delivery.properties),
                    )
                    .await?
                    .await?;
                Ok(())
            }
            .await;
            if let Err(error) = published {
                if let Err(nack) = delivery
                    .acker
                    .nack(BasicNackOptions {
                        requeue: true,
                        ..BasicNackOptions::default()
                    })
                    .await
                {
                    tracing::error!(
                        "Could not requeue a replayed message; the broker will on close: {nack}"
                    );
                }
                let _ = channel.close(200, ShortString::from("OK")).await;
                return Err(error);
            }
            delivery
                .acker
                .ack(lapin::options::BasicAckOptions::default())
                .await?;
            moved += 1;
        }
        let _ = channel.close(200, ShortString::from("OK")).await;
        tracing::info!("Replayed {moved} message(s) from {dead} into {origin}");
        Ok(moved)
    }
}

/// The properties a replayed message travels with, as Python's replay
/// hands them to `FastStream` (which fills a missing correlation id, the
/// clock and a priority of 0, and `aio_pika` a missing message id).
fn replay_properties(original: &BasicProperties) -> BasicProperties {
    let headers: FieldTable = original
        .headers()
        .as_ref()
        .map(|headers| {
            headers
                .inner()
                .iter()
                .filter(|(key, _)| !DEATH_HEADERS.contains(&key.as_str()))
                .map(|(key, value)| (key.clone(), value.clone()))
                .collect::<std::collections::BTreeMap<ShortString, AMQPValue>>()
                .into()
        })
        .unwrap_or_default();
    let mut properties: BasicProperties = BasicProperties::default()
        .with_delivery_mode(2)
        .with_message_id(
            original
                .message_id()
                .clone()
                .unwrap_or_else(|| ShortString::from(Uuid::new_v4().simple().to_string())),
        )
        .with_correlation_id(
            original
                .correlation_id()
                .clone()
                .unwrap_or_else(|| ShortString::from(Uuid::new_v4().to_string())),
        )
        .with_headers(headers)
        .with_priority(original.priority().unwrap_or(0))
        .with_timestamp(original.timestamp().unwrap_or_else(now_seconds))
        .with_app_id(ShortString::from(APP_ID));
    if let Some(value) = original.content_type() {
        properties = properties.with_content_type(value.clone());
    }
    if let Some(value) = original.content_encoding() {
        properties = properties.with_content_encoding(value.clone());
    }
    if let Some(value) = original.kind() {
        properties = properties.with_type(value.clone());
    }
    if let Some(value) = original.reply_to() {
        properties = properties.with_reply_to(value.clone());
    }
    properties
}

impl Inner {
    /// Publish a message whose retry budget is spent to the dead exchange
    /// of its chain; `false` when the queue has no chain or the publish
    /// failed.
    pub(crate) async fn route_to_dead_queue(&self, message: &QueueMessage) -> bool {
        let Some(topology) = locked(&self.retry_topologies).get(&message.queue).cloned() else {
            return false;
        };
        let Ok(channel) = self.channel("").await else {
            return false;
        };
        let published: Result<(), lapin::Error> = async {
            channel
                .basic_publish(
                    ShortString::from(topology.dead_exchange.as_str()),
                    ShortString::from(topology.channel.as_str()),
                    BasicPublishOptions::default(),
                    &message.body,
                    message.properties.clone(),
                )
                .await?
                .await?;
            Ok(())
        }
        .await;
        match published {
            Ok(()) => true,
            Err(error) => {
                tracing::error!(
                    "Could not move a message out of {} into {}: {error}",
                    message.queue,
                    topology.dead_exchange
                );
                false
            }
        }
    }
}
