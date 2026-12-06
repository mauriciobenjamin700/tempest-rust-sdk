# Audit, outbox and event sourcing

Three ways of keeping **what happened**, all on top of the
[database](db.md) layer and in the `db` feature (with the driver, `sqlite` or
`postgres`), as in Python, where none of them is an extra:

- **audit**: the row changes and an entry says who changed what, in the
  same transaction (`tempest_fastapi_sdk.db.audit`);
- **outbox**: the row and the event to publish go in together, and a relay
  publishes later (`tempest_fastapi_sdk.db.outbox`);
- **event sourcing**: the event **is** the data; the state is the fold of
  the events (`tempest_fastapi_sdk.eventsourcing`).

The rows written are the Python ones: same tables, same columns, same
values. A Rust service reads the audit trail, the outbox and the event log
a Python service wrote, and the other way around.

## Audit

An audit table is a model with `audit_log`. `#[model]` adds the
`BaseAuditLogModel` columns (`entity`, `entity_id`, `action`, `actor`,
`changes`, `context`); `audit_request` adds the `AuditRequestMixin` ones
(`event`, `ip`, `user_agent`). On the audited model, `audit_redact` lists
the columns an entry records as changed but never by value, as Python's
`__audit_redact__`; `hashed_password` is always in.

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

The secret changed and the entry says so, without the value. The row and
the entry go in the same transaction: when the entry is refused, nothing is
written.

The audit table is a **type parameter** (`add_audited::<A>`), the
`audit_model=` of the Python constructor: no repository asks for a trail
without naming the table.

| Python | Rust |
| --- | --- |
| `add_audited(model, actor=...)` | `add_audited::<A>(model, AuditEntryOptions)` |
| `update_audited(model, before, ...)` | `update_audited::<A>(active_model, &before, ...)` |
| `delete_audited(model, ...)` | `delete_audited::<A>(&model, ...)` |
| `record_event(name, subject=..., changes=...)` | `record_event::<A>(name, subject, changes, ...)` |
| `BaseAuditLogModel.new_entry(...)` / `for_event(...)` | `A::new_entry(...)` / `A::for_event(...)` |
| `AuditRequestContext.from_request(request)` | `AuditRequestContext::from_request(headers, extensions, trusted_ip_header)` (`api` feature) |

`AuditEntryOptions` carries the rest: `actor`, `context`, `event`, `ip`,
`user_agent`, `request_context`, `actor_id` and `columns` (a column you
declared on the audit table, such as a `subject_id`). The Python refusals
stay: a column the table lacks, a reserved column in `columns`,
`request_context` together with `ip`, `event` over 128 characters and `ip`
over 64. A `user_agent` over 512 is cut. A refusal is an `AuditEntryError`
with the Python message, which becomes a `500`.

## Transactional outbox

Publishing to the broker after the `commit` loses the event when the
process dies in between. The outbox writes the event to a table, in the
transaction of the row, and a relay publishes later:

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

`drain_once` takes up to `batch_size` due `pending` rows, oldest first,
publishes each and marks it `sent`. A failure (`Err` from `publish`) counts
an attempt, keeps the error in `last_error` and reschedules with
exponential backoff (`backoff_base_seconds * 2^(attempts - 1)`), until
`failed` when `max_attempts` runs out. On PostgreSQL the batch is locked
with `FOR UPDATE SKIP LOCKED`, so several relays run side by side. `run`
repeats `drain_once` until the `stop_event` of `RunOptions`.

Delivery is **at least once**: a relay that dies after publishing and
before the `commit` publishes again. The consumer deduplicates by the event
`id`.

## Event sourcing

An event is a `serde` type with a fixed name, Python's `event_type`. The
registry says which types the service knows; `SqlEventStore` writes to two
tables, the log (`event_log`) and one row per stream (`event_stream`),
whose version is the concurrency check:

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

`event_unique_index` creates Python's `UNIQUE (stream_id, version)`, which
SeaORM does not declare on a single column.

The expected version is `ExpectedVersion::Exact(n)` or a
`StreamStateEnum`: `NoStream` (create), `Exists` (any version of an
existing stream) and `Any` (no check). The conflict is
`WrongExpectedVersionException`, `409 EVENTSOURCING_WRONG_EXPECTED_VERSION`,
with the Python message and `details`.

What else the store does, with the Python names:

- `with_snapshots::<S>()` turns snapshots on (`event_snapshot`):
  `save_snapshot` keeps only the newest per stream, `load_snapshot` reads;
- `with_outbox::<O>()` writes, in the transaction of the append, one outbox
  row per event, with `RecordedEvent::to_payload()`: an event is in the
  broker if and only if it is in the store;
- `read_all` reads the whole log in position order, registered types only,
  and `subscribe_all` follows what arrives;
- `with_session(&transaction)` writes inside your transaction, so the
  append and a read-model update commit together.

On PostgreSQL every append takes a transaction-scoped advisory lock with
the Python key (`crc32` of `tempest_fastapi_sdk.eventsourcing:<table>`): a
Python writer and a Rust one on the same database respect each other.

### Aggregates and projections

`Aggregate` is the state rebuilt from the events: you implement `apply`,
and `AggregateRepository` loads (snapshot, then the rest of the stream) and
saves (appends the pending events with the loaded version as expected).
`snapshot_every` writes a snapshot every so many events.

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

With a store, `AggregateRepository::new(&store, factory, options)` gives
`load("42")` (stream `account-42`) and `save(&mut account, None)`.

`ProjectionRunner` reads `$all` from the checkpoint and calls the handler
event by event; the checkpoint lives in a `SqlCheckpointStore`
(`projection_checkpoint`) or in `InMemoryCheckpointStore`. When the handler
fails, the checkpoint stops at the last event it finished, and the failed
one is the first of the next run. Delivery is **at least once**: the
handler writes by `event_id` or by version.

## Left out

- **KurrentDB** (`eventsourcing/kurrentdb.py`, Python's `kurrentdb` extra):
  the official Rust client exists, but it speaks gRPC to the server and
  there is no contract to prove without one (D39).

## Different from Python

- JSON columns hold `serde_json`'s compact UTF-8 text (`{"name":"é"}`);
  Python holds `json.dumps`'s (`{"name": "é"}`). The **value** is the
  same, and the value is what both read.
- An `update` diff follows the order of the earlier snapshot, then the new
  keys. Python iterates a `set`, and the order changes per process.
- `EVENT_TYPE` is required; Python falls back to the class name.
- An `audit_redact` column the model lacks is a compile error; in Python it
  is a `ValueError` at the first entry.
- `batch_size` and `snapshot_every` are `NonZeroU64`: zero does not
  compile.
- Registering a second type under one name names the full Rust type
  (`app::events::OrderPlaced`), not only the class.

## Recap

- `audit_log` / `audit_request` / `outbox` / `event_log` / `event_stream` /
  `event_snapshot` / `projection_checkpoint` on `#[model]` give the Python
  tables.
- `add_audited`, `update_audited`, `delete_audited`, `record_event`: row
  and entry in one transaction.
- `save_with_outbox` and `OutboxRelay`: publishing without losing events.
- `SqlEventStore`, `AggregateRepository`, `ProjectionRunner`: event
  sourcing with the same rows, the same errors and the same lock key as
  Python.
