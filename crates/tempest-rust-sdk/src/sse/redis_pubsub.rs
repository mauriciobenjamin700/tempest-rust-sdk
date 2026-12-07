//! [`SsePubSub`] over the Redis client of the `cache` feature: the bus
//! Python's `SSEBroker(redis=...)` runs on.

use futures_util::StreamExt;
use redis::aio::{ConnectionManager, PubSub};
use redis::{Client, Msg};
use tokio::sync::mpsc;

use super::broker::{PubSubMessage, SsePubSub};
use crate::cache::AsyncRedisManager;
use crate::core::{BoxError, BoxFuture};

/// `PUBLISH` goes through the manager's shared connection, so it needs
/// [`AsyncRedisManager::connect`] first, as every other command does.
/// `PSUBSCRIBE` opens a dedicated connection to the manager's URL, because a
/// subscribed connection takes no other command (redis-py does the same
/// with `redis.pubsub()`), and forwards each message until the receiver is
/// dropped or the connection ends.
impl SsePubSub for AsyncRedisManager {
    fn publish(
        &self,
        channel: String,
        message: String,
    ) -> BoxFuture<'static, Result<(), BoxError>> {
        let client: Result<ConnectionManager, BoxError> = self
            .client()
            .map_err(|error| -> BoxError { Box::new(error) });
        Box::pin(async move {
            let mut connection: ConnectionManager = client?;
            redis::cmd("PUBLISH")
                .arg(channel)
                .arg(message)
                .query_async::<i64>(&mut connection)
                .await?;
            Ok(())
        })
    }

    fn psubscribe(
        &self,
        pattern: String,
    ) -> BoxFuture<'static, Result<mpsc::UnboundedReceiver<PubSubMessage>, BoxError>> {
        let url: String = self.url().to_owned();
        Box::pin(async move {
            let mut pubsub: PubSub = Client::open(url.as_str())?.get_async_pubsub().await?;
            pubsub.psubscribe(pattern).await?;
            let (sender, receiver) = mpsc::unbounded_channel::<PubSubMessage>();
            tokio::spawn(async move {
                let mut messages = pubsub.into_on_message();
                while let Some(message) = messages.next().await {
                    let message: Msg = message;
                    let forwarded: PubSubMessage = PubSubMessage {
                        channel: message.get_channel_name().as_bytes().to_vec(),
                        data: message.get_payload_bytes().to_vec(),
                    };
                    if sender.send(forwarded).is_err() {
                        break;
                    }
                }
            });
            Ok(receiver)
        })
    }
}
