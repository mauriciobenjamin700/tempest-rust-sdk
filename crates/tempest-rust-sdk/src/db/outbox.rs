//! Transactional outbox: persist events in the same transaction as the
//! write. The port of `tempest_fastapi_sdk.db.outbox` and of
//! `BaseRepository.save_with_outbox`.
//!
//! Writing a row **and** publishing an event as two operations loses the
//! event when the process dies between them, or publishes a phantom one.
//! The outbox writes the business row and an outbox row in one
//! transaction; [`OutboxRelay`] later publishes the pending rows and marks
//! them sent. Delivery is **at-least-once**: consumers deduplicate by the
//! event id.

use std::fmt;
use std::marker::PhantomData;
use std::num::NonZeroU64;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use chrono::{DateTime, TimeDelta, Utc};
use sea_orm::sea_query::{LockBehavior, LockType};
use sea_orm::{
    ActiveModelBehavior, ActiveModelTrait, ColumnTrait, ConnectionTrait, DatabaseBackend,
    DatabaseConnection, DatabaseTransaction, EntityTrait, IntoActiveModel, ModelTrait, Order,
    QueryFilter, QueryOrder, QuerySelect, TransactionTrait,
};
use serde_json::Value as Json;

use crate::core::{BoxError, BoxFuture, UtcClock};
use crate::db::model::{TempestModel, read_column, set_column, utc_now};
use crate::db::repository::{BaseRepository, column_named};
use crate::exceptions::AppError;

/// Lifecycle of an outbox event.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum OutboxStatusEnum {
    /// Written, not yet published. The relay picks these.
    Pending,
    /// Published to the broker.
    Sent,
    /// Exhausted `max_attempts`; kept for inspection, never retried again.
    Failed,
}

impl OutboxStatusEnum {
    /// The stored value: `pending`, `sent` or `failed`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Sent => "sent",
            Self::Failed => "failed",
        }
    }
}

impl fmt::Display for OutboxStatusEnum {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// Options of [`BaseOutboxModel::new_event`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NewEventOptions {
    /// Attempt budget before the row fails.
    pub max_attempts: i32,
}

impl Default for NewEventOptions {
    fn default() -> Self {
        Self { max_attempts: 5 }
    }
}

/// An outbox table, one row per event awaiting publication: the port of
/// `BaseOutboxModel`.
///
/// Implemented by `#[model(..., outbox)]`, which adds `topic`, `payload`,
/// `status`, `attempts`, `max_attempts`, `available_at`, `sent_at` and
/// `last_error`.
pub trait BaseOutboxModel: TempestModel {
    /// A fresh pending row: Python's `new_event`. The `id` is drawn on
    /// insert; `available_at` is now.
    #[must_use]
    fn new_event(topic: &str, payload: Json, options: NewEventOptions) -> Self::ActiveModel {
        let mut active: Self::ActiveModel = <Self::ActiveModel as ActiveModelTrait>::default();
        set_column::<Self, _>(&mut active, "topic", topic.to_owned());
        set_column::<Self, _>(&mut active, "payload", payload);
        set_column::<Self, _>(&mut active, "status", OutboxStatusEnum::Pending.as_str());
        set_column::<Self, _>(&mut active, "attempts", 0_i32);
        set_column::<Self, _>(&mut active, "max_attempts", options.max_attempts);
        set_column::<Self, _>(&mut active, "available_at", utc_now());
        active
    }
}

impl<E, C> BaseRepository<'_, E, C>
where
    E: TempestModel,
    E::Model: IntoActiveModel<E::ActiveModel> + Send + Sync,
    E::ActiveModel: ActiveModelTrait<Entity = E> + ActiveModelBehavior + Send,
    C: ConnectionTrait + TransactionTrait<Transaction = DatabaseTransaction>,
{
    /// Insert `model` and an outbox `event` in one transaction: the write
    /// half of the outbox pattern.
    ///
    /// # Errors
    ///
    /// The create conflict error when a constraint is broken; then neither
    /// row is written.
    pub async fn save_with_outbox<O>(
        &self,
        model: E::ActiveModel,
        event: O::ActiveModel,
    ) -> Result<E::Model, AppError>
    where
        O: BaseOutboxModel,
        O::Model: IntoActiveModel<O::ActiveModel> + Send + Sync,
        O::ActiveModel: ActiveModelTrait<Entity = O> + ActiveModelBehavior + Send,
    {
        let model: E::ActiveModel = self.stamp_tenant(model);
        let transaction: DatabaseTransaction = self.connection().begin().await?;
        let stored: E::Model = model.insert(&transaction).await.map_err(|error| {
            Self::write_error(error, "save_with_outbox", self.create_conflict())
        })?;
        event.insert(&transaction).await.map_err(|error| {
            Self::write_error(error, "save_with_outbox", self.create_conflict())
        })?;
        transaction.commit().await?;
        Ok(stored)
    }
}

/// Publishes one outbox row: Python's `publish` callable. `Err` is a
/// failure; the row is retried with backoff.
pub type OutboxPublish<M> =
    Arc<dyn Fn(M) -> BoxFuture<'static, Result<(), BoxError>> + Send + Sync>;

/// Options of [`OutboxRelay`]: the keyword arguments of the Python
/// constructor, plus the clock.
#[derive(Clone)]
pub struct OutboxRelayOptions {
    /// Most rows drained per [`OutboxRelay::drain_once`].
    pub batch_size: NonZeroU64,
    /// Base of the exponential backoff: `base * 2 ** (attempts - 1)`
    /// seconds.
    pub backoff_base_seconds: f64,
    /// "Now", for `available_at` and `sent_at`.
    pub clock: UtcClock,
}

impl Default for OutboxRelayOptions {
    fn default() -> Self {
        Self {
            batch_size: NonZeroU64::new(100).unwrap_or(NonZeroU64::MIN),
            backoff_base_seconds: 2.0,
            clock: Arc::new(utc_now),
        }
    }
}

impl fmt::Debug for OutboxRelayOptions {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("OutboxRelayOptions")
            .field("batch_size", &self.batch_size)
            .field("backoff_base_seconds", &self.backoff_base_seconds)
            .finish_non_exhaustive()
    }
}

/// How a polling loop ([`OutboxRelay::run`],
/// [`ProjectionRunner::run`](crate::eventsourcing::ProjectionRunner::run))
/// waits and stops.
#[derive(Debug, Clone)]
pub struct RunOptions {
    /// How long to sleep when idle.
    pub poll_interval: Duration,
    /// When set, the loop exits after the current batch: Python's
    /// `asyncio.Event`. `None` runs until the task is dropped.
    pub stop_event: Option<Arc<AtomicBool>>,
}

impl Default for RunOptions {
    fn default() -> Self {
        Self {
            poll_interval: Duration::from_secs(1),
            stop_event: None,
        }
    }
}

impl RunOptions {
    /// Whether the stop event is set.
    pub(crate) fn stopped(&self) -> bool {
        self.stop_event
            .as_ref()
            .is_some_and(|stop| stop.load(Ordering::SeqCst))
    }
}

/// Drains pending outbox rows and publishes them through a callable: the
/// port of `OutboxRelay`.
///
/// On PostgreSQL the batch is locked with `FOR UPDATE SKIP LOCKED`, so
/// several relays run side by side; SQLite has no row lock and takes a
/// plain `SELECT`, fine for one worker. Each event is published inside the
/// drain's transaction and marked `sent` only when it commits, so a drain
/// interrupted after a publish publishes again.
pub struct OutboxRelay<O: EntityTrait> {
    db: DatabaseConnection,
    publish: OutboxPublish<<O as EntityTrait>::Model>,
    options: OutboxRelayOptions,
    table: PhantomData<fn() -> O>,
}

impl<O: BaseOutboxModel> fmt::Debug for OutboxRelay<O> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("OutboxRelay")
            .field("model", &O::MODEL_NAME)
            .field("options", &self.options)
            .finish_non_exhaustive()
    }
}

impl<O> OutboxRelay<O>
where
    O: BaseOutboxModel,
    O::Model: IntoActiveModel<O::ActiveModel> + Send + Sync,
    O::ActiveModel: ActiveModelTrait<Entity = O> + ActiveModelBehavior + Send,
{
    /// A relay over the outbox table `O`. Python's `batch_size <= 0`
    /// `ValueError` is a [`NonZeroU64`]; a `publish` of the wrong arity
    /// does not compile.
    #[must_use]
    pub fn new(
        db: DatabaseConnection,
        publish: OutboxPublish<O::Model>,
        options: OutboxRelayOptions,
    ) -> Self {
        Self {
            db,
            publish,
            options,
            table: PhantomData,
        }
    }

    /// The column of `O` named `name`.
    fn column(name: &str) -> Result<O::Column, AppError> {
        column_named::<O>(name).ok_or_else(|| {
            tracing::error!(
                model = O::MODEL_NAME,
                column = name,
                "outbox column missing"
            );
            AppError::default()
        })
    }

    /// Publish one batch of due pending events and return how many were
    /// published.
    ///
    /// Selects up to `batch_size` rows that are `pending` and due,
    /// oldest `available_at` first, publishes each and marks it `sent`;
    /// on failure increments `attempts`, records the error and either
    /// reschedules it with backoff or marks it `failed` once the budget is
    /// spent. All in one transaction.
    ///
    /// # Errors
    ///
    /// A `500` when the database fails; a publish failure is not an error.
    pub async fn drain_once(&self) -> Result<u64, AppError> {
        let transaction: DatabaseTransaction = self.db.begin().await?;
        let now: DateTime<Utc> = (self.options.clock)();
        let available_at: O::Column = Self::column("available_at")?;
        let mut query = O::find()
            .filter(Self::column("status")?.eq(OutboxStatusEnum::Pending.as_str()))
            .filter(available_at.lte(now))
            .order_by(available_at, Order::Asc)
            .limit(self.options.batch_size.get());
        if transaction.get_database_backend() != DatabaseBackend::Sqlite {
            query = query.lock_with_behavior(LockType::Update, LockBehavior::SkipLocked);
        }
        let events: Vec<O::Model> = query.all(&transaction).await?;
        let mut published: u64 = 0;
        for event in events {
            let outcome: Result<(), BoxError> = (self.publish)(event.clone()).await;
            let mut active: O::ActiveModel = event.clone().into_active_model();
            match outcome {
                Ok(()) => {
                    set_column::<O, _>(&mut active, "status", OutboxStatusEnum::Sent.as_str());
                    set_column::<O, _>(&mut active, "sent_at", (self.options.clock)());
                    published += 1;
                }
                Err(error) => self.mark_failure(&event, &mut active, &*error),
            }
            active.update(&transaction).await?;
        }
        transaction.commit().await?;
        Ok(published)
    }

    /// Record a publish failure and reschedule or fail the event.
    fn mark_failure(
        &self,
        event: &O::Model,
        active: &mut O::ActiveModel,
        error: &(dyn std::error::Error + Send + Sync),
    ) {
        let attempts: i32 = read_column::<O, i32>(event, "attempts").unwrap_or(0) + 1;
        let max_attempts: i32 = read_column::<O, i32>(event, "max_attempts").unwrap_or(0);
        let id: String = crate::db::values::python_json(
            &event.get(O::id_column()),
            crate::db::values::DatetimeText::Str,
        )
        .to_string();
        set_column::<O, _>(active, "attempts", attempts);
        set_column::<O, _>(active, "last_error", error.to_string());
        if attempts >= max_attempts {
            set_column::<O, _>(active, "status", OutboxStatusEnum::Failed.as_str());
            tracing::error!(
                event = id,
                max_attempts,
                error = %error,
                "outbox event exhausted its attempts, marking FAILED"
            );
            return;
        }
        let delay: f64 = self.options.backoff_base_seconds * 2_f64.powi(attempts - 1);
        set_column::<O, _>(
            active,
            "available_at",
            (self.options.clock)() + seconds(delay),
        );
        tracing::warn!(
            event = id,
            attempts,
            max_attempts,
            delay,
            error = %error,
            "outbox event publish failed, retrying"
        );
    }

    /// Loop [`drain_once`](Self::drain_once) until the stop event is set.
    ///
    /// Sleeps `poll_interval` only when the last drain published nothing,
    /// so a backlog clears fast. A failed drain is logged and counts as
    /// empty.
    pub async fn run(&self, options: RunOptions) {
        while !options.stopped() {
            let published: u64 = self.drain_once().await.unwrap_or_else(|error| {
                tracing::error!(error = %error, "outbox relay drain failed; backing off");
                0
            });
            if published == 0 {
                tokio::time::sleep(options.poll_interval).await;
            }
        }
    }
}

/// `value` seconds as a [`TimeDelta`], at microsecond precision like
/// Python's `timedelta(seconds=value)`.
fn seconds(value: f64) -> TimeDelta {
    #[expect(
        clippy::cast_possible_truncation,
        reason = "a backoff never comes near i64 microseconds"
    )]
    let micros: i64 = (value * 1_000_000.0).round() as i64;
    TimeDelta::microseconds(micros)
}
