//! One running consumer: declare its queue, consume, run the chain and
//! acknowledge under the ack policy, as `FastStream`'s subscriber does.

use std::future::poll_fn;
use std::pin::Pin;
use std::sync::Arc;

use futures_core::Stream as _;
use lapin::Connection;
use lapin::message::Delivery;
use lapin::options::{
    BasicAckOptions, BasicConsumeOptions, BasicNackOptions, BasicQosOptions, BasicRejectOptions,
};
use lapin::types::ShortString;
use tokio::task::JoinHandle;

use super::declare::declare_subscriber;
use super::empty_table;
use crate::core::BoxFuture;
use crate::queue::consumer::{AckPolicy, Subscription};
use crate::queue::error::QueueError;
use crate::queue::message::{Decoded, QueueMessage};
use crate::queue::middleware::{ConsumeMiddleware, ConsumeResult, Next};
use crate::queue::topology::{Channel, QueueSpec};

/// Open a channel for `subscription`, declare its queue and spawn the loop
/// that consumes it, one message at a time.
pub(super) async fn start(
    connection: &Arc<Connection>,
    subscription: Subscription,
    broker_prefetch: Option<u16>,
    middlewares: Arc<[Arc<dyn ConsumeMiddleware>]>,
) -> Result<JoinHandle<()>, QueueError> {
    let channel: lapin::Channel = connection.create_channel().await?;
    let spec: QueueSpec = match &subscription.channel {
        Channel::Spec(spec) => spec.clone(),
        Channel::Name(name) => QueueSpec::named(name.as_str()),
    };
    declare_subscriber(&channel, &spec).await?;
    if let Some(prefetch) = subscription.options.prefetch.or(broker_prefetch) {
        channel
            .basic_qos(prefetch, BasicQosOptions::default())
            .await?;
    }
    let mut stream = channel
        .basic_consume(
            ShortString::from(spec.name()),
            ShortString::from(""),
            BasicConsumeOptions::default(),
            empty_table(),
        )
        .await?;
    let policy: AckPolicy = subscription
        .options
        .ack_policy
        .unwrap_or(AckPolicy::RejectOnError);
    let queue: String = spec.name().to_owned();
    Ok(tokio::spawn(async move {
        let _channel: lapin::Channel = channel;
        while let Some(delivery) = poll_fn(|context| Pin::new(&mut stream).poll_next(context)).await
        {
            match delivery {
                Ok(delivery) => {
                    handle(delivery, &queue, &subscription, policy, &middlewares).await;
                }
                Err(error) => {
                    tracing::error!("consumer of {queue} stopped: {error}");
                    break;
                }
            }
        }
    }))
}

async fn handle(
    delivery: Delivery,
    queue: &str,
    subscription: &Subscription,
    policy: AckPolicy,
    middlewares: &[Arc<dyn ConsumeMiddleware>],
) {
    let Delivery {
        exchange,
        routing_key,
        redelivered,
        properties,
        data,
        acker,
        ..
    } = delivery;
    if policy == AckPolicy::AckFirst
        && let Err(error) = acker.ack(BasicAckOptions::default()).await
    {
        tracing::error!("ack of a message on {queue} failed: {error}");
    }
    let message: QueueMessage = QueueMessage::from_delivery(
        data,
        properties,
        exchange.as_str().to_owned(),
        routing_key.as_str().to_owned(),
        queue.to_owned(),
        redelivered,
    );
    let result: ConsumeResult = match message.decode() {
        Ok(decoded) => run(&message, decoded, subscription, middlewares).await,
        Err(error) => Err(error),
    };
    if let Err(error) = &result {
        tracing::error!("handler of {queue} failed: {error}");
    }
    let settled: Result<bool, lapin::Error> = match (policy, result.is_ok()) {
        (AckPolicy::AckFirst, _) => Ok(true),
        (AckPolicy::Ack, _) | (_, true) => acker.ack(BasicAckOptions::default()).await,
        (AckPolicy::RejectOnError, false) => {
            acker.reject(BasicRejectOptions { requeue: false }).await
        }
        (AckPolicy::NackOnError, false) => {
            acker
                .nack(BasicNackOptions {
                    requeue: true,
                    ..BasicNackOptions::default()
                })
                .await
        }
    };
    if let Err(error) = settled {
        tracing::error!("settling a message on {queue} failed: {error}");
    }
}

async fn run(
    message: &QueueMessage,
    decoded: Decoded,
    subscription: &Subscription,
    middlewares: &[Arc<dyn ConsumeMiddleware>],
) -> ConsumeResult {
    let handler = || -> BoxFuture<'_, ConsumeResult> { (subscription.handler)(decoded.clone()) };
    Next::new(middlewares, &handler).run(message).await
}
