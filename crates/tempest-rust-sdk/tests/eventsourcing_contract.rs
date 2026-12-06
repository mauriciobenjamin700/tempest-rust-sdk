//! Contract tests: the SQL event store writes the rows and serializes the
//! events the Python SDK does.
//!
//! `tests/fixtures/eventsourcing.json` is recorded by
//! `scripts/python_eventsourcing_fixtures.py`: appends for every expected
//! version, reads, snapshots, an aggregate repository with snapshots and a
//! projection runner, on SQLite, with ids drawn from one counter and a
//! pinned clock. Here the same steps run through `SeaORM` with the same
//! counter and clock: every outcome, the stream / snapshot / checkpoint
//! tables after each step and the final event log and outbox must agree,
//! and `json.dumps(record.to_payload())` and the stored event data match
//! byte for byte.
#![cfg(feature = "sqlite")]

mod events_support;

use std::num::NonZeroU64;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use chrono::{DateTime, Utc};
use events_support::{
    checkpoints, create, database, events, instant, iso, outbox, outbox_rows, py_dumps, snapshots,
    streams,
};
use sea_orm::{ConnectionTrait, DatabaseConnection, EntityTrait};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use tempest_rust_sdk::AppError;
use tempest_rust_sdk::core::{BoxError, UuidFactory};
use tempest_rust_sdk::eventsourcing::{
    Aggregate, AggregateRepository, AggregateRepositoryOptions, AggregateState, AnyDomainEvent,
    CheckpointStore, DomainEvent, EventMetadata, EventRegistry, EventStore, EventStoreError,
    ExpectedVersion, ProjectionHandler, ProjectionRunner, ProjectionRunnerOptions, ReadAllOptions,
    ReadStreamOptions, RecordedEvent, SqlCheckpointStore, SqlEventStore, StreamStateEnum,
    advisory_lock_key, crc32, event_unique_index,
};
use uuid::Uuid;

const FIXTURES: &str = include_str!("fixtures/eventsourcing.json");

fn fixtures() -> Value {
    serde_json::from_str(FIXTURES).expect("fixture is valid JSON")
}

#[derive(Debug, Serialize, Deserialize)]
struct OrderPlaced {
    order_id: String,
    total_cents: i64,
    items: Vec<String>,
    note: Option<String>,
}

impl DomainEvent for OrderPlaced {
    const EVENT_TYPE: &'static str = "order.placed";
}

#[derive(Debug, Serialize, Deserialize)]
struct OrderShipped {
    order_id: String,
    carrier: String,
}

impl DomainEvent for OrderShipped {
    const EVENT_TYPE: &'static str = "order.shipped";
}

#[derive(Debug, Serialize, Deserialize)]
struct OrderCancelled {
    order_id: String,
    reason: String,
}

impl DomainEvent for OrderCancelled {
    const EVENT_TYPE: &'static str = "order.cancelled";
}

struct Order {
    state: AggregateState,
    status: String,
    total_cents: i64,
    shipments: i64,
}

impl Order {
    fn new(aggregate_id: &str) -> Self {
        Self {
            state: AggregateState::new(aggregate_id),
            status: "new".to_owned(),
            total_cents: 0,
            shipments: 0,
        }
    }

    fn command(&mut self, command: &str) {
        if command == "place" {
            self.record(OrderPlaced {
                order_id: self.aggregate_id().to_owned(),
                total_cents: 4200,
                items: vec!["a".to_owned()],
                note: None,
            });
        } else {
            self.record(OrderShipped {
                order_id: self.aggregate_id().to_owned(),
                carrier: "post".to_owned(),
            });
        }
    }

    fn view(&self) -> Value {
        json!({
            "version": self.version(),
            "status": self.status,
            "total_cents": self.total_cents,
            "shipments": self.shipments,
            "pending": self.pending_events().len(),
        })
    }
}

impl Aggregate for Order {
    fn state(&self) -> &AggregateState {
        &self.state
    }

    fn state_mut(&mut self) -> &mut AggregateState {
        &mut self.state
    }

    fn apply(&mut self, event: &dyn AnyDomainEvent) {
        if let Some(placed) = event.downcast_ref::<OrderPlaced>() {
            "placed".clone_into(&mut self.status);
            self.total_cents = placed.total_cents;
        } else if event.downcast_ref::<OrderShipped>().is_some() {
            "shipped".clone_into(&mut self.status);
            self.shipments += 1;
        }
    }

    fn snapshot(&self) -> Option<Map<String, Value>> {
        json!({"status": self.status, "total_cents": self.total_cents, "shipments": self.shipments})
            .as_object()
            .cloned()
    }

    fn restore(&mut self, state: &Map<String, Value>) -> Result<(), EventStoreError> {
        state["status"]
            .as_str()
            .unwrap_or_default()
            .clone_into(&mut self.status);
        self.total_cents = state["total_cents"].as_i64().unwrap_or_default();
        self.shipments = state["shipments"].as_i64().unwrap_or_default();
        Ok(())
    }
}

type Store<'c> = SqlEventStore<'c, events::Entity, streams::Entity>;

fn event(spec: &Value) -> Box<dyn AnyDomainEvent> {
    let data: Value = spec["data"].clone();
    match spec["kind"].as_str().expect("kind") {
        "placed" => Box::new(serde_json::from_value::<OrderPlaced>(data).expect("placed")),
        "shipped" => Box::new(serde_json::from_value::<OrderShipped>(data).expect("shipped")),
        _ => Box::new(serde_json::from_value::<OrderCancelled>(data).expect("cancelled")),
    }
}

fn expected(value: &Value) -> ExpectedVersion {
    match value.as_str() {
        Some("any") => StreamStateEnum::Any.into(),
        Some("no_stream") => StreamStateEnum::NoStream.into(),
        Some(_) => StreamStateEnum::Exists.into(),
        None => ExpectedVersion::Exact(value.as_i64().expect("version")),
    }
}

fn metadata(value: &Value) -> Option<EventMetadata> {
    value.as_object().map(|meta| EventMetadata {
        correlation_id: meta
            .get("correlation_id")
            .and_then(Value::as_str)
            .map(str::to_owned),
        causation_id: meta
            .get("causation_id")
            .and_then(Value::as_str)
            .map(str::to_owned),
        extra: meta["extra"].as_object().cloned().unwrap_or_default(),
    })
}

fn recorded(events: &[RecordedEvent]) -> Value {
    Value::Array(
        events
            .iter()
            .map(|event| {
                let payload: Value = Value::Object(event.to_payload().expect("payload"));
                json!({"payload_text": py_dumps(&payload), "payload": payload})
            })
            .collect(),
    )
}

fn error(error: EventStoreError) -> Value {
    match error {
        EventStoreError::InvalidArgument(message) => json!({"value_error": message}),
        EventStoreError::UnknownEventType(unknown) => json!({"lookup_error": unknown.to_string()}),
        EventStoreError::NotConfigured(message) => json!({"runtime_error": message}),
        other => {
            let error: AppError = other.into();
            json!({
                "status": error.status_code,
                "code": error.code,
                "message": error.message,
                "details": error.details,
            })
        }
    }
}

fn i64_of(value: &Value) -> Option<i64> {
    value.as_i64()
}

struct World<'c> {
    store: Store<'c>,
    reader: Store<'c>,
    bare: Store<'c>,
    checkpoints: Arc<SqlCheckpointStore<checkpoints::Entity>>,
}

async fn append(world: &World<'_>, step: &Value) -> Result<Value, EventStoreError> {
    let owned: Vec<Box<dyn AnyDomainEvent>> = step["events"]
        .as_array()
        .expect("events")
        .iter()
        .map(event)
        .collect();
    let borrowed: Vec<&dyn AnyDomainEvent> = owned.iter().map(AsRef::as_ref).collect();
    let result = world
        .store
        .append(
            step["stream"].as_str().expect("stream"),
            &borrowed,
            expected(&step["expected"]),
            metadata(&step["metadata"]),
        )
        .await?;
    Ok(json!({
        "version": result.version,
        "position": result.position,
        "event_ids": result.event_ids.iter().map(Uuid::to_string).collect::<Vec<_>>(),
    }))
}

async fn aggregate_step(
    orders: &AggregateRepository<'_, Order>,
    step: &Value,
) -> Result<Value, EventStoreError> {
    let id: &str = step["id"].as_str().expect("id");
    let op: &str = step["op"].as_str().expect("op");
    if op == "aggregate_load" {
        let order: Option<Order> = orders.load(id).await?;
        return Ok(json!({"order": order.map(|order| order.view())}));
    }
    let mut order: Order = if op == "aggregate_new" {
        Order::new(id)
    } else {
        orders.load(id).await?.expect("loaded")
    };
    if op == "aggregate_stale" {
        order.mark_saved(0);
        order.command("ship");
        let failure: EventStoreError = orders.save(&mut order, None).await.expect_err("stale");
        let mut outcome: Value = error(failure);
        outcome["order"] = order.view();
        return Ok(outcome);
    }
    for command in step["commands"].as_array().expect("commands") {
        order.command(command.as_str().expect("command"));
    }
    let saved = orders.save(&mut order, None).await?;
    Ok(json!({"saved": saved.map(|result| result.version), "order": order.view()}))
}

async fn project(world: &World<'_>, step: &Value) -> Result<Value, EventStoreError> {
    let handled: Arc<Mutex<Vec<i64>>> = Arc::default();
    let fail_at: Option<i64> = i64_of(&step["fail_at"]);
    let sink: Arc<Mutex<Vec<i64>>> = Arc::clone(&handled);
    let on_event: ProjectionHandler = Arc::new(move |event: RecordedEvent| {
        let sink: Arc<Mutex<Vec<i64>>> = Arc::clone(&sink);
        Box::pin(async move {
            if Some(event.position) == fail_at {
                return Err::<(), BoxError>("projection failed".into());
            }
            sink.lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(event.position);
            Ok(())
        })
    });
    let runner = ProjectionRunner::new(
        &world.reader,
        "orders",
        on_event,
        Arc::clone(&world.checkpoints) as Arc<dyn CheckpointStore>,
        ProjectionRunnerOptions {
            batch_size: NonZeroU64::new(step["batch_size"].as_u64().expect("batch"))
                .expect("non-zero"),
        },
    );
    let (processed, failure): (Option<u64>, Option<String>) = match runner.run_once().await {
        Ok(processed) => (Some(processed), None),
        Err(EventStoreError::Handler(cause)) => (None, Some(cause.to_string())),
        Err(other) => return Err(other),
    };
    let handled: Vec<i64> = handled
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone();
    Ok(json!({
        "processed": processed,
        "error": failure,
        "handled": handled,
        "checkpoint": world.checkpoints.load("orders").await?,
    }))
}

async fn step_outcome(
    world: &World<'_>,
    orders: &AggregateRepository<'_, Order>,
    step: &Value,
) -> Result<Value, EventStoreError> {
    let stream = || step["stream"].as_str().expect("stream");
    match step["op"].as_str().expect("op") {
        "append" => append(world, step).await,
        "read_stream" => {
            let options = ReadStreamOptions {
                from_version: i64_of(&step["from_version"]),
                backwards: step["backwards"].as_bool().expect("backwards"),
                limit: i64_of(&step["limit"]),
            };
            Ok(json!({"events": recorded(&world.reader.read_stream(stream(), options).await?)}))
        }
        "read_all" => {
            let options = ReadAllOptions {
                after_position: i64_of(&step["after_position"]),
                limit: step["limit"].as_i64().expect("limit"),
            };
            Ok(json!({"events": recorded(&world.reader.read_all(options).await?)}))
        }
        "stream_version" => Ok(json!({"version": world.store.stream_version(stream()).await?})),
        "save_snapshot" => {
            let state: Map<String, Value> = step["state"].as_object().expect("state").clone();
            let version: i64 = step["version"].as_i64().expect("version");
            world.store.save_snapshot(stream(), version, state).await?;
            Ok(json!({"ok": true}))
        }
        "load_snapshot" => {
            let snapshot = world.store.load_snapshot(stream()).await?;
            Ok(json!({"snapshot": snapshot.map(|snapshot| json!({
                "stream_id": snapshot.stream_id,
                "version": snapshot.version,
                "state": snapshot.state,
            }))}))
        }
        "snapshot_unconfigured" => {
            world.bare.load_snapshot("order-1").await?;
            Ok(json!({"ok": true}))
        }
        "project" => project(world, step).await,
        _ => aggregate_step(orders, step).await,
    }
}

async fn tables(connection: &DatabaseConnection) -> Value {
    let mut stream_rows: Vec<streams::Model> = streams::Entity::find()
        .all(connection)
        .await
        .expect("streams");
    stream_rows.sort_by(|left, right| left.stream_id.cmp(&right.stream_id));
    let mut snapshot_rows: Vec<snapshots::Model> = snapshots::Entity::find()
        .all(connection)
        .await
        .expect("snapshots");
    snapshot_rows.sort_by(|left, right| left.stream_id.cmp(&right.stream_id));
    let checkpoint_rows: Vec<checkpoints::Model> = checkpoints::Entity::find()
        .all(connection)
        .await
        .expect("checkpoints");
    json!({
        "streams": stream_rows.iter().map(|row| json!({
            "id": row.id.to_string(), "stream_id": row.stream_id, "version": row.version,
        })).collect::<Vec<_>>(),
        "snapshots": snapshot_rows.iter().map(|row| json!({
            "id": row.id.to_string(), "stream_id": row.stream_id,
            "version": row.version, "state": row.state,
        })).collect::<Vec<_>>(),
        "checkpoints": checkpoint_rows.iter().map(|row| json!({
            "id": row.id.to_string(), "name": row.name, "position": row.position,
        })).collect::<Vec<_>>(),
        "event_count": events::Entity::find().all(connection).await.expect("events").len(),
        "outbox_count": outbox::Entity::find().all(connection).await.expect("outbox").len(),
    })
}

async fn event_rows(connection: &DatabaseConnection) -> Vec<Value> {
    let mut rows: Vec<events::Model> = events::Entity::find()
        .all(connection)
        .await
        .expect("events");
    rows.sort_by_key(|row| row.position);
    rows.iter()
        .map(|row| {
            json!({
                "id": row.id.to_string(),
                "position": row.position,
                "stream_id": row.stream_id,
                "version": row.version,
                "event_type": row.event_type,
                "data": row.data,
                "data_text": py_dumps(&row.data),
                "correlation_id": row.correlation_id,
                "causation_id": row.causation_id,
                "extra": row.extra,
                "recorded_at": iso(row.recorded_at),
            })
        })
        .collect()
}

fn registry(cancel: bool) -> EventRegistry {
    let registry: EventRegistry = EventRegistry::new()
        .register::<OrderPlaced>()
        .and_then(EventRegistry::register::<OrderShipped>)
        .expect("registers");
    if cancel {
        registry.register::<OrderCancelled>().expect("registers")
    } else {
        registry
    }
}

#[tokio::test]
async fn the_event_store_writes_the_python_rows() {
    let fixture: Value = fixtures();
    let (_manager, connection) = database().await;
    create(&connection, outbox::Entity).await;
    create(&connection, events::Entity).await;
    create(&connection, streams::Entity).await;
    create(&connection, snapshots::Entity).await;
    create(&connection, checkpoints::Entity).await;
    connection
        .execute(&event_unique_index::<events::Entity>())
        .await
        .expect("creates the unique index");
    let counter: Arc<AtomicU64> = Arc::default();
    let uuids: UuidFactory =
        Arc::new(move || Uuid::from_u128(u128::from(counter.fetch_add(1, Ordering::SeqCst) + 1)));
    let t0: DateTime<Utc> = instant("2026-01-02T03:04:05.120000+00:00");
    let world = World {
        store: Store::new(&connection, registry(true))
            .with_snapshots::<snapshots::Entity>()
            .with_outbox::<outbox::Entity>()
            .with_clock(Arc::new(move || t0))
            .with_uuid_factory(Arc::clone(&uuids)),
        reader: Store::new(&connection, registry(false)).with_uuid_factory(Arc::clone(&uuids)),
        bare: Store::new(&connection, registry(false)),
        checkpoints: Arc::new(
            SqlCheckpointStore::new(connection.clone()).with_uuid_factory(Arc::clone(&uuids)),
        ),
    };
    let orders: AggregateRepository<'_, Order> = AggregateRepository::new(
        &world.store,
        Arc::new(Order::new),
        AggregateRepositoryOptions {
            stream_prefix: "agg-".to_owned(),
            snapshot_every: NonZeroU64::new(2),
        },
    );
    for (index, step) in fixture["steps"]
        .as_array()
        .expect("steps")
        .iter()
        .enumerate()
    {
        let outcome: Value = step_outcome(&world, &orders, step)
            .await
            .unwrap_or_else(error);
        assert_eq!(outcome, step["outcome"], "step {index}: {}", step["op"]);
        let actual: Value = tables(&connection).await;
        for key in [
            "streams",
            "snapshots",
            "checkpoints",
            "event_count",
            "outbox_count",
        ] {
            assert_eq!(actual[key], step[key], "{key} after step {index}");
        }
    }
    let rows: &Value = &fixture["rows"];
    assert_eq!(Value::Array(event_rows(&connection).await), rows["events"]);
    assert_eq!(Value::Array(outbox_rows(&connection).await), rows["outbox"]);
    assert_eq!(rows["streams"], tables(&connection).await["streams"]);
}

#[test]
fn the_advisory_lock_key_is_the_python_crc32() {
    let fixture: Value = fixtures();
    for (sample, expected) in fixture["crc32"].as_object().expect("crc32") {
        assert_eq!(
            u64::from(crc32(sample.as_bytes())),
            expected.as_u64().expect("u32"),
            "{sample:?}"
        );
    }
    for (table, expected) in fixture["lock_keys"].as_object().expect("lock keys") {
        assert_eq!(
            advisory_lock_key(table),
            expected.as_i64().expect("key"),
            "{table}"
        );
    }
}
