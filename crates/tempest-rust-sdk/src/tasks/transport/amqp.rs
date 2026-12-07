//! `RabbitMQ`: `taskiq_aio_pika.AioPikaBroker` with its defaults.
//!
//! One topic exchange `taskiq`, one quorum queue `taskiq` bound under its
//! own name and dead-lettering into the quorum queue `taskiq.dead_letter`.
//! A message carries the task id, the task name and every label text in
//! its headers, persistent, with the `priority` label as priority.

use std::future::poll_fn;
use std::pin::Pin;

use futures_core::Stream as _;
use lapin::options::{
    BasicAckOptions, BasicConsumeOptions, BasicPublishOptions, BasicQosOptions,
    ConfirmSelectOptions, ExchangeDeclareOptions, QueueBindOptions, QueueDeclareOptions,
};
use lapin::types::{FieldTable, ShortString};
use lapin::{BasicProperties, Connection, ConnectionProperties, ExchangeKind};
use serde_json::{Map, Value};

use super::{DELIVERY_BUFFER, Deliveries, Delivery};
use crate::queue::json_to_table;
use crate::tasks::error::TaskQueueError;
use crate::tasks::message::TaskiqMessage;

/// The exchange, queue and routing key `AioPikaBroker` uses by default.
pub(crate) const AMQP_EXCHANGE: &str = "taskiq";

/// The default task queue, bound under its own name.
pub(crate) const AMQP_QUEUE: &str = "taskiq";

/// Where rejected task messages go: `<queue>.dead_letter`.
pub(crate) const AMQP_DEAD_LETTER_QUEUE: &str = "taskiq.dead_letter";

/// `AioPikaBroker`'s prefetch (`qos`).
pub(crate) const AMQP_PREFETCH: u16 = 10;

/// A `RabbitMQ` transport that declares, publishes and consumes as
/// `AioPikaBroker` does.
pub(crate) struct AmqpTransport {
    url: String,
    live: tokio::sync::Mutex<Option<Live>>,
}

struct Live {
    connection: Connection,
    write: lapin::Channel,
}

impl AmqpTransport {
    pub(crate) fn new(url: &str) -> Self {
        Self {
            url: url.to_owned(),
            live: tokio::sync::Mutex::new(None),
        }
    }

    /// Connect and declare the topology (`startup`); idempotent.
    pub(crate) async fn startup(&self) -> Result<(), TaskQueueError> {
        let mut live = self.live.lock().await;
        if live.is_some() {
            return Ok(());
        }
        let connection: Connection =
            Connection::connect(&self.url, ConnectionProperties::default()).await?;
        let write: lapin::Channel = connection.create_channel().await?;
        write
            .confirm_select(ConfirmSelectOptions::default())
            .await?;
        declare(&write).await?;
        *live = Some(Live { connection, write });
        Ok(())
    }

    /// Publish `message` (`kick`).
    pub(crate) async fn kick(&self, message: &TaskiqMessage) -> Result<(), TaskQueueError> {
        if message.labels.contains_key("delay") {
            return Err(TaskQueueError::Send(
                "Delay requested but no delay queue or delayed-message-exchange is configured \
                 in the broker."
                    .to_owned(),
            ));
        }
        let channel: lapin::Channel = {
            let live = self.live.lock().await;
            live.as_ref()
                .map(|live| live.write.clone())
                .ok_or_else(|| TaskQueueError::runtime("Please run startup before kicking."))?
        };
        let mut headers: Map<String, Value> = Map::new();
        headers.insert("task_id".to_owned(), Value::String(message.task_id.clone()));
        headers.insert(
            "task_name".to_owned(),
            Value::String(message.task_name.clone()),
        );
        for (name, text) in message.label_texts() {
            headers.insert(name, Value::String(text));
        }
        let priority: u8 = message
            .labels
            .get("priority")
            .and_then(crate::tasks::labels::LabelValue::as_int)
            .and_then(|priority| u8::try_from(priority).ok())
            .unwrap_or(0);
        let properties: BasicProperties = BasicProperties::default()
            .with_headers(json_to_table(&headers))
            .with_delivery_mode(2)
            .with_priority(priority)
            .with_message_id(ShortString::from(uuid::Uuid::new_v4().simple().to_string()));
        channel
            .basic_publish(
                ShortString::from(AMQP_EXCHANGE),
                ShortString::from(AMQP_QUEUE),
                BasicPublishOptions::default(),
                &message.encode(),
                properties,
            )
            .await?
            .await?;
        Ok(())
    }

    /// Consume the task queue on a channel of its own (`listen`).
    pub(crate) async fn listen(&self) -> Result<Deliveries, TaskQueueError> {
        let read: lapin::Channel = {
            let live = self.live.lock().await;
            let live = live.as_ref().ok_or_else(|| {
                TaskQueueError::runtime("Call startup before starting listening.")
            })?;
            live.connection.create_channel().await?
        };
        read.basic_qos(AMQP_PREFETCH, BasicQosOptions::default())
            .await?;
        declare(&read).await?;
        let mut consumer: lapin::Consumer = read
            .basic_consume(
                ShortString::from(AMQP_QUEUE),
                ShortString::from(""),
                BasicConsumeOptions::default(),
                FieldTable::default(),
            )
            .await?;
        let (sender, receiver) = tokio::sync::mpsc::channel::<Delivery>(DELIVERY_BUFFER);
        tokio::spawn(async move {
            let _read: lapin::Channel = read;
            while let Some(Ok(delivery)) =
                poll_fn(|context| Pin::new(&mut consumer).poll_next(context)).await
            {
                let acker = delivery.acker;
                let item: Delivery = Delivery {
                    data: delivery.data,
                    ack: Some(Box::new(move || {
                        Box::pin(async move {
                            if let Err(error) = acker.ack(BasicAckOptions::default()).await {
                                tracing::error!("ack of a task message failed: {error}");
                            }
                        })
                    })),
                };
                if sender.send(item).await.is_err() {
                    break;
                }
            }
        });
        Ok(receiver)
    }

    /// Close the connection (`shutdown`).
    pub(crate) async fn shutdown(&self) {
        if let Some(live) = self.live.lock().await.take() {
            let _ = live.connection.close(200, ShortString::from("OK")).await;
        }
    }
}

async fn declare(channel: &lapin::Channel) -> Result<(), TaskQueueError> {
    channel
        .exchange_declare(
            ShortString::from(AMQP_EXCHANGE),
            ExchangeKind::Topic,
            ExchangeDeclareOptions {
                durable: true,
                ..ExchangeDeclareOptions::default()
            },
            FieldTable::default(),
        )
        .await?;
    let quorum = |extra: &[(&str, &str)]| -> FieldTable {
        let mut arguments: Map<String, Value> = Map::new();
        for (name, value) in extra {
            arguments.insert((*name).to_owned(), Value::String((*value).to_owned()));
        }
        arguments.insert(
            "x-queue-type".to_owned(),
            Value::String("quorum".to_owned()),
        );
        json_to_table(&arguments)
    };
    let durable: QueueDeclareOptions = QueueDeclareOptions {
        durable: true,
        ..QueueDeclareOptions::default()
    };
    channel
        .queue_declare(
            ShortString::from(AMQP_DEAD_LETTER_QUEUE),
            durable,
            quorum(&[]),
        )
        .await?;
    channel
        .queue_declare(
            ShortString::from(AMQP_QUEUE),
            durable,
            quorum(&[
                ("x-dead-letter-exchange", ""),
                ("x-dead-letter-routing-key", AMQP_DEAD_LETTER_QUEUE),
            ]),
        )
        .await?;
    channel
        .queue_bind(
            ShortString::from(AMQP_QUEUE),
            ShortString::from(AMQP_EXCHANGE),
            ShortString::from(AMQP_QUEUE),
            QueueBindOptions::default(),
            FieldTable::default(),
        )
        .await?;
    Ok(())
}
