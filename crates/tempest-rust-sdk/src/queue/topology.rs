//! Declarative queue topology: Python's `tempest_fastapi_sdk.queue.topology`.
//!
//! A channel is a plain name, which covers most of what a service
//! publishes. The properties that decide whether a queue survives a broker
//! restart, where a rejected message goes and how long it lives are not
//! part of a name: [`QueueSpec`] carries them as typed data, and the broker
//! translates the part its transport understands. **A field a transport
//! cannot express is refused**, never dropped: a dropped dead-letter
//! exchange is a queue that looks configured and discards every failure.

use serde_json::{Map, Value};

use super::error::{QueueError, UnsupportedTopologyError};
use crate::python;

/// AMQP argument naming the exchange a rejected message is routed to.
pub const DEAD_LETTER_EXCHANGE_ARG: &str = "x-dead-letter-exchange";

/// AMQP argument overriding the routing key used when dead-lettering.
pub const DEAD_LETTER_ROUTING_KEY_ARG: &str = "x-dead-letter-routing-key";

/// AMQP argument expiring a message after N milliseconds.
pub const MESSAGE_TTL_ARG: &str = "x-message-ttl";

/// AMQP argument enabling a priority queue with N levels.
pub const MAX_PRIORITY_ARG: &str = "x-max-priority";

/// AMQP argument capping how many messages the queue holds.
pub const MAX_LENGTH_ARG: &str = "x-max-length";

/// AMQP argument selecting the queue implementation (classic/quorum).
pub const QUEUE_TYPE_ARG: &str = "x-queue-type";

/// Suffix [`QueueSpec::consumer`] gives the dead-letter queue it names.
pub const DEAD_LETTER_QUEUE_SUFFIX: &str = ".dlq";

macro_rules! str_enum {
    ($(#[$meta:meta])* $name:ident { $($(#[$variant_meta:meta])* $variant:ident => $value:literal),+ $(,)? }) => {
        $(#[$meta])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
        pub enum $name {
            $($(#[$variant_meta])* $variant),+
        }

        impl $name {
            /// Every member, in declaration order.
            pub const MEMBERS: &'static [Self] = &[$(Self::$variant),+];

            /// The member's value, as Python's `str()` writes it.
            #[must_use]
            pub const fn value(self) -> &'static str {
                match self {
                    $(Self::$variant => $value),+
                }
            }

            /// The member whose value is exactly `value`.
            #[must_use]
            pub fn from_value(value: &str) -> Option<Self> {
                Self::MEMBERS.iter().copied().find(|member| member.value() == value)
            }
        }
    };
}

str_enum! {
    /// Which broker a [`QueueSpec`] is being translated for: Python's
    /// `TransportEnum`.
    ///
    /// The Rust SDK ships the `RabbitMQ` transport only (D42); the other
    /// members exist so a spec can be checked against them and the messages
    /// name them as Python does.
    TransportEnum {
        /// `rabbitmq`.
        Rabbitmq => "rabbitmq",
        /// `redis`.
        Redis => "redis",
        /// `kafka`.
        Kafka => "kafka",
        /// `nats`.
        Nats => "nats",
        /// `unknown`: a custom broker, treated as supporting nothing beyond a
        /// name.
        Unknown => "unknown",
    }
}

str_enum! {
    /// `RabbitMQ` queue implementation: Python's `QueueTypeEnum`.
    #[derive(Default)]
    QueueTypeEnum {
        /// `classic`: the default.
        #[default]
        Classic => "classic",
        /// `quorum`: Raft-replicated; no `x-max-priority`.
        Quorum => "quorum",
    }
}

str_enum! {
    /// AMQP exchange type: Python's `ExchangeKindEnum`.
    #[derive(Default)]
    ExchangeKindEnum {
        /// `topic`: routes by pattern. The default.
        #[default]
        Topic => "topic",
        /// `direct`: routes by exact key.
        Direct => "direct",
        /// `fanout`: every bound queue gets a copy.
        Fanout => "fanout",
        /// `headers`: routes by message headers.
        Headers => "headers",
    }
}

/// An exchange to publish to or bind a queue to: Python's `ExchangeSpec`.
///
/// Durable by default: a non-durable exchange vanishes on restart and takes
/// every binding to it along.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExchangeSpec {
    /// The exchange name.
    pub name: String,
    /// The exchange type.
    pub kind: ExchangeKindEnum,
    /// Whether it survives a broker restart.
    pub durable: bool,
}

impl ExchangeSpec {
    /// A durable topic exchange named `name`.
    #[must_use]
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            kind: ExchangeKindEnum::Topic,
            durable: true,
        }
    }
}

/// Bind a queue to an exchange under a routing key: Python's
/// `ExchangeBinding`.
///
/// Each consumer's queue bound to the same exchange under the same key gets
/// its own copy of every event published there.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExchangeBinding {
    /// The exchange to bind to. Declared when the subscriber starts.
    pub exchange: ExchangeSpec,
    /// The key (a pattern, on a topic exchange) the queue receives.
    pub routing_key: String,
}

/// Where a rejected message goes: Python's `DeadLetterSpec`.
///
/// Naming a `queue` makes the topology complete: the exchange and that
/// queue are declared and bound before any subscriber starts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeadLetterSpec {
    exchange: String,
    routing_key: Option<String>,
    queue: Option<String>,
}

impl DeadLetterSpec {
    /// A dead-letter target.
    ///
    /// # Errors
    ///
    /// [`QueueError::Value`] when `queue` is set and `routing_key` is not:
    /// the queue is bound by it.
    pub fn new(
        exchange: impl Into<String>,
        routing_key: Option<String>,
        queue: Option<String>,
    ) -> Result<Self, QueueError> {
        if let (Some(queue), None) = (&queue, &routing_key) {
            return Err(QueueError::value(format!(
                "DeadLetterSpec(queue={}) needs a routing_key: the queue is bound by it, and the \
                 original key of a fanned-out event is shared by every consumer of it.",
                python::repr_str(queue)
            )));
        }
        Ok(Self {
            exchange: exchange.into(),
            routing_key,
            queue,
        })
    }

    pub(crate) fn unchecked(exchange: String, routing_key: Option<String>) -> Self {
        Self {
            exchange,
            routing_key,
            queue: None,
        }
    }

    /// The exchange rejected messages are published to.
    #[must_use]
    pub fn exchange(&self) -> &str {
        &self.exchange
    }

    /// The routing key used when dead-lettering; `None` keeps the
    /// message's own.
    #[must_use]
    pub fn routing_key(&self) -> Option<&str> {
        self.routing_key.as_deref()
    }

    /// The dead-letter queue declared and bound under
    /// [`routing_key`](Self::routing_key), if any.
    #[must_use]
    pub fn queue(&self) -> Option<&str> {
        self.queue.as_deref()
    }
}

/// The optional fields of a [`QueueSpec`], Python's keyword arguments.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueueSpecOptions {
    /// Whether the queue survives a broker restart. `true`.
    pub durable: bool,
    /// Where rejected messages go.
    pub dead_letter: Option<DeadLetterSpec>,
    /// Discard (or dead-letter) a message after this many milliseconds.
    pub message_ttl_ms: Option<i64>,
    /// Enable a priority queue with this many levels. Not on quorum queues.
    pub max_priority: Option<i64>,
    /// Cap the queue at this many messages.
    pub max_length: Option<i64>,
    /// Classic or quorum.
    pub queue_type: QueueTypeEnum,
    /// Bind the queue to an exchange under a routing key.
    pub binding: Option<ExchangeBinding>,
}

impl Default for QueueSpecOptions {
    fn default() -> Self {
        Self {
            durable: true,
            dead_letter: None,
            message_ttl_ms: None,
            max_priority: None,
            max_length: None,
            queue_type: QueueTypeEnum::Classic,
            binding: None,
        }
    }
}

/// A channel plus the topology it needs: Python's `QueueSpec`.
///
/// Accepted anywhere a channel name is (see [`Channel`]).
///
/// ```
/// use tempest_rust_sdk::queue::{DeadLetterSpec, QueueSpec, QueueSpecOptions, QueueTypeEnum};
///
/// let spec: QueueSpec = QueueSpec::new(
///     "orders.paid",
///     QueueSpecOptions {
///         dead_letter: Some(DeadLetterSpec::new("dlx", None, None).unwrap()),
///         queue_type: QueueTypeEnum::Quorum,
///         ..QueueSpecOptions::default()
///     },
/// )
/// .unwrap();
/// assert_eq!(spec.name(), "orders.paid");
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueueSpec {
    name: String,
    options: QueueSpecOptions,
}

impl QueueSpec {
    /// A spec for `name` with `options`.
    ///
    /// # Errors
    ///
    /// [`QueueError::UnsupportedTopology`] when priorities are combined with
    /// a quorum queue; [`QueueError::Value`] when a numeric field is not
    /// positive. Checked in that order, as Python's `__post_init__`.
    pub fn new(name: impl Into<String>, options: QueueSpecOptions) -> Result<Self, QueueError> {
        let name: String = name.into();
        if options.max_priority.is_some() && options.queue_type == QueueTypeEnum::Quorum {
            return Err(QueueError::unsupported(format!(
                "QueueSpec({}) sets max_priority on a quorum queue; RabbitMQ implements \
                 priorities only for classic queues. Drop max_priority, or use \
                 QueueTypeEnum.CLASSIC.",
                python::repr_str(&name)
            )));
        }
        for (field, value) in [
            ("message_ttl_ms", options.message_ttl_ms),
            ("max_priority", options.max_priority),
            ("max_length", options.max_length),
        ] {
            if let Some(value) = value.filter(|value| *value <= 0) {
                return Err(QueueError::value(format!(
                    "QueueSpec({}).{field} must be positive, got {value}.",
                    python::repr_str(&name)
                )));
            }
        }
        Ok(Self { name, options })
    }

    pub(crate) fn with_options(name: String, options: QueueSpecOptions) -> Self {
        Self { name, options }
    }

    /// A spec carrying nothing but `name`: portable everywhere, exactly
    /// like the bare name.
    #[must_use]
    pub fn named(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            options: QueueSpecOptions::default(),
        }
    }

    /// One consumer's queue for an event published to `exchange`: Python's
    /// `QueueSpec.consumer`.
    ///
    /// The queue is `<consumer>.<channel>`, durable, bound to `exchange`
    /// under `channel`. With `dead_letter_exchange`, a rejected message is
    /// routed there under the **queue name** into `<queue>.dlq`.
    #[must_use]
    pub fn consumer(
        consumer: &str,
        channel: &str,
        exchange: ExchangeSpec,
        dead_letter_exchange: Option<&str>,
        queue_type: QueueTypeEnum,
    ) -> Self {
        let name: String = format!("{consumer}.{channel}");
        let dead_letter: Option<DeadLetterSpec> =
            dead_letter_exchange.map(|exchange| DeadLetterSpec {
                exchange: exchange.to_owned(),
                routing_key: Some(name.clone()),
                queue: Some(format!("{name}{DEAD_LETTER_QUEUE_SUFFIX}")),
            });
        Self {
            options: QueueSpecOptions {
                dead_letter,
                queue_type,
                binding: Some(ExchangeBinding {
                    exchange,
                    routing_key: channel.to_owned(),
                }),
                ..QueueSpecOptions::default()
            },
            name,
        }
    }

    /// The channel name.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Whether the queue survives a broker restart.
    #[must_use]
    pub fn durable(&self) -> bool {
        self.options.durable
    }

    /// Where rejected messages go.
    #[must_use]
    pub fn dead_letter(&self) -> Option<&DeadLetterSpec> {
        self.options.dead_letter.as_ref()
    }

    /// The message TTL, in milliseconds.
    #[must_use]
    pub fn message_ttl_ms(&self) -> Option<i64> {
        self.options.message_ttl_ms
    }

    /// The number of priority levels.
    #[must_use]
    pub fn max_priority(&self) -> Option<i64> {
        self.options.max_priority
    }

    /// The length cap.
    #[must_use]
    pub fn max_length(&self) -> Option<i64> {
        self.options.max_length
    }

    /// Classic or quorum.
    #[must_use]
    pub fn queue_type(&self) -> QueueTypeEnum {
        self.options.queue_type
    }

    /// The exchange binding.
    #[must_use]
    pub fn binding(&self) -> Option<&ExchangeBinding> {
        self.options.binding.as_ref()
    }
}

/// A channel as the broker methods take it: a bare name or a full
/// [`QueueSpec`], Python's `str | QueueSpec`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Channel {
    /// A plain channel name.
    Name(String),
    /// A channel with its topology.
    Spec(QueueSpec),
}

impl Channel {
    /// The channel name for either form: Python's `channel_name`.
    #[must_use]
    pub fn name(&self) -> &str {
        match self {
            Self::Name(name) => name,
            Self::Spec(spec) => spec.name(),
        }
    }

    /// The spec, when this channel carries one.
    #[must_use]
    pub fn spec(&self) -> Option<&QueueSpec> {
        match self {
            Self::Name(_) => None,
            Self::Spec(spec) => Some(spec),
        }
    }
}

impl From<&str> for Channel {
    fn from(name: &str) -> Self {
        Self::Name(name.to_owned())
    }
}

impl From<String> for Channel {
    fn from(name: String) -> Self {
        Self::Name(name)
    }
}

impl From<QueueSpec> for Channel {
    fn from(spec: QueueSpec) -> Self {
        Self::Spec(spec)
    }
}

impl From<&QueueSpec> for Channel {
    fn from(spec: &QueueSpec) -> Self {
        Self::Spec(spec.clone())
    }
}

/// The channel name for either accepted form: Python's `channel_name`.
#[must_use]
pub fn channel_name(channel: &Channel) -> &str {
    channel.name()
}

/// The fields `transport` cannot express for `spec`, in declaration order:
/// Python's `unsupported_fields`.
///
/// Only fields set away from their default count, which keeps
/// `QueueSpec::named(..)` portable everywhere. `RabbitMQ` expresses all.
#[must_use]
pub fn unsupported_fields(spec: &QueueSpec, transport: TransportEnum) -> Vec<&'static str> {
    if transport == TransportEnum::Rabbitmq {
        return Vec::new();
    }
    let defaults: QueueSpecOptions = QueueSpecOptions::default();
    let options: &QueueSpecOptions = &spec.options;
    [
        ("durable", options.durable != defaults.durable),
        ("dead_letter", options.dead_letter.is_some()),
        ("message_ttl_ms", options.message_ttl_ms.is_some()),
        ("max_priority", options.max_priority.is_some()),
        ("max_length", options.max_length.is_some()),
        ("queue_type", options.queue_type != defaults.queue_type),
        ("binding", options.binding.is_some()),
    ]
    .into_iter()
    .filter_map(|(field, set)| set.then_some(field))
    .collect()
}

/// Refuse a spec that sets a field `transport` cannot honor: Python's
/// `require_supported`.
///
/// # Errors
///
/// [`UnsupportedTopologyError`] naming each field.
pub fn require_supported(
    spec: &QueueSpec,
    transport: TransportEnum,
) -> Result<(), UnsupportedTopologyError> {
    let missing: Vec<&str> = unsupported_fields(spec, transport);
    if missing.is_empty() {
        return Ok(());
    }
    Err(UnsupportedTopologyError::new(format!(
        "QueueSpec({}) sets {}, which the {} transport cannot express. Remove the field, or use \
         a bare channel name and configure the topology outside the SDK.",
        python::repr_str(spec.name()),
        missing.join(", "),
        transport.value()
    )))
}

/// The AMQP `arguments` table for `spec`: Python's `rabbit_arguments`.
///
/// Always carries the queue type, as `FastStream` declares it, so an
/// existing queue is not re-declared with different arguments (which
/// `RabbitMQ` refuses with `PRECONDITION_FAILED`).
#[must_use]
pub fn rabbit_arguments(spec: &QueueSpec) -> Map<String, Value> {
    let mut arguments: Map<String, Value> = Map::new();
    arguments.insert(
        QUEUE_TYPE_ARG.to_owned(),
        Value::from(spec.queue_type().value()),
    );
    if let Some(dead_letter) = spec.dead_letter() {
        arguments.insert(
            DEAD_LETTER_EXCHANGE_ARG.to_owned(),
            Value::from(dead_letter.exchange()),
        );
        if let Some(routing_key) = dead_letter.routing_key() {
            arguments.insert(
                DEAD_LETTER_ROUTING_KEY_ARG.to_owned(),
                Value::from(routing_key),
            );
        }
    }
    for (argument, value) in [
        (MESSAGE_TTL_ARG, spec.message_ttl_ms()),
        (MAX_PRIORITY_ARG, spec.max_priority()),
        (MAX_LENGTH_ARG, spec.max_length()),
    ] {
        if let Some(value) = value {
            arguments.insert(argument.to_owned(), Value::from(value));
        }
    }
    arguments
}
