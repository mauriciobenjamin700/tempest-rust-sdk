//! The event store over the SQL database the service already has: the
//! port of `tempest_fastapi_sdk.eventsourcing.sql.SqlEventStore`.
//!
//! Two decisions carry its correctness, as in Python:
//!
//! - **The concurrency check is a conditional `UPDATE`** of the stream row
//!   (`SET version = :new WHERE stream_id = :id AND version = :expected`),
//!   issued before any event is inserted. Of two appends with the same
//!   expectation the second matches zero rows and is refused with
//!   [`WrongExpectedVersionException`].
//! - **On PostgreSQL every append takes one transaction-scoped advisory
//!   lock** before it numbers its events, so `position` is `max + 1` in
//!   commit order with no gaps. The lock key is the Python one (CRC-32 of
//!   `tempest_fastapi_sdk.eventsourcing:<table>`), so a Python and a Rust
//!   writer on the same table serialize against each other. SQLite already
//!   serializes writers.

use std::fmt;
use std::marker::PhantomData;
use std::sync::Arc;

use chrono::{DateTime, Utc};
use sea_orm::sea_query::{Expr, ExprTrait, Func};
use sea_orm::{
    ActiveModelBehavior, ActiveModelTrait, ColumnTrait, ConnectionTrait, DatabaseBackend,
    DatabaseConnection, DatabaseTransaction, DbErr, EntityTrait, IntoActiveModel, Order,
    QueryFilter, QueryOrder, QuerySelect, Statement, TransactionTrait,
};
use serde_json::{Map, Value as Json};
use uuid::Uuid;

use super::events::{
    AnyDomainEvent, AppendResult, EventMetadata, EventRegistry, EventStoreError, ExpectedVersion,
    RecordedEvent, Snapshot, StreamStateEnum,
};
use super::models::{BaseEventModel, BaseEventSnapshotModel, BaseEventStreamModel};
use super::store::{EventStore, ReadAllOptions, ReadStreamOptions, SubscribeOptions, Subscription};
use crate::core::{BoxFuture, UtcClock, UuidFactory};
use crate::db::errors::is_integrity_error;
use crate::db::handle::ConnectionHandle;
use crate::db::model::{TempestModel, read_column, set_column, utc_now};
use crate::db::outbox::{BaseOutboxModel, NewEventOptions};
use crate::db::repository::column_named;
use crate::exceptions::WrongExpectedVersionException;

/// A `#[model]` table the store inserts into and reads back.
pub trait Table:
    TempestModel<
        Model: IntoActiveModel<<Self as EntityTrait>::ActiveModel> + Send + Sync,
        ActiveModel: ActiveModelTrait<Entity = Self> + ActiveModelBehavior + Send,
    >
{
}

impl<T> Table for T where
    T: TempestModel<
            Model: IntoActiveModel<<T as EntityTrait>::ActiveModel> + Send + Sync,
            ActiveModel: ActiveModelTrait<Entity = T> + ActiveModelBehavior + Send,
        >
{
}

/// The outbox topic of an appended event. The default is its type.
pub type OutboxTopic = Arc<dyn Fn(&RecordedEvent) -> String + Send + Sync>;

/// The CRC-32 (IEEE, zlib's `crc32`) of `bytes`.
///
/// Ported from `zlib`'s `crc32`, which Python's `SqlEventStore` uses for
/// the advisory lock key.
#[must_use]
pub fn crc32(bytes: &[u8]) -> u32 {
    let mut crc: u32 = 0xFFFF_FFFF;
    for byte in bytes {
        crc ^= u32::from(*byte);
        for _ in 0..8 {
            let mask: u32 = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}

/// The advisory lock key of an event table: the Python one.
#[must_use]
pub fn advisory_lock_key(table_name: &str) -> i64 {
    i64::from(crc32(
        format!("tempest_fastapi_sdk.eventsourcing:{table_name}").as_bytes(),
    ))
}

/// The column of `E` named `name`, as a database error when missing.
fn column<E: TempestModel>(name: &str) -> Result<E::Column, DbErr> {
    column_named::<E>(name)
        .ok_or_else(|| DbErr::Custom(format!("{} has no column {name}", E::MODEL_NAME)))
}

/// Run `insert` in a savepoint; `false` when it broke a constraint.
async fn insert_or_conflict<T: Table>(
    transaction: &DatabaseTransaction,
    row: T::ActiveModel,
) -> Result<bool, DbErr> {
    let savepoint: DatabaseTransaction = transaction.begin().await?;
    match row.insert(&savepoint).await {
        Ok(_) => {
            savepoint.commit().await?;
            Ok(true)
        }
        Err(error) if is_integrity_error(&error) => {
            savepoint.rollback().await?;
            Ok(false)
        }
        Err(error) => Err(error),
    }
}

/// The snapshot table, erased so the store type does not carry it.
trait SnapshotTable: Send + Sync {
    fn save<'a>(
        &'a self,
        transaction: &'a DatabaseTransaction,
        snapshot: Snapshot,
        new_id: &'a UuidFactory,
        now: DateTime<Utc>,
    ) -> BoxFuture<'a, Result<(), DbErr>>;

    fn load<'a>(
        &'a self,
        transaction: &'a DatabaseTransaction,
        stream_id: &'a str,
    ) -> BoxFuture<'a, Result<Option<Snapshot>, DbErr>>;
}

/// [`SnapshotTable`] over the entity `S`.
struct SnapshotTableOf<S>(PhantomData<fn() -> S>);

impl<S: BaseEventSnapshotModel + Table> SnapshotTable for SnapshotTableOf<S> {
    fn save<'a>(
        &'a self,
        transaction: &'a DatabaseTransaction,
        snapshot: Snapshot,
        new_id: &'a UuidFactory,
        now: DateTime<Utc>,
    ) -> BoxFuture<'a, Result<(), DbErr>> {
        Box::pin(async move {
            let stream: S::Column = column::<S>("stream_id")?;
            let version: S::Column = column::<S>("version")?;
            let state: Json = Json::Object(snapshot.state);
            let moved: u64 = S::update_many()
                .col_expr(version, Expr::value(snapshot.version))
                .col_expr(column::<S>("state")?, Expr::value(state.clone()))
                .col_expr(S::updated_at_column(), Expr::value(now))
                .filter(stream.eq(snapshot.stream_id.as_str()))
                .filter(version.lte(snapshot.version))
                .exec(transaction)
                .await?
                .rows_affected;
            if moved > 0 {
                return Ok(());
            }
            let mut row: S::ActiveModel = <S::ActiveModel as ActiveModelTrait>::default();
            row.set(S::id_column(), new_id().into());
            set_column::<S, _>(&mut row, "stream_id", snapshot.stream_id);
            set_column::<S, _>(&mut row, "version", i32_version(snapshot.version)?);
            set_column::<S, _>(&mut row, "state", state);
            insert_or_conflict::<S>(transaction, row).await?;
            Ok(())
        })
    }

    fn load<'a>(
        &'a self,
        transaction: &'a DatabaseTransaction,
        stream_id: &'a str,
    ) -> BoxFuture<'a, Result<Option<Snapshot>, DbErr>> {
        Box::pin(async move {
            let row: Option<S::Model> = S::find()
                .filter(column::<S>("stream_id")?.eq(stream_id))
                .one(transaction)
                .await?;
            Ok(row.map(|row| Snapshot {
                stream_id: stream_id.to_owned(),
                version: i64::from(read_column::<S, i32>(&row, "version").unwrap_or_default()),
                state: match read_column::<S, Json>(&row, "state") {
                    Some(Json::Object(state)) => state,
                    _ => Map::new(),
                },
            }))
        })
    }
}

/// The outbox table, erased.
trait OutboxTable: Send + Sync {
    fn insert<'a>(
        &'a self,
        transaction: &'a DatabaseTransaction,
        topic: String,
        payload: Map<String, Json>,
        id: Uuid,
        available_at: DateTime<Utc>,
    ) -> BoxFuture<'a, Result<(), DbErr>>;
}

/// [`OutboxTable`] over the entity `O`.
struct OutboxTableOf<O>(PhantomData<fn() -> O>);

impl<O: BaseOutboxModel + Table> OutboxTable for OutboxTableOf<O> {
    fn insert<'a>(
        &'a self,
        transaction: &'a DatabaseTransaction,
        topic: String,
        payload: Map<String, Json>,
        id: Uuid,
        available_at: DateTime<Utc>,
    ) -> BoxFuture<'a, Result<(), DbErr>> {
        Box::pin(async move {
            let mut row: O::ActiveModel =
                O::new_event(&topic, Json::Object(payload), NewEventOptions::default());
            row.set(O::id_column(), id.into());
            set_column::<O, _>(&mut row, "available_at", available_at);
            row.insert(transaction).await?;
            Ok(())
        })
    }
}

/// A version as the `Integer` column holds it.
fn i32_version(version: i64) -> Result<i32, DbErr> {
    i32::try_from(version).map_err(|_| DbErr::Custom(format!("version {version} overflows")))
}

/// The [`EventStore`] on `SeaORM`, over the event table `Ev` and the
/// stream table `St`: Python's `SqlEventStore`.
///
/// Every write runs in a transaction begun on the store's connection: on
/// the pool it commits on its own; on a [`DatabaseTransaction`] (see
/// [`with_session`](Self::with_session)) it is a savepoint and the caller
/// commits, which is how an append and a read-model update commit
/// together.
///
/// With [`with_outbox`](Self::with_outbox), each append also writes one
/// outbox row per event in the same transaction, whose payload is
/// [`RecordedEvent::to_payload`]: an event is in the broker if and only if
/// it is in the store.
pub struct SqlEventStore<'c, Ev, St, C = DatabaseConnection> {
    connection: ConnectionHandle<'c, C>,
    registry: Arc<EventRegistry>,
    snapshots: Option<Arc<dyn SnapshotTable>>,
    outbox: Option<Arc<dyn OutboxTable>>,
    outbox_topic: OutboxTopic,
    clock: UtcClock,
    uuid_factory: UuidFactory,
    tables: PhantomData<fn() -> (Ev, St)>,
}

impl<Ev: TempestModel, St: TempestModel, C> fmt::Debug for SqlEventStore<'_, Ev, St, C> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("SqlEventStore")
            .field("event_model", &Ev::MODEL_NAME)
            .field("stream_model", &St::MODEL_NAME)
            .field("registry", &self.registry)
            .field("snapshots", &self.snapshots.is_some())
            .field("outbox", &self.outbox.is_some())
            .finish_non_exhaustive()
    }
}

impl<'c, Ev, St, C> SqlEventStore<'c, Ev, St, C>
where
    Ev: BaseEventModel + Table,
    St: BaseEventStreamModel + Table,
    C: ConnectionTrait + TransactionTrait<Transaction = DatabaseTransaction> + Send + Sync,
{
    /// A store on a borrowed connection.
    #[must_use]
    pub fn new(connection: &'c C, registry: EventRegistry) -> Self {
        Self::build(ConnectionHandle::Borrowed(connection), registry)
    }

    /// A store that owns its connection (a pool handle, a cheap clone).
    #[must_use]
    pub fn owned(connection: C, registry: EventRegistry) -> Self {
        Self::build(ConnectionHandle::Owned(connection), registry)
    }

    fn build(connection: ConnectionHandle<'c, C>, registry: EventRegistry) -> Self {
        Self {
            connection,
            registry: Arc::new(registry),
            snapshots: None,
            outbox: None,
            outbox_topic: Arc::new(|event: &RecordedEvent| event.event_type.clone()),
            clock: Arc::new(utc_now),
            uuid_factory: Arc::new(Uuid::new_v4),
            tables: PhantomData,
        }
    }

    /// Keep snapshots in the table `S`: Python's `snapshot_model=`.
    #[must_use]
    pub fn with_snapshots<S: BaseEventSnapshotModel + Table>(mut self) -> Self {
        self.snapshots = Some(Arc::new(SnapshotTableOf::<S>(PhantomData)));
        self
    }

    /// Write every appended event to the outbox table `O` in the same
    /// transaction: Python's `outbox_model=`.
    #[must_use]
    pub fn with_outbox<O: BaseOutboxModel + Table>(mut self) -> Self {
        self.outbox = Some(Arc::new(OutboxTableOf::<O>(PhantomData)));
        self
    }

    /// The outbox topic of each event: Python's `outbox_topic=`. Default:
    /// the event type.
    #[must_use]
    pub fn with_outbox_topic(mut self, topic: OutboxTopic) -> Self {
        self.outbox_topic = topic;
        self
    }

    /// The clock of `recorded_at` and of the outbox `available_at`.
    #[must_use]
    pub fn with_clock(mut self, clock: UtcClock) -> Self {
        self.clock = clock;
        self
    }

    /// The ids of new rows (events, streams, snapshots, outbox), drawn in
    /// the Python order.
    #[must_use]
    pub fn with_uuid_factory(mut self, uuid_factory: UuidFactory) -> Self {
        self.uuid_factory = uuid_factory;
        self
    }

    /// The same store working inside `session`: Python's `session=`. The
    /// caller commits; on PostgreSQL the append lock is held until then.
    #[must_use]
    pub fn with_session<'t, C2>(&self, session: &'t C2) -> SqlEventStore<'t, Ev, St, C2> {
        SqlEventStore {
            connection: ConnectionHandle::Borrowed(session),
            registry: Arc::clone(&self.registry),
            snapshots: self.snapshots.clone(),
            outbox: self.outbox.clone(),
            outbox_topic: Arc::clone(&self.outbox_topic),
            clock: Arc::clone(&self.clock),
            uuid_factory: Arc::clone(&self.uuid_factory),
            tables: PhantomData,
        }
    }

    /// The registry the store reads and writes with.
    #[must_use]
    pub fn registry(&self) -> &EventRegistry {
        &self.registry
    }

    /// The stream row's version, `None` for a missing stream.
    async fn current_version(
        connection: &impl ConnectionTrait,
        stream_id: &str,
    ) -> Result<Option<i64>, DbErr> {
        let row: Option<St::Model> = St::find()
            .filter(column::<St>("stream_id")?.eq(stream_id))
            .one(connection)
            .await?;
        Ok(row
            .and_then(|row| read_column::<St, i32>(&row, "version"))
            .map(i64::from))
    }

    /// Insert the stream row; `false` when the stream already existed.
    async fn create_stream(
        &self,
        transaction: &DatabaseTransaction,
        stream_id: &str,
        version: i64,
    ) -> Result<bool, DbErr> {
        let mut row: St::ActiveModel = <St::ActiveModel as ActiveModelTrait>::default();
        row.set(St::id_column(), (self.uuid_factory)().into());
        set_column::<St, _>(&mut row, "stream_id", stream_id.to_owned());
        set_column::<St, _>(&mut row, "version", i32_version(version)?);
        insert_or_conflict::<St>(transaction, row).await
    }

    /// `UPDATE` the stream row by `count` (or to `expected + count`) and
    /// return how many rows matched.
    async fn bump(
        &self,
        transaction: &DatabaseTransaction,
        stream_id: &str,
        count: i64,
        expected: Option<i64>,
    ) -> Result<u64, DbErr> {
        let version: St::Column = column::<St>("version")?;
        let mut update = St::update_many()
            .col_expr(St::updated_at_column(), Expr::value((self.clock)()))
            .filter(column::<St>("stream_id")?.eq(stream_id));
        update = match expected {
            Some(expected) => update
                .col_expr(version, Expr::value(i32_version(expected + count)?))
                .filter(version.eq(i32_version(expected)?)),
            None => update.col_expr(version, Expr::col(version).add(count)),
        };
        Ok(update.exec(transaction).await?.rows_affected)
    }

    /// The conflict error with the stream's actual version.
    async fn conflict(
        transaction: &DatabaseTransaction,
        stream_id: &str,
        expected: ExpectedVersion,
    ) -> EventStoreError {
        match Self::current_version(transaction, stream_id).await {
            Ok(actual) => WrongExpectedVersionException {
                stream_id: stream_id.to_owned(),
                expected_version: expected.label(),
                actual_version: actual,
            }
            .into(),
            Err(error) => error.into(),
        }
    }

    /// Move the stream row forward by `count` if it matches, and return
    /// the stream's new last version.
    async fn advance_stream(
        &self,
        transaction: &DatabaseTransaction,
        stream_id: &str,
        count: i64,
        expected: ExpectedVersion,
    ) -> Result<i64, EventStoreError> {
        match expected {
            ExpectedVersion::State(StreamStateEnum::NoStream) => {
                if self
                    .create_stream(transaction, stream_id, count - 1)
                    .await?
                {
                    return Ok(count - 1);
                }
                Err(Self::conflict(transaction, stream_id, expected).await)
            }
            ExpectedVersion::Exact(version) => {
                if self
                    .bump(transaction, stream_id, count, Some(version))
                    .await?
                    != 1
                {
                    return Err(Self::conflict(transaction, stream_id, expected).await);
                }
                Ok(version + count)
            }
            ExpectedVersion::State(state) => {
                if self.bump(transaction, stream_id, count, None).await? == 1 {
                    return Self::bumped(transaction, stream_id).await;
                }
                if state == StreamStateEnum::Exists {
                    return Err(Self::conflict(transaction, stream_id, expected).await);
                }
                if self
                    .create_stream(transaction, stream_id, count - 1)
                    .await?
                {
                    return Ok(count - 1);
                }
                self.bump(transaction, stream_id, count, None).await?;
                Self::bumped(transaction, stream_id).await
            }
        }
    }

    /// The version of a stream row this transaction just updated.
    async fn bumped(
        transaction: &DatabaseTransaction,
        stream_id: &str,
    ) -> Result<i64, EventStoreError> {
        Self::current_version(transaction, stream_id)
            .await?
            .ok_or_else(|| DbErr::RecordNotFound(stream_id.to_owned()).into())
    }

    /// The append, inside `transaction`.
    async fn append_in(
        &self,
        transaction: &DatabaseTransaction,
        stream_id: &str,
        events: &[&dyn AnyDomainEvent],
        encoded: Vec<(&'static str, Map<String, Json>)>,
        expected: ExpectedVersion,
        metadata: EventMetadata,
    ) -> Result<AppendResult, EventStoreError> {
        if transaction.get_database_backend() == DatabaseBackend::Postgres {
            let table: String = Ev::default().table_name().to_owned();
            transaction
                .query_one_raw(Statement::from_sql_and_values(
                    DatabaseBackend::Postgres,
                    "SELECT pg_advisory_xact_lock($1)",
                    [advisory_lock_key(&table).into()],
                ))
                .await?;
        }
        let count: i64 = i64::try_from(events.len()).unwrap_or(i64::MAX);
        let last_version: i64 = self
            .advance_stream(transaction, stream_id, count, expected)
            .await?;
        let first_version: i64 = last_version - count + 1;
        let top: Option<Option<i64>> = Ev::find()
            .select_only()
            .column_as(
                Expr::from(Func::max(Expr::col(column::<Ev>("position")?))),
                "top",
            )
            .into_tuple::<Option<i64>>()
            .one(transaction)
            .await?;
        let top: i64 = top.flatten().unwrap_or(0);
        let recorded_at: DateTime<Utc> = (self.clock)();
        let mut records: Vec<RecordedEvent> = Vec::with_capacity(events.len());
        for (offset, (event, (event_type, data))) in events.iter().zip(encoded).enumerate() {
            let offset: i64 = i64::try_from(offset).unwrap_or(i64::MAX);
            let event_id: Uuid = (self.uuid_factory)();
            let position: i64 = top + offset + 1;
            let version: i64 = first_version + offset;
            let mut row: Ev::ActiveModel = <Ev::ActiveModel as ActiveModelTrait>::default();
            row.set(Ev::id_column(), event_id.into());
            set_column::<Ev, _>(&mut row, "position", position);
            set_column::<Ev, _>(&mut row, "stream_id", stream_id.to_owned());
            set_column::<Ev, _>(&mut row, "version", i32_version(version)?);
            set_column::<Ev, _>(&mut row, "event_type", event_type.to_owned());
            set_column::<Ev, _>(&mut row, "data", Json::Object(data));
            set_column::<Ev, _>(&mut row, "correlation_id", metadata.correlation_id.clone());
            set_column::<Ev, _>(&mut row, "causation_id", metadata.causation_id.clone());
            set_column::<Ev, _>(&mut row, "extra", Json::Object(metadata.extra.clone()));
            set_column::<Ev, _>(&mut row, "recorded_at", recorded_at);
            row.insert(transaction).await?;
            records.push(RecordedEvent {
                event_id,
                stream_id: stream_id.to_owned(),
                version,
                position,
                event_type: event_type.to_owned(),
                event: self.registry.decode(
                    event_type,
                    event.to_json().map_err(|error| EventStoreError::Payload {
                        event_type: event_type.to_owned(),
                        error: error.to_string(),
                    })?,
                )?,
                metadata: metadata.clone(),
                recorded_at: Some(recorded_at),
            });
        }
        if let Some(outbox) = &self.outbox {
            for record in &records {
                outbox
                    .insert(
                        transaction,
                        (self.outbox_topic)(record),
                        record.to_payload()?,
                        (self.uuid_factory)(),
                        (self.clock)(),
                    )
                    .await?;
            }
        }
        Ok(AppendResult {
            version: last_version,
            position: records.last().map_or(top, |record| record.position),
            event_ids: records.iter().map(|record| record.event_id).collect(),
        })
    }

    /// Turn an event row into a [`RecordedEvent`].
    fn record(&self, row: &Ev::Model) -> Result<RecordedEvent, EventStoreError> {
        let event_type: String = read_column::<Ev, String>(row, "event_type").unwrap_or_default();
        let data: Json = read_column::<Ev, Json>(row, "data").unwrap_or(Json::Null);
        Ok(RecordedEvent {
            event_id: read_column::<Ev, Uuid>(row, "id").unwrap_or_default(),
            stream_id: read_column::<Ev, String>(row, "stream_id").unwrap_or_default(),
            version: i64::from(read_column::<Ev, i32>(row, "version").unwrap_or_default()),
            position: read_column::<Ev, i64>(row, "position").unwrap_or_default(),
            event: self.registry.decode(&event_type, data)?,
            event_type,
            metadata: EventMetadata {
                correlation_id: read_column::<Ev, String>(row, "correlation_id"),
                causation_id: read_column::<Ev, String>(row, "causation_id"),
                extra: match read_column::<Ev, Json>(row, "extra") {
                    Some(Json::Object(extra)) => extra,
                    _ => Map::new(),
                },
            },
            recorded_at: read_column::<Ev, DateTime<Utc>>(row, "recorded_at"),
        })
    }

    /// The snapshot table, or the Python `RuntimeError`.
    fn require_snapshots(&self) -> Result<&Arc<dyn SnapshotTable>, EventStoreError> {
        self.snapshots.as_ref().ok_or_else(|| {
            EventStoreError::NotConfigured(
                "SqlEventStore was built without snapshot_model; pass a BaseEventSnapshotModel subclass to use snapshots".to_owned(),
            )
        })
    }
}

impl<Ev, St, C> EventStore for SqlEventStore<'_, Ev, St, C>
where
    Ev: BaseEventModel + Table,
    St: BaseEventStreamModel + Table,
    C: ConnectionTrait + TransactionTrait<Transaction = DatabaseTransaction> + Send + Sync,
{
    fn append<'a>(
        &'a self,
        stream_id: &'a str,
        events: &'a [&'a dyn AnyDomainEvent],
        expected_version: ExpectedVersion,
        metadata: Option<EventMetadata>,
    ) -> BoxFuture<'a, Result<AppendResult, EventStoreError>> {
        Box::pin(async move {
            if events.is_empty() {
                return Err(EventStoreError::InvalidArgument(
                    "append needs at least one event".to_owned(),
                ));
            }
            let expected: ExpectedVersion = expected_version.check()?;
            let encoded: Vec<(&'static str, Map<String, Json>)> = events
                .iter()
                .map(|event| self.registry.encode(*event))
                .collect::<Result<_, _>>()?;
            let transaction: DatabaseTransaction = self.connection.get().begin().await?;
            let result: AppendResult = self
                .append_in(
                    &transaction,
                    stream_id,
                    events,
                    encoded,
                    expected,
                    metadata.unwrap_or_default(),
                )
                .await?;
            transaction.commit().await?;
            Ok(result)
        })
    }

    fn read_stream<'a>(
        &'a self,
        stream_id: &'a str,
        options: ReadStreamOptions,
    ) -> BoxFuture<'a, Result<Vec<RecordedEvent>, EventStoreError>> {
        Box::pin(async move {
            if options.limit.is_some_and(|limit| limit <= 0) {
                return Ok(Vec::new());
            }
            let version: Ev::Column = column::<Ev>("version")?;
            let mut query = Ev::find().filter(column::<Ev>("stream_id")?.eq(stream_id));
            if options.backwards {
                if let Some(from) = options.from_version {
                    query = query.filter(version.lte(from));
                }
                query = query.order_by(version, Order::Desc);
            } else {
                if let Some(from) = options.from_version {
                    query = query.filter(version.gte(from));
                }
                query = query.order_by(version, Order::Asc);
            }
            if let Some(limit) = options.limit {
                query = query.limit(u64::try_from(limit).unwrap_or_default());
            }
            let rows: Vec<Ev::Model> = query.all(self.connection.get()).await?;
            rows.iter().map(|row| self.record(row)).collect()
        })
    }

    fn stream_version<'a>(
        &'a self,
        stream_id: &'a str,
    ) -> BoxFuture<'a, Result<Option<i64>, EventStoreError>> {
        Box::pin(async move { Ok(Self::current_version(self.connection.get(), stream_id).await?) })
    }

    fn read_all(
        &self,
        options: ReadAllOptions,
    ) -> BoxFuture<'_, Result<Vec<RecordedEvent>, EventStoreError>> {
        Box::pin(async move {
            let types: Vec<&'static str> = self.registry.types().into_iter().collect();
            if options.limit <= 0 || types.is_empty() {
                return Ok(Vec::new());
            }
            let position: Ev::Column = column::<Ev>("position")?;
            let mut query = Ev::find().filter(column::<Ev>("event_type")?.is_in(types));
            if let Some(after) = options.after_position {
                query = query.filter(position.gt(after));
            }
            let rows: Vec<Ev::Model> = query
                .order_by(position, Order::Asc)
                .limit(u64::try_from(options.limit).unwrap_or_default())
                .all(self.connection.get())
                .await?;
            rows.iter().map(|row| self.record(row)).collect()
        })
    }

    fn subscribe_all(&self, options: SubscribeOptions) -> Subscription<'_> {
        Subscription::polling(self, options)
    }

    fn save_snapshot<'a>(
        &'a self,
        stream_id: &'a str,
        version: i64,
        state: Map<String, Json>,
    ) -> BoxFuture<'a, Result<(), EventStoreError>> {
        Box::pin(async move {
            let snapshots: &Arc<dyn SnapshotTable> = self.require_snapshots()?;
            let transaction: DatabaseTransaction = self.connection.get().begin().await?;
            snapshots
                .save(
                    &transaction,
                    Snapshot {
                        stream_id: stream_id.to_owned(),
                        version,
                        state,
                    },
                    &self.uuid_factory,
                    (self.clock)(),
                )
                .await?;
            transaction.commit().await?;
            Ok(())
        })
    }

    fn load_snapshot<'a>(
        &'a self,
        stream_id: &'a str,
    ) -> BoxFuture<'a, Result<Option<Snapshot>, EventStoreError>> {
        Box::pin(async move {
            let snapshots: &Arc<dyn SnapshotTable> = self.require_snapshots()?;
            let transaction: DatabaseTransaction = self.connection.get().begin().await?;
            let snapshot: Option<Snapshot> = snapshots.load(&transaction, stream_id).await?;
            transaction.commit().await?;
            Ok(snapshot)
        })
    }
}
