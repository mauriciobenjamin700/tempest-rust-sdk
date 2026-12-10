//! Inbound webhooks: record raw, answer `200`, process once, give up
//! eventually. The port of `tempest_fastapi_sdk.db.webhook_inbox`.
//!
//! A provider retries a delivery until it sees a `2xx`, and the same event
//! can arrive more than once. The inbox is the consumer-side mirror of the
//! [outbox](crate::db::outbox):
//!
//! 1. **record**: the route writes the raw event keyed by
//!    `(provider, external_id)` and answers `200`; a repeated delivery
//!    records nothing and still answers `200`;
//! 2. **claim**: one conditional `UPDATE` moves the row from `received` to
//!    `processing`, so two workers cannot both win;
//! 3. **process**: the handler runs in a transaction that also marks the
//!    row `processed`; a failure puts it back with exponential backoff, and
//!    once `attempts` reaches `max_attempts` the row is `failed` for good.

use std::fmt;
use std::marker::PhantomData;
use std::num::NonZeroU32;
use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, TimeDelta, Utc};
use sea_orm::sea_query::{Expr, ExprTrait, Index, IndexCreateStatement, OnConflict};
use sea_orm::{
    ActiveModelBehavior, ActiveModelTrait, ColumnTrait, Condition, DatabaseConnection,
    DatabaseTransaction, EntityTrait, IntoActiveModel, QueryFilter, QueryOrder, QuerySelect,
    TransactionTrait,
};
use serde_json::Value as Json;
use uuid::Uuid;

use crate::core::{BoxError, BoxFuture, UtcClock};
use crate::db::model::{TempestModel, read_column, set_column, utc_now};
use crate::db::repository::column_named;
use crate::exceptions::AppError;

/// Processing attempts a recorded event gets before it is `failed`.
pub const DEFAULT_WEBHOOK_MAX_ATTEMPTS: u32 = 5;

/// Base of the exponential backoff between attempts (`base * 2 ** (n - 1)`
/// seconds): one minute, then two, four, eight.
pub const DEFAULT_WEBHOOK_BACKOFF_SECONDS: f64 = 60.0;

/// `last_error` written by [`WebhookInbox::reclaim_stale`] when it gives up.
pub const STALE_WEBHOOK_ERROR: &str =
    "The worker stopped responding while processing this event, and the attempt budget is spent.";

/// How much of a handler's error message is kept in `last_error`.
const ERROR_MAX_LENGTH: usize = 2000;

/// Lifecycle of a recorded webhook event.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum WebhookEventStatusEnum {
    /// `"received"`: waiting for (another) processing attempt.
    Received,
    /// `"processing"`: claimed by a worker.
    Processing,
    /// `"processed"`: the handler's transaction committed.
    Processed,
    /// `"failed"`: the attempt budget is spent.
    Failed,
}

impl WebhookEventStatusEnum {
    /// The Python value.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Received => "received",
            Self::Processing => "processing",
            Self::Processed => "processed",
            Self::Failed => "failed",
        }
    }
}

impl fmt::Display for WebhookEventStatusEnum {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// A webhook inbox table: the port of `BaseWebhookEventModel`.
///
/// Implemented by `#[model(..., webhook_event)]`, which adds `provider`,
/// `external_id`, `event_type`, `payload`, `status`, `attempts`,
/// `max_attempts`, `available_at`, `started_at`, `processed_at` and
/// `last_error`. Create [`webhook_event_indexes`] with the table.
pub trait BaseWebhookEventModel: TempestModel {}

/// The unique constraint of `BaseWebhookEventModel`:
/// `UNIQUE (provider, external_id)`, named as the Python naming convention
/// names it (`uq_<table>_provider_external_id`). Without it a repeated
/// delivery is recorded twice.
#[must_use]
pub fn webhook_event_indexes<E: BaseWebhookEventModel>() -> Vec<IndexCreateStatement> {
    let table: &str = E::default().table_name();
    let mut index: IndexCreateStatement = Index::create();
    index
        .name(format!("uq_{table}_provider_external_id"))
        .table(E::default())
        .unique();
    for name in ["provider", "external_id"] {
        if let Some(column) = column_named::<E>(name) {
            index.col(column);
        }
    }
    vec![index]
}

/// What one [`WebhookInbox::drain_once`] did, by event id.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct InboxDrainReport {
    /// Handled and marked `processed`.
    pub processed: Vec<Uuid>,
    /// Failed (or went stale) and put back for another attempt.
    pub retrying: Vec<Uuid>,
    /// Out of attempts and marked `failed`.
    pub failed: Vec<Uuid>,
    /// Claimed by someone else first, or finished while the handler ran.
    pub skipped: Vec<Uuid>,
}

/// The handler of an event: runs inside the transaction that marks the row
/// `processed`, so its database effects commit with the mark.
pub type WebhookHandler<M> = Arc<
    dyn for<'t> Fn(M, &'t DatabaseTransaction) -> BoxFuture<'t, Result<(), BoxError>> + Send + Sync,
>;

/// The keyword arguments of [`WebhookInbox::new`].
///
/// Python's `max_attempts < 1` and negative `backoff_base_seconds` and
/// `stale_after` are `ValueError`s; here the first is a [`NonZeroU32`], the
/// last a [`Duration`], and a negative backoff counts as zero.
#[derive(Clone)]
pub struct WebhookInboxOptions {
    /// Attempt budget written on each recorded event.
    pub max_attempts: NonZeroU32,
    /// Base of the exponential backoff, in seconds.
    pub backoff_base_seconds: f64,
    /// How long a `processing` row may sit before the sweep reclaims it;
    /// `None` never reclaims. Default ten minutes.
    pub stale_after: Option<Duration>,
    /// "Now".
    pub clock: UtcClock,
}

impl Default for WebhookInboxOptions {
    fn default() -> Self {
        Self {
            max_attempts: NonZeroU32::new(DEFAULT_WEBHOOK_MAX_ATTEMPTS).unwrap_or(NonZeroU32::MIN),
            backoff_base_seconds: DEFAULT_WEBHOOK_BACKOFF_SECONDS,
            stale_after: Some(Duration::from_secs(600)),
            clock: Arc::new(utc_now),
        }
    }
}

impl fmt::Debug for WebhookInboxOptions {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("WebhookInboxOptions")
            .field("max_attempts", &self.max_attempts)
            .field("backoff_base_seconds", &self.backoff_base_seconds)
            .field("stale_after", &self.stale_after)
            .finish_non_exhaustive()
    }
}

/// Record, claim, process and retry inbound webhook events: the port of
/// `WebhookInbox`.
pub struct WebhookInbox<E: EntityTrait> {
    db: DatabaseConnection,
    options: WebhookInboxOptions,
    table: PhantomData<fn() -> E>,
}

impl<E: BaseWebhookEventModel> fmt::Debug for WebhookInbox<E> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("WebhookInbox")
            .field("model", &E::MODEL_NAME)
            .field("options", &self.options)
            .finish_non_exhaustive()
    }
}

/// `text` cut to its first `limit` characters.
fn truncated(text: &str, limit: usize) -> String {
    text.chars().take(limit).collect()
}

impl<E> WebhookInbox<E>
where
    E: BaseWebhookEventModel,
    E::Model: IntoActiveModel<E::ActiveModel> + Send + Sync,
    E::ActiveModel: ActiveModelTrait<Entity = E> + ActiveModelBehavior + Send,
{
    /// An inbox over the table `E`.
    #[must_use]
    pub fn new(db: DatabaseConnection, options: WebhookInboxOptions) -> Self {
        Self {
            db,
            options,
            table: PhantomData,
        }
    }

    /// The column of `E` named `name`.
    fn column(name: &str) -> Result<E::Column, AppError> {
        column_named::<E>(name).ok_or_else(|| {
            tracing::error!(
                model = E::MODEL_NAME,
                column = name,
                "webhook column missing"
            );
            AppError::default()
        })
    }

    /// "Now".
    fn now(&self) -> DateTime<Utc> {
        (self.options.clock)()
    }

    /// `status = <status>`.
    fn status_is(status: WebhookEventStatusEnum) -> Result<Condition, AppError> {
        Ok(Condition::all().add(Self::column("status")?.eq(status.as_str())))
    }

    /// Record a delivered event, once per `(provider, external_id)`.
    ///
    /// Returns the new row's id, or `None` when the event was already
    /// recorded: answer the provider `200` either way.
    ///
    /// # Errors
    ///
    /// A `500` for an empty `provider` or `external_id` (Python's
    /// `ValueError`), or when the database fails.
    pub async fn record(
        &self,
        provider: &str,
        external_id: &str,
        event_type: &str,
        payload: Json,
    ) -> Result<Option<Uuid>, AppError> {
        if provider.is_empty() || external_id.is_empty() {
            tracing::error!("provider and external_id must not be empty");
            return Err(AppError::default());
        }
        let now: DateTime<Utc> = self.now();
        let id: Uuid = Uuid::new_v4();
        let mut active: E::ActiveModel = <E::ActiveModel as ActiveModelTrait>::default();
        active.set(E::id_column(), id.into());
        active.set(E::is_active_column(), true.into());
        active.set(E::created_at_column(), now.into());
        active.set(E::updated_at_column(), now.into());
        set_column::<E, _>(&mut active, "provider", provider.to_owned());
        set_column::<E, _>(&mut active, "external_id", external_id.to_owned());
        set_column::<E, _>(&mut active, "event_type", event_type.to_owned());
        set_column::<E, _>(&mut active, "payload", payload);
        set_column::<E, _>(
            &mut active,
            "status",
            WebhookEventStatusEnum::Received.as_str(),
        );
        set_column::<E, _>(&mut active, "attempts", 0_i32);
        let budget: i32 = i32::try_from(self.options.max_attempts.get()).unwrap_or(i32::MAX);
        set_column::<E, _>(&mut active, "max_attempts", budget);
        set_column::<E, _>(&mut active, "available_at", now);
        let conflict: OnConflict =
            OnConflict::columns([Self::column("provider")?, Self::column("external_id")?])
                .do_nothing()
                .to_owned();
        let inserted: Vec<E::Model> = E::insert_many([active])
            .on_conflict(conflict)
            .exec_with_returning(&self.db)
            .await?;
        Ok(inserted.first().map(|_| id))
    }

    /// The event with this id, if any.
    ///
    /// # Errors
    ///
    /// A `500` when the database fails.
    pub async fn get(&self, event_id: Uuid) -> Result<Option<E::Model>, AppError> {
        Ok(E::find()
            .filter(E::id_column().eq(event_id))
            .one(&self.db)
            .await?)
    }

    /// Move a due `received` event to `processing` and count the attempt;
    /// `None` when it is not there, not due, or someone else claimed it.
    ///
    /// # Errors
    ///
    /// A `500` when the database fails.
    pub async fn claim(&self, event_id: Uuid) -> Result<Option<E::Model>, AppError> {
        let now: DateTime<Utc> = self.now();
        let attempts: E::Column = Self::column("attempts")?;
        let claimed = E::update_many()
            .filter(E::id_column().eq(event_id))
            .filter(Self::status_is(WebhookEventStatusEnum::Received)?)
            .filter(Self::column("available_at")?.lte(now))
            .col_expr(
                Self::column("status")?,
                Expr::value(WebhookEventStatusEnum::Processing.as_str()),
            )
            .col_expr(Self::column("started_at")?, Expr::value(now))
            .col_expr(attempts, Expr::col(attempts).add(1))
            .exec(&self.db)
            .await?;
        if claimed.rows_affected == 0 {
            return Ok(None);
        }
        self.get(event_id).await
    }

    /// Record a failed attempt of a `processing` event: `failed` once its
    /// budget is spent, otherwise back to `received` after the backoff.
    /// `None` when the event is not `processing`.
    ///
    /// # Errors
    ///
    /// A `500` when the database fails.
    pub async fn fail(
        &self,
        event_id: Uuid,
        error: &str,
    ) -> Result<Option<WebhookEventStatusEnum>, AppError> {
        let message: String = truncated(error, ERROR_MAX_LENGTH);
        let processing: Condition = Self::status_is(WebhookEventStatusEnum::Processing)?;
        let given_up: Vec<E::Model> = E::update_many()
            .filter(E::id_column().eq(event_id))
            .filter(processing.clone())
            .filter(
                Expr::col(Self::column("attempts")?).gte(Expr::col(Self::column("max_attempts")?)),
            )
            .col_expr(
                Self::column("status")?,
                Expr::value(WebhookEventStatusEnum::Failed.as_str()),
            )
            .col_expr(Self::column("last_error")?, Expr::value(message.clone()))
            .exec_with_returning(&self.db)
            .await?;
        if !given_up.is_empty() {
            tracing::error!(%event_id, error = message, "webhook event exhausted its attempts, marking FAILED");
            return Ok(Some(WebhookEventStatusEnum::Failed));
        }
        let readmitted: Vec<E::Model> = E::update_many()
            .filter(E::id_column().eq(event_id))
            .filter(processing)
            .col_expr(
                Self::column("status")?,
                Expr::value(WebhookEventStatusEnum::Received.as_str()),
            )
            .col_expr(
                Self::column("started_at")?,
                Expr::value(Option::<DateTime<Utc>>::None),
            )
            .col_expr(Self::column("last_error")?, Expr::value(message.clone()))
            .exec_with_returning(&self.db)
            .await?;
        let Some(row) = readmitted.first() else {
            return Ok(None);
        };
        let attempts: i32 = read_column::<E, i32>(row, "attempts").unwrap_or_default();
        let exponent: i32 = Ord::max(attempts - 1, 0);
        let delay: f64 = self.options.backoff_base_seconds.max(0.0) * 2_f64.powi(exponent);
        let wait: TimeDelta =
            TimeDelta::from_std(Duration::try_from_secs_f64(delay).unwrap_or(Duration::MAX))
                .unwrap_or(TimeDelta::MAX);
        let available_at: DateTime<Utc> = self
            .now()
            .checked_add_signed(wait)
            .unwrap_or(DateTime::<Utc>::MAX_UTC);
        E::update_many()
            .filter(E::id_column().eq(event_id))
            .col_expr(Self::column("available_at")?, Expr::value(available_at))
            .exec(&self.db)
            .await?;
        tracing::warn!(%event_id, attempts, delay, error = message, "webhook event failed, will retry");
        Ok(Some(WebhookEventStatusEnum::Received))
    }

    /// Claim and handle one event: `processed`, `received` (retry),
    /// `failed`, or `None` when it could not be claimed or left
    /// `processing` while the handler ran (its transaction is rolled back).
    ///
    /// A handler error is recorded with [`fail`](Self::fail), as its
    /// `Display` text.
    ///
    /// # Errors
    ///
    /// A `500` when the database fails.
    pub async fn process(
        &self,
        event_id: Uuid,
        handler: &WebhookHandler<E::Model>,
    ) -> Result<Option<WebhookEventStatusEnum>, AppError> {
        let Some(event) = self.claim(event_id).await? else {
            return Ok(None);
        };
        let transaction: DatabaseTransaction = self.db.begin().await?;
        if let Err(error) = handler(event, &transaction).await {
            transaction.rollback().await?;
            return self.fail(event_id, &error.to_string()).await;
        }
        let marked = E::update_many()
            .filter(E::id_column().eq(event_id))
            .filter(Self::status_is(WebhookEventStatusEnum::Processing)?)
            .col_expr(
                Self::column("status")?,
                Expr::value(WebhookEventStatusEnum::Processed.as_str()),
            )
            .col_expr(Self::column("processed_at")?, Expr::value(self.now()))
            .col_expr(
                Self::column("last_error")?,
                Expr::value(Option::<String>::None),
            )
            .exec(&transaction)
            .await?;
        if marked.rows_affected == 0 {
            transaction.rollback().await?;
            tracing::warn!(%event_id, "webhook event left PROCESSING while its handler ran; the handler's transaction was rolled back");
            return Ok(None);
        }
        transaction.commit().await?;
        Ok(Some(WebhookEventStatusEnum::Processed))
    }

    /// The ids of the due `received` events, oldest first, at most `limit`.
    ///
    /// # Errors
    ///
    /// A `500` when the database fails.
    pub async fn due(&self, limit: u64) -> Result<Vec<Uuid>, AppError> {
        let rows: Vec<E::Model> = E::find()
            .filter(Self::status_is(WebhookEventStatusEnum::Received)?)
            .filter(Self::column("available_at")?.lte(self.now()))
            .order_by_asc(E::created_at_column())
            .limit(limit)
            .all(&self.db)
            .await?;
        Ok(rows
            .iter()
            .filter_map(|row| read_column::<E, Uuid>(row, "id"))
            .collect())
    }

    /// Put back the `processing` events older than `stale_after` (their
    /// worker died): `failed` with [`STALE_WEBHOOK_ERROR`] when out of
    /// attempts, `received` otherwise.
    ///
    /// # Errors
    ///
    /// A `500` when the database fails.
    pub async fn reclaim_stale(&self) -> Result<InboxDrainReport, AppError> {
        let mut report: InboxDrainReport = InboxDrainReport::default();
        let Some(stale_after) = self.options.stale_after else {
            return Ok(report);
        };
        let cutoff: DateTime<Utc> =
            self.now() - TimeDelta::from_std(stale_after).unwrap_or(TimeDelta::MAX);
        let stale = || -> Result<Condition, AppError> {
            Ok(Self::status_is(WebhookEventStatusEnum::Processing)?
                .add(Self::column("started_at")?.lt(cutoff)))
        };
        let spent =
            Expr::col(Self::column("attempts")?).gte(Expr::col(Self::column("max_attempts")?));
        let left =
            Expr::col(Self::column("attempts")?).lt(Expr::col(Self::column("max_attempts")?));
        let ids = |rows: Vec<E::Model>| -> Vec<Uuid> {
            rows.iter()
                .filter_map(|row| read_column::<E, Uuid>(row, "id"))
                .collect()
        };
        report.failed = ids(E::update_many()
            .filter(stale()?)
            .filter(spent)
            .col_expr(
                Self::column("status")?,
                Expr::value(WebhookEventStatusEnum::Failed.as_str()),
            )
            .col_expr(
                Self::column("last_error")?,
                Expr::value(STALE_WEBHOOK_ERROR),
            )
            .exec_with_returning(&self.db)
            .await?);
        report.retrying = ids(E::update_many()
            .filter(stale()?)
            .filter(left)
            .col_expr(
                Self::column("status")?,
                Expr::value(WebhookEventStatusEnum::Received.as_str()),
            )
            .col_expr(
                Self::column("started_at")?,
                Expr::value(Option::<DateTime<Utc>>::None),
            )
            .exec_with_returning(&self.db)
            .await?);
        if !report.failed.is_empty() || !report.retrying.is_empty() {
            tracing::warn!(
                readmitted = report.retrying.len(),
                failed = report.failed.len(),
                "reclaimed stale webhook events"
            );
        }
        Ok(report)
    }

    /// One sweep: reclaim stale claims, then process up to `limit` due
    /// events.
    ///
    /// # Errors
    ///
    /// A `500` when the database fails.
    pub async fn drain_once(
        &self,
        handler: &WebhookHandler<E::Model>,
        limit: u64,
    ) -> Result<InboxDrainReport, AppError> {
        let mut report: InboxDrainReport = self.reclaim_stale().await?;
        for event_id in self.due(limit).await? {
            match self.process(event_id, handler).await? {
                Some(WebhookEventStatusEnum::Processed) => report.processed.push(event_id),
                Some(WebhookEventStatusEnum::Received) => report.retrying.push(event_id),
                Some(WebhookEventStatusEnum::Failed) => report.failed.push(event_id),
                _ => report.skipped.push(event_id),
            }
        }
        Ok(report)
    }
}
