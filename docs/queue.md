# Fila de mensagens (RabbitMQ)

A feature `queue` traz o broker de mensagens: `MessageBroker` publica e
consome eventos tipados sobre RabbitMQ, `QueueSpec` descreve a topologia
(dead-letter, TTL, fila quorum, binding em exchange), `retry_queues` monta a
fila de retentativa com atraso, e `dead_letter`, `deduplicate` e
`enable_tracing` cuidam da falha, da entrega duplicada e do trace. É o porte
do `tempest_fastapi_sdk.queue`.

```toml
[dependencies]
tempest-rust-sdk = { version = "0.0.0", features = ["queue"] }
```

A feature `queue` é o extra `[queue]` do Python. O `RedisDedupStore` pede
também `cache`, e o `traceparent` nas mensagens pede `otel`.

!!! tip "Um broker, dois SDKs"
    Mensagem publicada (corpo, headers, propriedades AMQP), fila, exchange,
    binding e dead-letter saem como o Python declara. Um serviço Rust e um
    FastAPI publicam e consomem os eventos um do outro no mesmo RabbitMQ. O
    teste de contrato roda os mesmos cenários nos dois SDKs contra um
    RabbitMQ de verdade e compara o que ficou no broker.

## Publicar

`MessageBroker::rabbitmq` recebe a URL e não conecta: `connect` abre a
conexão, declara a topologia e liga os consumidores. `publish` manda para a
fila com o nome do **canal** e espera a confirmação do broker.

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

O corpo segue o tipo do `Payload`, como o FastStream codifica:

| Você passa | Corpo | `content-type` |
| --- | --- | --- |
| `serde_json::Value`, `Payload::json(&modelo)` | JSON compacto, UTF-8 | `application/json` |
| `&str`, `String` | o texto | `text/plain` |
| `Vec<u8>`, `&[u8]` | os bytes | nenhum |

Toda mensagem leva `message_id` (UUID novo se você não passar),
`correlation_id`, `timestamp`, `priority` `0` e `delivery_mode` `1` (`2` com
`persist`). O `x-request-id` da requisição em curso entra nos headers; com a
feature `otel`, o span ativo vira `traceparent`.

- `PublishOptions::exchange` publica numa exchange, com o canal como routing
  key (a chave do binding, quando o canal é um `QueueSpec` ligado a uma
  exchange). Um `ExchangeSpec` é declarado na primeira publicação; um nome
  (`"amq.topic".into()`) vai direto.
- `expiration` é um `Duration`; viaja em milissegundos, como o Python manda.
- `is_connected()` diz se o `connect` rodou; `health_check()` olha o estado
  vivo da conexão.

## Consumir

`on` liga um handler a um canal. O tipo do argumento é a validação: o corpo
é decodificado como o FastStream decodifica (JSON pelo `content-type`, texto
ou bytes) e depois desserializado no tipo. Corpo que não cabe no tipo
falha o consumo sem chegar ao handler, como o Pydantic recusa.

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

Handler que devolve `Err` rejeita a mensagem sem recolocar na fila
(`AckPolicy::RejectOnError`, o padrão), então uma fila com dead-letter
exchange a recebe. `ConsumerOptions` muda o `prefetch` e a `AckPolicy`
(`AckFirst`, `Ack`, `RejectOnError`, `NackOnError`); numa fila com
dead-letter, política que nunca a usaria é recusada.

### Consumidor como tipo

Vários handlers que dividem estado ficam num tipo que implementa
`Consumer`; cada `subscribe` vira uma assinatura.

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

### Publicador tipado

`publisher_for::<M>` amarra um canal e um tipo: publicar outro tipo não
compila.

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

## Topologia

Um canal pode ser um nome (fila durável, classic) ou um `QueueSpec`.
`QueueSpec::consumer` é o caso comum de *fan-out*: uma fila por consumidor,
`<consumidor>.<canal>`, ligada à exchange do evento, com dead-letter
opcional para `<fila>.dlq`.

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

`QueueSpec::new` aceita `QueueSpecOptions` (`dead_letter`, `message_ttl_ms`,
`max_priority`, `max_length`, `queue_type`, `binding`) e recusa o que o
RabbitMQ recusaria: valor não positivo, ou prioridade em fila quorum.

No `connect`, cada consumidor declara a exchange do binding, a fila com os
argumentos e o binding; depois o broker declara as dead-letter exchanges e
liga cada `.dlq`. `declare_topology()` refaz a segunda parte e devolve as
exchanges declaradas. Com `RabbitOptions { declare_topology: false, .. }`
ela fica a cargo da infraestrutura.

## Retentativa com atraso

O RabbitMQ não tem atraso por mensagem. `retry_queues` monta o par de filas
que faz isso: a fila principal manda a rejeitada para `<canal>.retry`, cujo
TTL a devolve à principal depois de `delay_ms`; `<canal>.dead` é o fim da
linha.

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

`delivery_attempt` lê a tentativa do header `x-death` (as rejeições, não as
expirações). Quando ela chega a `max_attempts`, o `dead_letter` chama o
*sink* **uma vez** e move a mensagem para `<canal>.dead`.

!!! warning "Aqui o Rust difere do Python"
    No Python 0.385.0 a mensagem que esgota o orçamento continua girando
    entre a principal e a retry para sempre, e o *sink* roda a cada volta a
    partir da última tentativa: nada a publica na `dead_exchange`. O Rust
    faz o que a documentação do Python promete (D11).

`replay_dead_letters` devolve o que está numa fila de dead-letter para a
origem, sem o histórico `x-death` (orçamento novo), até `limit` mensagens:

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

A origem também pode ser um `QueueSpec` com fila de dead-letter ou um
`RetryTopology`; nesses casos o destino já é conhecido e `into` fica `None`.

## Entrega duplicada e trace

A entrega é *at-least-once*. `deduplicate` roda cada `message_id` uma vez:
o id é marcado `in_flight` antes do handler, `done` depois, e apagado se o
handler falha, para a retentativa rodar. `MemoryDedupStore` serve um
processo; `RedisDedupStore` (feature `cache`) divide o estado entre
réplicas, inclusive as Python, com as mesmas chaves
(`tempest:dedup:<id>`) e TTLs.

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

`enable_tracing` restaura o `x-request-id` do publicador durante o
consumo e, com `otel`, roda o handler num span `"<canal> process"`
**ligado** (link) ao trace que publicou.

## Diferente do Python

| Onde | Python | Rust |
| --- | --- | --- |
| Transporte | RabbitMQ, Redis, Kafka e NATS pelo FastStream. | Só RabbitMQ, sobre o `lapin` (D42). |
| `app_id` | `faststream-0.7.5`. | `tempest-rust-sdk-<versão>` (`APP_ID`). |
| Orçamento de retentativa esgotado | A mensagem gira para sempre e o *sink* roda a cada volta. | O *sink* roda uma vez e a mensagem vai para `<canal>.dead`. |
| `DeadLetter.kwargs["body"]` | `bytes`. | Texto quando o corpo é UTF-8; senão lista de bytes. |
| `AckPolicy.MANUAL` | Existe. | Não portado; a mensagem de recusa não o sugere. |
| `register` sem assinatura | `declares no @subscribe method and no channel`. | `declares no subscription; return at least one from Consumer::subscriptions.` |
| `declare_retry_topology` antes do `connect` | Erro do FastStream. | `QueueError::Runtime`. |
| `schema` do `Publisher` | Conferido em tempo de execução. | O parâmetro de tipo: outro tipo não compila. |
| `Consumer` | Construtor com canal ou métodos `@subscribe`. | Um trait, `subscriptions()`. |
| `health_check(timeout=)` | Tem timeout. | Sem timeout: lê o estado da conexão. |
| `amqps://` | Suportado. | Ainda não: o `lapin` entra sem TLS (D42). |
| `publisher()`, `lifespan`, `broker_dependency`, `AsyncQueueManager` | Existem. | Não portados: `publish`/`publisher_for`, e `connect`/`disconnect` no ciclo de vida do serviço. |
| `enable_metrics` / `QueueMetrics` | Prometheus. | Entra com as métricas (0.5). |

## Recapitulando

- `MessageBroker::rabbitmq(url, ...)`, `on`/`register` antes do `connect`,
  `publish` ou `publisher_for` depois.
- `QueueSpec` descreve a fila; `QueueSpec::consumer` é o *fan-out* com
  dead-letter.
- `retry_queues` + `dead_letter` + `declare_retry_topology` fazem a
  retentativa com atraso; `replay_dead_letters` devolve o que morreu.
- `deduplicate` e `enable_tracing` cuidam da entrega duplicada e do trace.
