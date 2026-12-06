//! Redis Streams: `taskiq_redis.RedisStreamBroker` with its defaults.
//!
//! A message is one `XADD <queue_name label or taskiq> * data <body>`; a
//! worker reads the `taskiq` stream through the consumer group `taskiq`
//! (`XREADGROUP ... COUNT 100 BLOCK 2000`), acknowledges with `XACK`, and
//! after every non-empty batch claims what another consumer left pending
//! for ten minutes (`XAUTOCLAIM`).

use std::collections::HashMap;
use std::sync::Arc;

use redis::aio::MultiplexedConnection;
use redis::{AsyncConnectionConfig, FromRedisValue};

use super::{DELIVERY_BUFFER, Deliveries, Delivery};
use crate::tasks::error::TaskQueueError;
use crate::tasks::labels::prepare_label;
use crate::tasks::message::TaskiqMessage;

/// The stream and consumer group `RedisStreamBroker` uses by default.
pub(crate) const STREAM_NAME: &str = "taskiq";

/// The consumer group name.
pub(crate) const STREAM_GROUP: &str = "taskiq";

/// Entries one `XREADGROUP` returns at most (`xread_count`).
pub(crate) const STREAM_READ_COUNT: u32 = 100;

/// Milliseconds one `XREADGROUP` blocks (`xread_block`).
pub(crate) const STREAM_BLOCK_MILLIS: u64 = 2000;

/// Milliseconds a pending entry idles before another consumer claims it
/// (`idle_timeout`).
pub(crate) const STREAM_IDLE_MILLIS: u64 = 600_000;

/// Pending entries one `XAUTOCLAIM` takes (`unacknowledged_batch_size`).
pub(crate) const STREAM_CLAIM_COUNT: u32 = 100;

type Entry = (String, HashMap<String, Vec<u8>>);

/// A Redis Streams transport that writes and reads as
/// `RedisStreamBroker` does.
pub(crate) struct StreamTransport {
    client: redis::Client,
    consumer: String,
    connection: tokio::sync::Mutex<Option<MultiplexedConnection>>,
}

impl StreamTransport {
    pub(crate) fn new(url: &str, consumer: Option<String>) -> Result<Self, TaskQueueError> {
        Ok(Self {
            client: redis::Client::open(url)?,
            consumer: consumer.unwrap_or_else(|| uuid::Uuid::new_v4().to_string()),
            connection: tokio::sync::Mutex::new(None),
        })
    }

    async fn connection(&self) -> Result<MultiplexedConnection, TaskQueueError> {
        let mut slot = self.connection.lock().await;
        if let Some(connection) = slot.as_ref() {
            return Ok(connection.clone());
        }
        let connection: MultiplexedConnection =
            self.client.get_multiplexed_async_connection().await?;
        *slot = Some(connection.clone());
        Ok(connection)
    }

    /// Create the consumer group (`startup`); an existing group is kept.
    pub(crate) async fn startup(&self) -> Result<(), TaskQueueError> {
        let mut connection: MultiplexedConnection = self.connection().await?;
        let created: Result<(), redis::RedisError> = redis::cmd("XGROUP")
            .arg("CREATE")
            .arg(STREAM_NAME)
            .arg(STREAM_GROUP)
            .arg("$")
            .arg("MKSTREAM")
            .query_async(&mut connection)
            .await;
        match created {
            Err(error) if error.code() != Some("BUSYGROUP") => Err(error.into()),
            _ => Ok(()),
        }
    }

    /// Append `message` to its stream (`kick`).
    pub(crate) async fn kick(&self, message: &TaskiqMessage) -> Result<(), TaskQueueError> {
        let stream: String = message
            .labels
            .get("queue_name")
            .map(|value| prepare_label(value).0)
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| STREAM_NAME.to_owned());
        let mut connection: MultiplexedConnection = self.connection().await?;
        redis::cmd("XADD")
            .arg(stream)
            .arg("*")
            .arg("data")
            .arg(message.encode())
            .query_async::<String>(&mut connection)
            .await?;
        Ok(())
    }

    /// Read the stream through the group on a connection of its own
    /// (`listen`).
    pub(crate) async fn listen(&self) -> Result<Deliveries, TaskQueueError> {
        let config: AsyncConnectionConfig = AsyncConnectionConfig::new().set_response_timeout(None);
        let mut reader: MultiplexedConnection = self
            .client
            .get_multiplexed_async_connection_with_config(&config)
            .await?;
        let acks: MultiplexedConnection = self.connection().await?;
        let consumer: Arc<str> = Arc::from(self.consumer.as_str());
        let (sender, receiver) = tokio::sync::mpsc::channel::<Delivery>(DELIVERY_BUFFER);
        tokio::spawn(async move {
            while !sender.is_closed() {
                let fetched: Vec<Entry> = match read(&mut reader, &consumer).await {
                    Ok(fetched) => fetched,
                    Err(error) => {
                        tracing::error!("reading the task stream failed: {error}");
                        break;
                    }
                };
                if fetched.is_empty() {
                    continue;
                }
                let claimed: Vec<Entry> =
                    claim(&mut reader, &consumer).await.unwrap_or_else(|error| {
                        tracing::warn!("claiming pending task messages failed: {error}");
                        Vec::new()
                    });
                for (id, mut fields) in fetched.into_iter().chain(claimed) {
                    let Some(data) = fields.remove("data") else {
                        continue;
                    };
                    let connection: MultiplexedConnection = acks.clone();
                    let item: Delivery = Delivery {
                        data,
                        ack: Some(Box::new(move || Box::pin(acknowledge(connection, id)))),
                    };
                    if sender.send(item).await.is_err() {
                        return;
                    }
                }
            }
        });
        Ok(receiver)
    }
}

async fn read(
    connection: &mut MultiplexedConnection,
    consumer: &str,
) -> Result<Vec<Entry>, redis::RedisError> {
    let reply: redis::Value = redis::cmd("XREADGROUP")
        .arg("GROUP")
        .arg(STREAM_GROUP)
        .arg(consumer)
        .arg("COUNT")
        .arg(STREAM_READ_COUNT)
        .arg("BLOCK")
        .arg(STREAM_BLOCK_MILLIS)
        .arg("STREAMS")
        .arg(STREAM_NAME)
        .arg(">")
        .query_async(connection)
        .await?;
    let streams: Option<Vec<(String, Vec<Entry>)>> = FromRedisValue::from_redis_value(reply)?;
    Ok(streams
        .unwrap_or_default()
        .into_iter()
        .flat_map(|(_, entries)| entries)
        .collect())
}

async fn claim(
    connection: &mut MultiplexedConnection,
    consumer: &str,
) -> Result<Vec<Entry>, redis::RedisError> {
    let reply: Vec<redis::Value> = redis::cmd("XAUTOCLAIM")
        .arg(STREAM_NAME)
        .arg(STREAM_GROUP)
        .arg(consumer)
        .arg(STREAM_IDLE_MILLIS)
        .arg("0-0")
        .arg("COUNT")
        .arg(STREAM_CLAIM_COUNT)
        .query_async(connection)
        .await?;
    let Some(entries) = reply.into_iter().nth(1) else {
        return Ok(Vec::new());
    };
    let entries: Vec<redis::Value> = FromRedisValue::from_redis_value(entries)?;
    Ok(entries
        .into_iter()
        .filter_map(|entry| FromRedisValue::from_redis_value(entry).ok())
        .collect())
}

async fn acknowledge(mut connection: MultiplexedConnection, id: String) {
    let acked: Result<i64, redis::RedisError> = redis::cmd("XACK")
        .arg(STREAM_NAME)
        .arg(STREAM_GROUP)
        .arg(&id)
        .query_async(&mut connection)
        .await;
    if let Err(error) = acked {
        tracing::error!("ack of task message {id} failed: {error}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stream_defaults_match_redis_stream_broker() {
        assert_eq!((STREAM_NAME, STREAM_GROUP), ("taskiq", "taskiq"));
        assert_eq!(STREAM_READ_COUNT, 100);
        assert_eq!(STREAM_BLOCK_MILLIS, 2000);
        assert_eq!(STREAM_IDLE_MILLIS, 600_000);
        assert_eq!(STREAM_CLAIM_COUNT, 100);
    }
}
