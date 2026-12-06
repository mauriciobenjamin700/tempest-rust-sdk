//! Consumers: Python's `tempest_fastapi_sdk.queue.consumer`, plus the ack
//! policy `FastStream` owns in Python.

use std::any::type_name;
use std::fmt;
use std::future::Future;
use std::sync::Arc;

use serde::de::DeserializeOwned;

use super::message::Decoded;
use super::topology::Channel;
use crate::core::{BoxError, BoxFuture};

/// When a consumed message is acknowledged: `FastStream`'s `AckPolicy`.
///
/// `MANUAL` has no counterpart: a Rust handler gets the decoded body, not
/// the delivery to acknowledge (D11).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AckPolicy {
    /// `ack_first`: acknowledge on receipt, whatever the handler does.
    AckFirst,
    /// `ack`: acknowledge after the handler, also when it failed.
    Ack,
    /// `reject_on_error`: acknowledge on success, reject without requeue on
    /// failure, so a dead-letter exchange receives it. `FastStream`'s default
    /// for `RabbitMQ`, and the SDK's.
    RejectOnError,
    /// `nack_on_error`: acknowledge on success, requeue on failure.
    NackOnError,
}

impl AckPolicy {
    /// Every member.
    pub const MEMBERS: [Self; 4] = [
        Self::AckFirst,
        Self::Ack,
        Self::RejectOnError,
        Self::NackOnError,
    ];

    /// The member's value: `ack_first`, `ack`, `reject_on_error`,
    /// `nack_on_error`.
    #[must_use]
    pub const fn value(self) -> &'static str {
        match self {
            Self::AckFirst => "ack_first",
            Self::Ack => "ack",
            Self::RejectOnError => "reject_on_error",
            Self::NackOnError => "nack_on_error",
        }
    }

    /// The member's name, as Python's `AckPolicy.X.name` writes it.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::AckFirst => "ACK_FIRST",
            Self::Ack => "ACK",
            Self::RejectOnError => "REJECT_ON_ERROR",
            Self::NackOnError => "NACK_ON_ERROR",
        }
    }

    /// The member whose value is exactly `value`.
    #[must_use]
    pub fn from_value(value: &str) -> Option<Self> {
        Self::MEMBERS
            .into_iter()
            .find(|member| member.value() == value)
    }
}

/// The knobs of one consumer: Python's keyword arguments of `on` and
/// `subscribe`. `None` inherits (the [`Consumer`]'s value, then the
/// broker's).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ConsumerOptions {
    /// Cap on unacknowledged messages pushed to this consumer (AMQP
    /// `basic.qos`), overriding the broker-wide one.
    pub prefetch: Option<u16>,
    /// The ack policy; pinned to [`AckPolicy::RejectOnError`] on a spec with
    /// a dead-letter exchange.
    pub ack_policy: Option<AckPolicy>,
}

pub(crate) type DecodedHandler =
    Arc<dyn Fn(Decoded) -> BoxFuture<'static, Result<(), BoxError>> + Send + Sync>;

/// One channel to handler binding: Python's `Subscription`.
///
/// Built by [`subscribe`]; [`MessageBroker::register`](super::MessageBroker::register)
/// wires each one.
#[derive(Clone)]
pub struct Subscription {
    pub(crate) channel: Channel,
    pub(crate) options: ConsumerOptions,
    pub(crate) handler: DecodedHandler,
}

impl Subscription {
    /// The channel subscribed.
    #[must_use]
    pub fn channel(&self) -> &Channel {
        &self.channel
    }

    /// The consumer knobs.
    #[must_use]
    pub fn options(&self) -> ConsumerOptions {
        self.options
    }
}

impl fmt::Debug for Subscription {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Subscription")
            .field("channel", &self.channel)
            .field("options", &self.options)
            .finish_non_exhaustive()
    }
}

/// Bind `handler` to `channel`: Python's `@subscribe`.
///
/// The body is decoded as `FastStream` decodes it (JSON by `content-type`,
/// text, or bytes) and then deserialized into `M`, the role of the
/// Pydantic annotation: a body that does not fit `M` fails the consume
/// without reaching the handler.
pub fn subscribe<M, F, Fut>(
    channel: impl Into<Channel>,
    options: ConsumerOptions,
    handler: F,
) -> Subscription
where
    M: DeserializeOwned + Send + 'static,
    F: Fn(M) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Result<(), BoxError>> + Send + 'static,
{
    let handler: Arc<F> = Arc::new(handler);
    Subscription {
        channel: channel.into(),
        options,
        handler: Arc::new(move |decoded: Decoded| {
            let handler: Arc<F> = Arc::clone(&handler);
            Box::pin(async move {
                let message: M = decoded.into_message()?;
                handler(message).await
            })
        }),
    }
}

/// A class-based consumer: Python's `Consumer`.
///
/// Python has two forms, a constructor (`channel` + `schema` + `handle`)
/// and grouped `@subscribe` methods; both become
/// [`subscriptions`](Self::subscriptions) here, each built with
/// [`subscribe`]. [`prefetch`](Self::prefetch) and
/// [`ack_policy`](Self::ack_policy) apply to every subscription that sets
/// none of its own.
///
/// ```
/// use std::sync::Arc;
///
/// use tempest_rust_sdk::core::BoxError;
/// use tempest_rust_sdk::queue::{Consumer, ConsumerOptions, Subscription, subscribe};
///
/// struct Orders;
///
/// impl Orders {
///     async fn on_paid(&self, order_id: String) -> Result<(), BoxError> {
///         println!("paid {order_id}");
///         Ok(())
///     }
/// }
///
/// impl Consumer for Orders {
///     fn subscriptions(self: Arc<Self>) -> Vec<Subscription> {
///         vec![subscribe("orders.paid", ConsumerOptions::default(), move |order_id: String| {
///             let this: Arc<Orders> = Arc::clone(&self);
///             async move { this.on_paid(order_id).await }
///         })]
///     }
/// }
///
/// assert_eq!(Arc::new(Orders).subscriptions().len(), 1);
/// ```
pub trait Consumer: Send + Sync + 'static {
    /// Every channel to handler binding this consumer declares.
    fn subscriptions(self: Arc<Self>) -> Vec<Subscription>;

    /// Unacknowledged-message cap for every subscription without its own.
    fn prefetch(&self) -> Option<u16> {
        None
    }

    /// Ack policy for every subscription without its own.
    fn ack_policy(&self) -> Option<AckPolicy> {
        None
    }
}

pub(crate) fn consumer_name<C: ?Sized>() -> &'static str {
    let full: &'static str = type_name::<C>();
    full.rsplit("::").next().unwrap_or(full)
}
