//! How a task message reaches a worker: the brokers `TaskQueue` builds.
//!
//! Each transport writes the bytes and the broker-side shape of the
//! `TaskIQ` broker it stands for, so a Python worker consumes what a Rust
//! producer sends and the other way round.

mod amqp;
#[cfg(feature = "tasks-redis")]
mod stream;

pub(crate) use amqp::AmqpTransport;
#[cfg(feature = "tasks-redis")]
pub(crate) use stream::StreamTransport;

use crate::core::BoxFuture;

/// Settles one delivery: `AckableMessage.ack`.
pub(crate) type Ack = Box<dyn FnOnce() -> BoxFuture<'static, ()> + Send>;

/// One message a transport hands the worker.
pub(crate) struct Delivery {
    /// The message body.
    pub(crate) data: Vec<u8>,
    /// How to acknowledge it; `None` where the broker has no ack.
    pub(crate) ack: Option<Ack>,
}

/// The deliveries of a listening transport, in arrival order.
pub(crate) type Deliveries = tokio::sync::mpsc::Receiver<Delivery>;

/// How many deliveries wait in the channel between broker and worker.
pub(crate) const DELIVERY_BUFFER: usize = 1;
