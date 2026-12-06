# Auditoria, outbox e event sourcing

Três formas de guardar **o que aconteceu**, todas sobre a camada de
[banco de dados](db.md) e na feature `db` (com o driver, `sqlite` ou
`postgres`), como no Python, onde nenhuma delas é extra:

- **auditoria**: a linha muda e uma entrada diz quem mudou o quê, na mesma
  transação (`tempest_fastapi_sdk.db.audit`);
- **outbox**: a linha e o evento a publicar entram juntos, e um relay
  publica depois (`tempest_fastapi_sdk.db.outbox`);
- **event sourcing**: o evento **é** o dado; o estado sai da soma dos
  eventos (`tempest_fastapi_sdk.eventsourcing`).

As linhas gravadas são as do Python: mesmas tabelas, mesmas colunas, mesmos
valores. Um serviço Rust lê a trilha de auditoria, o outbox e o log de
eventos que um serviço Python escreveu, e vice-versa.

## Auditoria

Uma tabela de auditoria é um model com `audit_log`. O `#[model]` acrescenta
as colunas do `BaseAuditLogModel` (`entity`, `entity_id`, `action`, `actor`,
`changes`, `context`); `audit_request` acrescenta as do `AuditRequestMixin`
(`event`, `ip`, `user_agent`). No model auditado, `audit_redact` lista as
colunas que a entrada registra como alteradas, mas nunca pelo valor, como o
`__audit_redact__` do Python; `hashed_password` entra sempre.

```rust
mod thing {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "ThingModel", audit_redact = ["secret"])]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "thing")]
    pub struct Model {
        pub name: String,
        pub secret: Option<String>,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

mod audit {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "AuditLogModel", audit_log, audit_request)]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "audit_log")]
    pub struct Model {}

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

use sea_orm::{ConnectionTrait, DbBackend, EntityTrait, IntoActiveModel, Schema, Set};
use serde_json::json;
use tempest_rust_sdk::db::{AsyncDatabaseManager, AuditEntryOptions, BaseRepository, DatabaseOptions};

# #[tokio::main(flavor = "current_thread")]
# async fn main() -> Result<(), tempest_rust_sdk::AppError> {
# let manager = AsyncDatabaseManager::new("sqlite::memory:", DatabaseOptions::default());
# manager.connect().await.unwrap();
# let db = manager.connection().unwrap();
# let schema = Schema::new(DbBackend::Sqlite);
# db.execute(&schema.create_table_from_entity(thing::Entity)).await.unwrap();
# db.execute(&schema.create_table_from_entity(audit::Entity)).await.unwrap();
let things = BaseRepository::<thing::Entity>::new(&db);
let created = things
    .add_audited::<audit::Entity>(
        thing::ActiveModel {
            name: Set("café".to_owned()),
            secret: Set(Some("s1".to_owned())),
            ..Default::default()
        },
        AuditEntryOptions { actor: Some("alice".to_owned()), ..Default::default() },
    )
    .await?;

let before = BaseRepository::<thing::Entity>::snapshot(&created);
let mut changed = created.into_active_model();
changed.secret = Set(Some("s2".to_owned()));
things.update_audited::<audit::Entity>(changed, &before, AuditEntryOptions::default()).await?;

let entries = audit::Entity::find().all(&db).await.unwrap();
assert_eq!(entries.len(), 2);
assert_eq!(entries[0].actor.as_deref(), Some("alice"));
assert_eq!(entries[1].changes, json!({"secret": {"before": "[redacted]", "after": "[redacted]"}}));
# Ok(())
# }
```

O segredo mudou e a entrada diz isso, sem o valor. A linha e a entrada
entram na mesma transação: se a entrada é recusada, nada é gravado.

A tabela de auditoria é um **parâmetro de tipo** (`add_audited::<A>`), o
`audit_model=` do construtor Python: não existe repositório que peça trilha
sem dizer em qual tabela.

| Python | Rust |
| --- | --- |
| `add_audited(model, actor=...)` | `add_audited::<A>(model, AuditEntryOptions)` |
| `update_audited(model, before, ...)` | `update_audited::<A>(active_model, &before, ...)` |
| `delete_audited(model, ...)` | `delete_audited::<A>(&model, ...)` |
| `record_event(name, subject=..., changes=...)` | `record_event::<A>(name, subject, changes, ...)` |
| `BaseAuditLogModel.new_entry(...)` / `for_event(...)` | `A::new_entry(...)` / `A::for_event(...)` |
| `AuditRequestContext.from_request(request)` | `AuditRequestContext::from_request(headers, extensions, trusted_ip_header)` (feature `api`) |

`AuditEntryOptions` leva o resto: `actor`, `context`, `event`, `ip`,
`user_agent`, `request_context`, `actor_id` e `columns` (uma coluna que você
declarou na tabela de auditoria, como um `subject_id`). As recusas do Python
continuam: coluna que a tabela não tem, coluna reservada em `columns`,
`request_context` junto com `ip`, `event` acima de 128 caracteres e `ip`
acima de 64. `user_agent` acima de 512 é cortado. A recusa é um
`AuditEntryError` com a mensagem do Python, que vira `500`.

## Outbox transacional

Publicar no broker depois do `commit` perde o evento quando o processo cai
no meio. O outbox grava o evento numa tabela, na mesma transação da linha,
e um relay publica depois:

```rust
# mod thing {
#     use sea_orm::entity::prelude::*;
#     #[tempest_rust_sdk::db::model(name = "ThingModel")]
#     #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#     #[sea_orm(table_name = "thing")]
#     pub struct Model { pub name: String }
#     #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
#     pub enum Relation {}
# }
mod outbox {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "OutboxModel", outbox)]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "outbox")]
    pub struct Model {}

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

use std::sync::Arc;

use sea_orm::{ConnectionTrait, DbBackend, Schema, Set};
use serde_json::json;
use tempest_rust_sdk::db::{
    AsyncDatabaseManager, BaseOutboxModel, BaseRepository, DatabaseOptions, NewEventOptions,
    OutboxPublish, OutboxRelay, OutboxRelayOptions,
};

# #[tokio::main(flavor = "current_thread")]
# async fn main() -> Result<(), tempest_rust_sdk::AppError> {
# let manager = AsyncDatabaseManager::new("sqlite::memory:", DatabaseOptions::default());
# manager.connect().await.unwrap();
# let db = manager.connection().unwrap();
# let schema = Schema::new(DbBackend::Sqlite);
# db.execute(&schema.create_table_from_entity(thing::Entity)).await.unwrap();
# db.execute(&schema.create_table_from_entity(outbox::Entity)).await.unwrap();
let event = outbox::Entity::new_event("things.created", json!({"name": "café"}), NewEventOptions::default());
BaseRepository::<thing::Entity>::new(&db)
    .save_with_outbox::<outbox::Entity>(
        thing::ActiveModel { name: Set("café".to_owned()), ..Default::default() },
        event,
    )
    .await?;

let publish: OutboxPublish<outbox::Model> = Arc::new(|event: outbox::Model| {
    Box::pin(async move {
        println!("{} {}", event.topic, event.payload);
        Ok(())
    })
});
let relay = OutboxRelay::<outbox::Entity>::new(db.clone(), publish, OutboxRelayOptions::default());
assert_eq!(relay.drain_once().await?, 1);
assert_eq!(relay.drain_once().await?, 0);
# Ok(())
# }
```

`drain_once` pega até `batch_size` linhas `pending` vencidas, a mais antiga
primeiro, publica cada uma e marca `sent`. Uma falha (`Err` do `publish`)
soma uma tentativa, guarda o erro em `last_error` e reagenda com espera
exponencial (`backoff_base_seconds * 2^(tentativas - 1)`), até `failed`
quando acaba o `max_attempts`. No PostgreSQL o lote é travado com
`FOR UPDATE SKIP LOCKED`, então vários relays rodam lado a lado. `run`
repete o `drain_once` até o `stop_event` de `RunOptions`.

A entrega é **pelo menos uma vez**: um relay que cai depois de publicar e
antes do `commit` publica de novo. O consumidor deduplica pelo `id` do
evento.

## Event sourcing

O evento é um tipo `serde` com um nome fixo, o `event_type` do Python. O
registry diz quais tipos o serviço conhece; o `SqlEventStore` grava em duas
tabelas, o log (`event_log`) e uma linha por stream (`event_stream`), cuja
versão é a checagem de concorrência:

```rust
mod tables {
    pub mod events {
        use sea_orm::entity::prelude::*;

        #[tempest_rust_sdk::db::model(name = "EventModel", event_log)]
        #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
        #[sea_orm(table_name = "events")]
        pub struct Model {}

        #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
        pub enum Relation {}
    }

    pub mod streams {
        use sea_orm::entity::prelude::*;

        #[tempest_rust_sdk::db::model(name = "EventStreamModel", event_stream)]
        #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
        #[sea_orm(table_name = "event_streams")]
        pub struct Model {}

        #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
        pub enum Relation {}
    }
}

use sea_orm::{ConnectionTrait, DbBackend, Schema};
use serde::{Deserialize, Serialize};
use tempest_rust_sdk::db::{AsyncDatabaseManager, DatabaseOptions};
use tempest_rust_sdk::eventsourcing::{
    DomainEvent, EventRegistry, EventStore, EventStoreError, ExpectedVersion, ReadStreamOptions,
    SqlEventStore, StreamStateEnum, event_unique_index,
};

#[derive(Debug, Serialize, Deserialize)]
struct OrderPlaced {
    order_id: String,
    total_cents: i64,
}

impl DomainEvent for OrderPlaced {
    const EVENT_TYPE: &'static str = "order.placed";
}

# #[tokio::main(flavor = "current_thread")]
# async fn main() -> Result<(), EventStoreError> {
# let manager = AsyncDatabaseManager::new("sqlite::memory:", DatabaseOptions::default());
# manager.connect().await.unwrap();
# let db = manager.connection().unwrap();
# let schema = Schema::new(DbBackend::Sqlite);
# db.execute(&schema.create_table_from_entity(tables::events::Entity)).await?;
# db.execute(&schema.create_table_from_entity(tables::streams::Entity)).await?;
db.execute(&event_unique_index::<tables::events::Entity>()).await?;
let registry = EventRegistry::new().register::<OrderPlaced>()?;
let store = SqlEventStore::<tables::events::Entity, tables::streams::Entity>::new(&db, registry);

let placed = OrderPlaced { order_id: "1".to_owned(), total_cents: 990 };
let appended = store.append("order-1", &[&placed], StreamStateEnum::NoStream.into(), None).await?;
assert_eq!(appended.version, 0);

let again = store.append("order-1", &[&placed], StreamStateEnum::NoStream.into(), None).await;
assert!(matches!(again, Err(EventStoreError::WrongExpectedVersion(_))));

let events = store.read_stream("order-1", ReadStreamOptions::default()).await?;
let first = events[0].event.downcast_ref::<OrderPlaced>().unwrap();
assert_eq!(first.total_cents, 990);
assert_eq!(store.stream_version("order-1").await?, Some(0));
# let _ = ExpectedVersion::Exact(0);
# Ok(())
# }
```

`event_unique_index` cria o `UNIQUE (stream_id, version)` do Python, que o
SeaORM não declara numa coluna só.

A versão esperada é `ExpectedVersion::Exact(n)` ou um `StreamStateEnum`:
`NoStream` (criar), `Exists` (qualquer versão de um stream que existe) e
`Any` (sem checagem). O conflito é o `WrongExpectedVersionException`,
`409 EVENTSOURCING_WRONG_EXPECTED_VERSION`, com a mensagem e os `details`
do Python.

O que mais o store faz, com os nomes do Python:

- `with_snapshots::<S>()` liga os snapshots (`event_snapshot`):
  `save_snapshot` guarda só o mais novo por stream, `load_snapshot` lê;
- `with_outbox::<O>()` grava, na mesma transação do append, uma linha de
  outbox por evento, com `RecordedEvent::to_payload()`: o evento está no
  broker se e só se está no store;
- `read_all` lê o log inteiro em ordem de posição, só os tipos registrados,
  e `subscribe_all` acompanha o que chega;
- `with_session(&transaction)` grava dentro da sua transação, para o
  append e a atualização de um read model confirmarem juntos.

No PostgreSQL cada append pega um advisory lock de transação com a mesma
chave do Python (`crc32` de `tempest_fastapi_sdk.eventsourcing:<tabela>`):
um writer Python e um Rust no mesmo banco se respeitam.

### Agregados e projeções

`Aggregate` é o estado que se reconstrói dos eventos: você implementa
`apply`, e o `AggregateRepository` carrega (snapshot, depois o resto do
stream) e salva (append dos eventos pendentes com a versão carregada como
esperada). `snapshot_every` grava um snapshot a cada tantos eventos.

```rust
use std::num::NonZeroU64;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use tempest_rust_sdk::eventsourcing::{
    Aggregate, AggregateRepositoryOptions, AggregateState, AnyDomainEvent, DomainEvent,
    EventStoreError,
};

#[derive(Debug, Serialize, Deserialize)]
struct Deposited {
    cents: i64,
}

impl DomainEvent for Deposited {
    const EVENT_TYPE: &'static str = "account.deposited";
}

struct Account {
    state: AggregateState,
    balance: i64,
}

impl Aggregate for Account {
    fn state(&self) -> &AggregateState {
        &self.state
    }

    fn state_mut(&mut self) -> &mut AggregateState {
        &mut self.state
    }

    fn apply(&mut self, event: &dyn AnyDomainEvent) {
        if let Some(deposit) = event.downcast_ref::<Deposited>() {
            self.balance += deposit.cents;
        }
    }

    fn snapshot(&self) -> Option<Map<String, Value>> {
        serde_json::json!({"balance": self.balance}).as_object().cloned()
    }

    fn restore(&mut self, state: &Map<String, Value>) -> Result<(), EventStoreError> {
        self.balance = state["balance"].as_i64().unwrap_or_default();
        Ok(())
    }
}

let mut account = Account { state: AggregateState::new("42"), balance: 0 };
account.record(Deposited { cents: 500 });
assert_eq!(account.balance, 500);
assert_eq!(account.pending_events().len(), 1);

let factory = Arc::new(|id: &str| Account { state: AggregateState::new(id), balance: 0 });
let options = AggregateRepositoryOptions {
    stream_prefix: "account-".to_owned(),
    snapshot_every: NonZeroU64::new(100),
};
# let _ = (factory, options);
```

Com um store, `AggregateRepository::new(&store, factory, options)` dá o
`load("42")` (stream `account-42`) e o `save(&mut account, None)`.

O `ProjectionRunner` lê o `$all` a partir do checkpoint e chama o handler
evento a evento; o checkpoint fica num `SqlCheckpointStore`
(`projection_checkpoint`) ou no `InMemoryCheckpointStore`. Quando o handler
falha, o checkpoint para no último evento que terminou, e o que falhou é o
primeiro da próxima rodada. A entrega é **pelo menos uma vez**: o handler
grava por `event_id` ou pela versão.

## O que ficou de fora

- **KurrentDB** (`eventsourcing/kurrentdb.py`, extra `kurrentdb` do
  Python): o cliente oficial em Rust existe, mas fala gRPC com o servidor e
  não há contrato a provar sem ele (D39).

## Diferente do Python

- As colunas JSON guardam o texto compacto UTF-8 do `serde_json`
  (`{"name":"é"}`); o Python guarda o do `json.dumps`
  (`{"name": "é"}`). O **valor** é o mesmo, e é ele que os dois leem.
- O diff de um `update` segue a ordem do snapshot anterior, depois as
  chaves novas. O Python itera um `set`, e a ordem muda a cada processo.
- `EVENT_TYPE` é obrigatório; o Python cai no nome da classe quando falta.
- Coluna de `audit_redact` que o model não tem é erro de compilação; no
  Python é `ValueError` na primeira entrada.
- `batch_size` e `snapshot_every` são `NonZeroU64`: zero não compila.
- Registrar um segundo tipo no mesmo nome nomeia o tipo Rust inteiro
  (`app::events::OrderPlaced`), não só a classe.

## Recapitulando

- `audit_log` / `audit_request` / `outbox` / `event_log` / `event_stream` /
  `event_snapshot` / `projection_checkpoint` no `#[model]` dão as tabelas
  do Python.
- `add_audited`, `update_audited`, `delete_audited`, `record_event`: linha
  e entrada na mesma transação.
- `save_with_outbox` e `OutboxRelay`: publicar sem perder evento.
- `SqlEventStore`, `AggregateRepository`, `ProjectionRunner`: event
  sourcing com as mesmas linhas, os mesmos erros e a mesma chave de lock
  do Python.
