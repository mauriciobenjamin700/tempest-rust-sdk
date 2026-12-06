# Message queue (RabbitMQ)

The `queue` feature brings the message broker: `MessageBroker` publishes and
consumes typed events over RabbitMQ, `QueueSpec` describes the topology
(dead-letter, TTL, quorum queue, exchange binding), `retry_queues` builds the
delayed-retry queues, and `dead_letter`, `deduplicate` and `enable_tracing`
handle failure, duplicate delivery and tracing. It is the port of
`tempest_fastapi_sdk.queue`.

```toml
[dependencies]
tempest-rust-sdk = { version = "0.0.0", features = ["queue"] }
```

The `queue` feature is Python's `[queue]` extra. `RedisDedupStore` also
needs `cache`, and the `traceparent` in messages needs `otel`.

!!! tip "One broker, two SDKs"
    Published messages (body, headers, AMQP properties), queues, exchanges,
    bindings and dead-letters come out as Python declares them. A Rust
    service and a FastAPI one publish and consume each other's events on the
    same RabbitMQ. The contract test runs the same scenarios in both SDKs
    against a real RabbitMQ and compares what the broker holds.

## Publishing

`MessageBroker::rabbitmq` takes the URL and does not connect: `connect`
opens the connection, declares the topology and starts the consumers.
`publish` sends to the queue named by the **channel** and awaits the
broker's confirmation.

```rust
use tempest_rust_sdk::queue::{MessageBroker, PublishOptions, RabbitOptions};

# async fn run() -> Result<(), tempest_rust_sdk::queue::QueueError> {
let mq: MessageBroker = MessageBroker::rabbitmq(
    "amqp://guest:guest@127.0.0.1:5672/%2f",
    RabbitOptions::default(),
);
mq.connect().await?;

mq.publish("orders.paid", "o-1", PublishOptions::default()).await?;
mq.publish(
    "orders.paid",
    serde_json::json!({"order_id": "o-1", "total": 99.9}),
    PublishOptions {
        message_id: Some("o-1".to_owned()),
        persist: Some(true),
        ..PublishOptions::default()
    },
)
.await?;

mq.disconnect().await;
# Ok(())
# }
```

The body follows the `Payload` variant, as FastStream encodes it:

| You pass | Body | `content-type` |
| --- | --- | --- |
| `serde_json::Value`, `Payload::json(&modelo)` | compact JSON, UTF-8 | `application/json` |
| `&str`, `String` | the text | `text/plain` |
| `Vec<u8>`, `&[u8]` | the bytes | none |

Every message carries a `message_id` (a fresh UUID unless you pass one),
`correlation_id`, `timestamp`, `priority` `0` and `delivery_mode` `1` (`2`
with `persist`). The running request's `x-request-id` goes in the headers;
with the `otel` feature, the active span becomes `traceparent`.

- `PublishOptions::exchange` publishes to an exchange, with the channel as
  routing key (the binding's key when the channel is a `QueueSpec` bound to
  an exchange). An `ExchangeSpec` is declared on the first publish; a name
  (`"amq.topic".into()`) goes through as is.
- `expiration` is a `Duration`; it travels in milliseconds, as Python sends
  it.
- `is_connected()` says whether `connect` ran; `health_check()` reads the
  live connection state.

## Consuming

`on` binds a handler to a channel. The argument type is the validation: the
body is decoded as FastStream decodes it (JSON by `content-type`, text or
bytes) and then deserialized into the type. A body that does not fit fails
the consume without reaching the handler, as Pydantic refuses it.

```rust
use serde::Deserialize;
use tempest_rust_sdk::queue::{ConsumerOptions, MessageBroker, RabbitOptions};

#[derive(Deserialize)]
struct OrderPaid {
    order_id: String,
}

# fn run() -> Result<(), tempest_rust_sdk::queue::QueueError> {
let mq: MessageBroker = MessageBroker::rabbitmq(
    "amqp://guest:guest@127.0.0.1:5672/%2f",
    RabbitOptions::default(),
);
mq.on("orders.paid", ConsumerOptions::default(), |event: OrderPaid| async move {
    println!("paid {}", event.order_id);
    Ok(())
})?;
# Ok(())
# }
```

A handler returning `Err` rejects the message without requeueing it
(`AckPolicy::RejectOnError`, the default), so a queue with a dead-letter
exchange receives it. `ConsumerOptions` sets the `prefetch` and the
`AckPolicy` (`AckFirst`, `Ack`, `RejectOnError`, `NackOnError`); on a queue
with a dead-letter exchange, a policy that would never use it is refused.

### A consumer type

Handlers that share state live in a type implementing `Consumer`; each
`subscribe` is one subscription.

```rust
use std::sync::Arc;

use tempest_rust_sdk::queue::{
    Consumer, ConsumerOptions, MessageBroker, RabbitOptions, Subscription, subscribe,
};

struct Billing;

impl Consumer for Billing {
    fn subscriptions(self: Arc<Self>) -> Vec<Subscription> {
        vec![subscribe("orders.paid", ConsumerOptions::default(), |order_id: String| async move {
            println!("bill {order_id}");
            Ok(())
        })]
    }
}

# fn run() -> Result<(), tempest_rust_sdk::queue::QueueError> {
let mq: MessageBroker = MessageBroker::rabbitmq(
    "amqp://guest:guest@127.0.0.1:5672/%2f",
    RabbitOptions::default(),
);
mq.register(Arc::new(Billing))?;
# Ok(())
# }
```

### Typed publisher

`publisher_for::<M>` binds a channel and a type: publishing another type
does not compile.

```rust
use serde::Serialize;
use tempest_rust_sdk::queue::{MessageBroker, PublishOptions, Publisher, RabbitOptions};

#[derive(Serialize)]
struct OrderPaid {
    order_id: String,
}

# async fn run() -> Result<(), tempest_rust_sdk::queue::QueueError> {
let mq: MessageBroker = MessageBroker::rabbitmq(
    "amqp://guest:guest@127.0.0.1:5672/%2f",
    RabbitOptions::default(),
);
mq.connect().await?;
let paid: Publisher<OrderPaid> = mq.publisher_for("orders.paid", PublishOptions::default())?;
paid.publish(&OrderPaid { order_id: "o-1".to_owned() }, PublishOptions::default())
    .await?;
# Ok(())
# }
```

## Topology

A channel is a name (a durable classic queue) or a `QueueSpec`.
`QueueSpec::consumer` is the common fan-out case: one queue per consumer,
`<consumer>.<channel>`, bound to the event's exchange, with an optional
dead-letter into `<queue>.dlq`.

```rust
use tempest_rust_sdk::queue::{
    ExchangeSpec, QueueSpec, QueueTypeEnum, rabbit_arguments,
};

let spec: QueueSpec = QueueSpec::consumer(
    "gamification",
    "task.completed",
    ExchangeSpec::new("events"),
    Some("dlx"),
    QueueTypeEnum::Classic,
);
assert_eq!(spec.name(), "gamification.task.completed");
assert_eq!(
    serde_json::Value::Object(rabbit_arguments(&spec)),
    serde_json::json!({
        "x-queue-type": "classic",
        "x-dead-letter-exchange": "dlx",
        "x-dead-letter-routing-key": "gamification.task.completed",
    })
);
```

`QueueSpec::new` takes `QueueSpecOptions` (`dead_letter`, `message_ttl_ms`,
`max_priority`, `max_length`, `queue_type`, `binding`) and refuses what
RabbitMQ would: a non-positive value, or priorities on a quorum queue.

On `connect`, each consumer declares its binding's exchange, its queue with
the arguments and the binding; then the broker declares the dead-letter
exchanges and binds each `.dlq`. `declare_topology()` runs the second part
again and returns the exchanges declared. With
`RabbitOptions { declare_topology: false, .. }` it is left to the
infrastructure.

## Delayed retry

RabbitMQ has no per-message delay. `retry_queues` builds the pair of queues
that gives one: the main queue sends a rejected message to
`<channel>.retry`, whose TTL returns it to the main queue `delay_ms` later;
`<channel>.dead` is the end of the line.

```rust
use tempest_rust_sdk::queue::{
    ConsumerOptions, ConsumerRetryPolicy, DeadLetter, MessageBroker, RabbitOptions,
    RetryQueuesOptions, RetryTopology, QueueTypeEnum, retry_queues,
};

# async fn run() -> Result<(), tempest_rust_sdk::queue::QueueError> {
let topology: RetryTopology = retry_queues(
    "orders",
    Some(ConsumerRetryPolicy::new(3, 30_000)?),
    RetryQueuesOptions {
        retry_exchange: "orders.rx".to_owned(),
        main_exchange: "orders.mx".to_owned(),
        dead_exchange: "orders.dx".to_owned(),
        queue_type: QueueTypeEnum::Classic,
    },
);
let mq: MessageBroker = MessageBroker::rabbitmq(
    "amqp://guest:guest@127.0.0.1:5672/%2f",
    RabbitOptions::default(),
);
mq.dead_letter(
    |letter: DeadLetter| async move {
        eprintln!("{} gave up after {} retries", letter.task_id, letter.retries);
        Ok(())
    },
    Some(3),
);
mq.on(topology.main.clone(), ConsumerOptions::default(), |order_id: String| async move {
    Err(format!("cannot handle {order_id}").into())
})?;
mq.connect().await?;
mq.declare_retry_topology(&topology).await?;
# Ok(())
# }
```

`delivery_attempt` reads the attempt from the `x-death` header (the
rejections, not the expirations). When it reaches `max_attempts`,
`dead_letter` calls the sink **once** and moves the message into
`<channel>.dead`.

!!! warning "Rust differs from Python here"
    In Python 0.385.0 a message whose budget is spent keeps cycling between
    the main and the retry queue forever, and the sink runs on every round
    from the last attempt on: nothing publishes it to the `dead_exchange`.
    Rust does what Python's documentation promises (D11).

`replay_dead_letters` moves what sits in a dead-letter queue back to its
origin, without the `x-death` history (a fresh budget), up to `limit`
messages:

```rust
use tempest_rust_sdk::queue::{MessageBroker, RabbitOptions, ReplayOptions};

# async fn run() -> Result<(), tempest_rust_sdk::queue::QueueError> {
let mq: MessageBroker = MessageBroker::rabbitmq(
    "amqp://guest:guest@127.0.0.1:5672/%2f",
    RabbitOptions::default(),
);
mq.connect().await?;
let moved: u64 = mq
    .replay_dead_letters(
        "orders.dlq",
        ReplayOptions {
            into: Some("orders".to_owned()),
            limit: 100,
        },
    )
    .await?;
# let _ = moved;
# Ok(())
# }
```

The source can also be a `QueueSpec` naming a dead-letter queue or a
`RetryTopology`; the destination is then known and `into` stays `None`.

## Duplicate delivery and tracing

Delivery is at-least-once. `deduplicate` runs each `message_id` once: the
id is marked `in_flight` before the handler, `done` after it, and deleted
when the handler fails, so the retry runs. `MemoryDedupStore` serves one
process; `RedisDedupStore` (`cache` feature) shares the state across
replicas, Python ones included, with the same keys (`tempest:dedup:<id>`)
and TTLs.

```rust
use std::sync::Arc;

use tempest_rust_sdk::cache::AsyncRedisManager;
use tempest_rust_sdk::queue::{MessageBroker, RabbitOptions, RedisDedupStore};

# async fn run() {
let redis: AsyncRedisManager = AsyncRedisManager::new("redis://127.0.0.1:6379/0");
redis.connect().await.unwrap();
let mq: MessageBroker = MessageBroker::rabbitmq(
    "amqp://guest:guest@127.0.0.1:5672/%2f",
    RabbitOptions::default(),
);
mq.deduplicate(
    Arc::new(RedisDedupStore::new(
        redis.client_proxy(),
        RedisDedupStore::DEFAULT_PREFIX,
    )),
    None,
);
mq.enable_tracing();
# }
```

`enable_tracing` restores the publisher's `x-request-id` while consuming
and, with `otel`, runs the handler in a `"<channel> process"` span
**linked** to the publishing trace.

## Different from Python

| Where | Python | Rust |
| --- | --- | --- |
| Transport | RabbitMQ, Redis, Kafka and NATS through FastStream. | RabbitMQ only, over `lapin` (D42). |
| `app_id` | `faststream-0.7.5`. | `tempest-rust-sdk-<version>` (`APP_ID`). |
| Retry budget spent | The message cycles forever and the sink runs on every round. | The sink runs once and the message goes to `<channel>.dead`. |
| `DeadLetter.kwargs["body"]` | `bytes`. | Text when the body is UTF-8; otherwise a list of bytes. |
| `AckPolicy.MANUAL` | Exists. | Not ported; the refusal message does not suggest it. |
| `register` with no subscription | `declares no @subscribe method and no channel`. | `declares no subscription; return at least one from Consumer::subscriptions.` |
| `declare_retry_topology` before `connect` | FastStream's error. | `QueueError::Runtime`. |
| `schema` do `Publisher` | Checked at run time. | The type parameter: another type does not compile. |
| `Consumer` | A constructor with a channel, or `@subscribe` methods. | One trait, `subscriptions()`. |
| `health_check(timeout=)` | Has a timeout. | No timeout: reads the connection state. |
| `amqps://` | Supported. | Not yet: `lapin` is built without TLS (D42). |
| `publisher()`, `lifespan`, `broker_dependency`, `AsyncQueueManager` | Exist. | Not ported: `publish`/`publisher_for`, and `connect`/`disconnect` in the service lifecycle. |
| `enable_metrics` / `QueueMetrics` | Prometheus. | Comes with the metrics (0.5). |

## Recap

- `MessageBroker::rabbitmq(url, ...)`, `on`/`register` before `connect`,
  `publish` or `publisher_for` after it.
- `QueueSpec` describes a queue; `QueueSpec::consumer` is the fan-out with
  a dead-letter.
- `retry_queues` + `dead_letter` + `declare_retry_topology` give the
  delayed retry; `replay_dead_letters` brings back what died.
- `deduplicate` and `enable_tracing` handle duplicate delivery and tracing.
