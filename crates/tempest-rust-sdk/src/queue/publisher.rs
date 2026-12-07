//! Typed publishers: Python's `tempest_fastapi_sdk.queue.publisher`.

use std::fmt;
use std::marker::PhantomData;

use serde::Serialize;

use super::broker::{MessageBroker, PublishOptions, PublishResult};
use super::error::QueueError;
use super::message::Payload;
use super::topology::Channel;

/// A publisher bound to one channel and one payload type: Python's
/// `Publisher[M]`.
///
/// Publishes through [`MessageBroker::publish`], so it keeps the
/// `message_id` deduplication keys on and the trace headers. The payload is
/// serialized to JSON. Python's runtime `schema` check is the type
/// parameter here: publishing another type does not compile.
pub struct Publisher<M> {
    broker: MessageBroker,
    channel: Channel,
    options: PublishOptions,
    message: PhantomData<fn(&M)>,
}

impl<M> fmt::Debug for Publisher<M> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Publisher")
            .field("channel", &self.channel)
            .field("options", &self.options)
            .finish_non_exhaustive()
    }
}

impl<M> Clone for Publisher<M> {
    fn clone(&self) -> Self {
        Self {
            broker: self.broker.clone(),
            channel: self.channel.clone(),
            options: self.options.clone(),
            message: PhantomData,
        }
    }
}

impl<M: Serialize> Publisher<M> {
    /// A publisher on `broker` for `channel`, with `options` as the default
    /// of every publish. Prefer [`MessageBroker::publisher_for`], which also
    /// registers a spec's topology.
    #[must_use]
    pub fn new(
        broker: &MessageBroker,
        channel: impl Into<Channel>,
        options: PublishOptions,
    ) -> Self {
        Self {
            broker: broker.clone(),
            channel: channel.into(),
            options,
            message: PhantomData,
        }
    }

    /// The destination.
    #[must_use]
    pub fn channel(&self) -> &Channel {
        &self.channel
    }

    /// Publish `message`; a field set in `options` wins over the default
    /// given at construction.
    ///
    /// # Errors
    ///
    /// As [`MessageBroker::publish`], plus [`QueueError::Encode`] when
    /// `message` does not serialize.
    pub async fn publish(
        &self,
        message: &M,
        options: PublishOptions,
    ) -> Result<PublishResult, QueueError> {
        let payload: Payload = Payload::json(message)?;
        self.broker
            .publish(self.channel.clone(), payload, options.over(&self.options))
            .await
    }
}
