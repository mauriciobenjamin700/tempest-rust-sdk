//! Projections: consume `$all` from a checkpoint into a read model. The
//! port of `tempest_fastapi_sdk.eventsourcing.projection`.
//!
//! Delivery is **at-least-once**: a crash after the handler ran and before
//! the checkpoint was saved replays that event, so handlers upsert by
//! `event_id` or by the version they hold.

use std::collections::HashMap;
use std::fmt;
use std::marker::PhantomData;
use std::num::NonZeroU64;
use std::sync::{Arc, Mutex, PoisonError};

use sea_orm::sea_query::Expr;
use sea_orm::{
    ActiveModelTrait, ColumnTrait, DatabaseConnection, DatabaseTransaction, QueryFilter,
    TransactionTrait,
};
use uuid::Uuid;

use super::events::{EventStoreError, RecordedEvent};
use super::models::BaseProjectionCheckpointModel;
use super::sql::Table;
use super::store::{EventStore, ReadAllOptions};
use crate::core::{BoxError, BoxFuture, UuidFactory};
use crate::db::errors::is_integrity_error;
use crate::db::model::{read_column, set_column, utc_now};
use crate::db::outbox::RunOptions;
use crate::db::repository::column_named;

/// Where a projection keeps the last `$all` position it processed:
/// Python's `CheckpointStore` protocol.
pub trait CheckpointStore: Send + Sync {
    /// The checkpoint of a projection, `None` before the first save.
    fn load<'a>(&'a self, name: &'a str) -> BoxFuture<'a, Result<Option<i64>, EventStoreError>>;

    /// Store the checkpoint of a projection.
    fn save<'a>(
        &'a self,
        name: &'a str,
        position: i64,
    ) -> BoxFuture<'a, Result<(), EventStoreError>>;
}

/// Checkpoints in memory, for tests and projections rebuilt at boot:
/// Python's `InMemoryCheckpointStore`.
#[derive(Debug, Default)]
pub struct InMemoryCheckpointStore {
    positions: Mutex<HashMap<String, i64>>,
}

impl InMemoryCheckpointStore {
    /// An empty store.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Every checkpoint: Python's `positions`.
    #[must_use]
    pub fn positions(&self) -> HashMap<String, i64> {
        self.positions
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

impl CheckpointStore for InMemoryCheckpointStore {
    fn load<'a>(&'a self, name: &'a str) -> BoxFuture<'a, Result<Option<i64>, EventStoreError>> {
        let position: Option<i64> = self
            .positions
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(name)
            .copied();
        Box::pin(async move { Ok(position) })
    }

    fn save<'a>(
        &'a self,
        name: &'a str,
        position: i64,
    ) -> BoxFuture<'a, Result<(), EventStoreError>> {
        self.positions
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(name.to_owned(), position);
        Box::pin(async { Ok(()) })
    }
}

/// Checkpoints in a `#[model(..., projection_checkpoint)]` table: Python's
/// `SqlCheckpointStore`. Each call runs in its own transaction.
pub struct SqlCheckpointStore<Cp> {
    db: DatabaseConnection,
    uuid_factory: UuidFactory,
    table: PhantomData<fn() -> Cp>,
}

impl<Cp> fmt::Debug for SqlCheckpointStore<Cp> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("SqlCheckpointStore")
            .finish_non_exhaustive()
    }
}

impl<Cp: BaseProjectionCheckpointModel + Table> SqlCheckpointStore<Cp> {
    /// A store over the table `Cp`.
    #[must_use]
    pub fn new(db: DatabaseConnection) -> Self {
        Self {
            db,
            uuid_factory: Arc::new(Uuid::new_v4),
            table: PhantomData,
        }
    }

    /// The id of a new checkpoint row.
    #[must_use]
    pub fn with_uuid_factory(mut self, uuid_factory: UuidFactory) -> Self {
        self.uuid_factory = uuid_factory;
        self
    }

    /// `UPDATE` the checkpoint row and return how many rows matched.
    async fn update(
        transaction: &DatabaseTransaction,
        name: &str,
        position: i64,
    ) -> Result<u64, EventStoreError> {
        let (Some(name_column), Some(position_column)) =
            (column_named::<Cp>("name"), column_named::<Cp>("position"))
        else {
            return Ok(0);
        };
        Ok(Cp::update_many()
            .col_expr(position_column, Expr::value(position))
            .col_expr(Cp::updated_at_column(), Expr::value(utc_now()))
            .filter(name_column.eq(name))
            .exec(transaction)
            .await?
            .rows_affected)
    }
}

impl<Cp: BaseProjectionCheckpointModel + Table> CheckpointStore for SqlCheckpointStore<Cp> {
    fn load<'a>(&'a self, name: &'a str) -> BoxFuture<'a, Result<Option<i64>, EventStoreError>> {
        Box::pin(async move {
            let Some(name_column) = column_named::<Cp>("name") else {
                return Ok(None);
            };
            let row: Option<Cp::Model> = Cp::find()
                .filter(name_column.eq(name))
                .one(&self.db)
                .await?;
            Ok(row.and_then(|row| read_column::<Cp, i64>(&row, "position")))
        })
    }

    fn save<'a>(
        &'a self,
        name: &'a str,
        position: i64,
    ) -> BoxFuture<'a, Result<(), EventStoreError>> {
        Box::pin(async move {
            let transaction: DatabaseTransaction = self.db.begin().await?;
            if Self::update(&transaction, name, position).await? == 0 {
                let mut row: Cp::ActiveModel = <Cp::ActiveModel as ActiveModelTrait>::default();
                row.set(Cp::id_column(), (self.uuid_factory)().into());
                set_column::<Cp, _>(&mut row, "name", name.to_owned());
                set_column::<Cp, _>(&mut row, "position", position);
                let savepoint: DatabaseTransaction = transaction.begin().await?;
                match row.insert(&savepoint).await {
                    Ok(_) => savepoint.commit().await?,
                    Err(error) if is_integrity_error(&error) => {
                        savepoint.rollback().await?;
                        Self::update(&transaction, name, position).await?;
                    }
                    Err(error) => return Err(error.into()),
                }
            }
            transaction.commit().await?;
            Ok(())
        })
    }
}

/// Applies one event to the read model: Python's `handler`. `Err` stops
/// the batch at that event.
pub type ProjectionHandler =
    Arc<dyn Fn(RecordedEvent) -> BoxFuture<'static, Result<(), BoxError>> + Send + Sync>;

/// Options of [`ProjectionRunner`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProjectionRunnerOptions {
    /// Events read per batch. Python's `batch_size <= 0` `ValueError` is
    /// a [`NonZeroU64`].
    pub batch_size: NonZeroU64,
}

impl Default for ProjectionRunnerOptions {
    fn default() -> Self {
        Self {
            batch_size: NonZeroU64::new(100).unwrap_or(NonZeroU64::MIN),
        }
    }
}

/// Feeds a projection handler from `$all`, keeping its checkpoint:
/// Python's `ProjectionRunner`.
pub struct ProjectionRunner<'s> {
    store: &'s dyn EventStore,
    name: String,
    handler: ProjectionHandler,
    checkpoints: Arc<dyn CheckpointStore>,
    options: ProjectionRunnerOptions,
}

impl fmt::Debug for ProjectionRunner<'_> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ProjectionRunner")
            .field("name", &self.name)
            .field("options", &self.options)
            .finish_non_exhaustive()
    }
}

impl<'s> ProjectionRunner<'s> {
    /// A runner of the projection `name`.
    #[must_use]
    pub fn new(
        store: &'s dyn EventStore,
        name: impl Into<String>,
        handler: ProjectionHandler,
        checkpoints: Arc<dyn CheckpointStore>,
        options: ProjectionRunnerOptions,
    ) -> Self {
        Self {
            store,
            name: name.into(),
            handler,
            checkpoints,
            options,
        }
    }

    /// The projection name, the checkpoint key.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Process one batch after the checkpoint and return how many events
    /// the handler processed.
    ///
    /// The checkpoint is saved after the batch or, when the handler fails,
    /// at the last event it finished, so the failed event is the first one
    /// of the next run.
    ///
    /// # Errors
    ///
    /// [`EventStoreError::Handler`] with the handler's error, after the
    /// checkpoint was saved; the store's error.
    pub async fn run_once(&self) -> Result<u64, EventStoreError> {
        let mut position: Option<i64> = self.checkpoints.load(&self.name).await?;
        let batch: Vec<RecordedEvent> = self
            .store
            .read_all(ReadAllOptions {
                after_position: position,
                limit: i64::try_from(self.options.batch_size.get()).unwrap_or(i64::MAX),
            })
            .await?;
        let mut processed: u64 = 0;
        let mut failure: Option<BoxError> = None;
        for event in batch {
            let at: i64 = event.position;
            if let Err(error) = (self.handler)(event).await {
                failure = Some(error);
                break;
            }
            position = Some(at);
            processed += 1;
        }
        if processed > 0
            && let Some(position) = position
        {
            self.checkpoints.save(&self.name, position).await?;
        }
        match failure {
            Some(error) => Err(EventStoreError::Handler(error)),
            None => Ok(processed),
        }
    }

    /// Loop [`run_once`](Self::run_once) until the stop event is set. A
    /// failed batch is logged and retried after `poll_interval`; a batch
    /// smaller than `batch_size` sleeps `poll_interval`.
    pub async fn run(&self, options: RunOptions) {
        while !options.stopped() {
            let processed: u64 = self.run_once().await.unwrap_or_else(|error| {
                tracing::error!(projection = self.name, error = %error, "projection failed; retrying");
                0
            });
            if processed < self.options.batch_size.get() {
                tokio::time::sleep(options.poll_interval).await;
            }
        }
    }
}
