//! What the AI cost, per subject, kept in a table you can query.
//!
//! `GenAiMetrics` answers "how is the fleet doing now";
//! this answers "which account burned the budget last month": one row per
//! paid call.
//!
//! - **A call the provider did not price writes no row.** No usage is not a
//!   free call.
//! - **The price is never stored.** The cost comes from the tokens when
//!   they are read, so correcting a price corrects the whole history.
//! - **Local inference is recorded by duration**, since it has no token
//!   bill.

use std::fmt;
use std::marker::PhantomData;
use std::num::NonZeroU64;

use chrono::{DateTime, NaiveDate, TimeDelta, Utc};
use sea_orm::sea_query::{Expr, Func};
use sea_orm::{
    ActiveModelBehavior, ActiveModelTrait, ColumnTrait, DatabaseConnection, DbErr, IntoActiveModel,
    Order, QueryFilter, QueryOrder, QuerySelect, Select,
};
use serde::Serialize;
use uuid::Uuid;

use super::tokens::TokenUsage;
use crate::core::timing::round_to;
use crate::db::TempestModel;
use crate::db::model::{set_column, utc_now};
use crate::exceptions::AppError;

/// A usage table, one row per recorded call: Python's `BaseAIUsageModel`.
/// Implemented by `#[model(..., ai_usage)]`.
///
/// `created_at` is when the call happened, and what every aggregate buckets
/// on. The struct declares its own columns and the foreign key of
/// `subject_id`, if it wants one.
pub trait BaseAiUsageModel: TempestModel {
    /// The `subject_id` column.
    fn subject_id_column() -> Self::Column;
    /// The `service` column.
    fn service_column() -> Self::Column;
    /// The `input_tokens` column.
    fn input_tokens_column() -> Self::Column;
    /// The `output_tokens` column.
    fn output_tokens_column() -> Self::Column;
    /// The `total_tokens` column.
    fn total_tokens_column() -> Self::Column;
    /// The `duration_seconds` column.
    fn duration_seconds_column() -> Self::Column;
    /// The `cache_hit_tokens` column.
    fn cache_hit_tokens_column() -> Self::Column;
}

/// Why the usage store failed.
#[derive(Debug)]
#[non_exhaustive]
pub enum AiUsageError {
    /// An argument out of its domain: Python's `ValueError`, with the same
    /// message.
    Invalid(String),
    /// The database failed.
    Database(DbErr),
}

impl fmt::Display for AiUsageError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid(message) => formatter.write_str(message),
            Self::Database(error) => error.fmt(formatter),
        }
    }
}

impl std::error::Error for AiUsageError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Invalid(_) => None,
            Self::Database(error) => Some(error),
        }
    }
}

impl From<DbErr> for AiUsageError {
    fn from(error: DbErr) -> Self {
        Self::Database(error)
    }
}

impl From<AiUsageError> for AppError {
    /// A logged `500`, as the unhandled exception is in Python.
    fn from(error: AiUsageError) -> Self {
        match error {
            AiUsageError::Database(error) => error.into(),
            AiUsageError::Invalid(message) => {
                tracing::error!(error = %message, "ai usage call failed");
                Self::default()
            }
        }
    }
}

/// Where a window starts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UsageSince {
    /// At this instant, included.
    At(DateTime<Utc>),
    /// This long ago.
    Ago(TimeDelta),
}

impl From<DateTime<Utc>> for UsageSince {
    fn from(instant: DateTime<Utc>) -> Self {
        Self::At(instant)
    }
}

impl From<TimeDelta> for UsageSince {
    fn from(age: TimeDelta) -> Self {
        Self::Ago(age)
    }
}

impl UsageSince {
    /// The first instant of the window.
    fn instant(self) -> Result<DateTime<Utc>, AiUsageError> {
        match self {
            Self::At(instant) => Ok(instant),
            Self::Ago(age) => utc_now()
                .checked_sub_signed(age)
                .ok_or_else(|| AiUsageError::Invalid("date value out of range".to_owned())),
        }
    }
}

/// Which rows an aggregate reads.
///
/// Python's `subject_id=None` means every subject. Here there is no default:
/// a query is of one subject or, spelled out, of everyone, so an id that
/// went missing cannot widen a user's own report.
///
/// ```
/// use chrono::TimeDelta;
/// use tempest_rust_sdk::genai::UsageWindow;
/// use uuid::Uuid;
///
/// let mine = UsageWindow::subject(Uuid::new_v4()).since(TimeDelta::days(30));
/// let everything = UsageWindow::everyone();
/// assert_ne!(mine, everything);
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UsageWindow {
    since: Option<UsageSince>,
    subject_id: Option<Uuid>,
}

impl UsageWindow {
    /// The rows of one subject.
    #[must_use]
    pub const fn subject(subject_id: Uuid) -> Self {
        Self {
            since: None,
            subject_id: Some(subject_id),
        }
    }

    /// Every row, the ones billed to nobody included: an administrator's
    /// view.
    #[must_use]
    pub const fn everyone() -> Self {
        Self {
            since: None,
            subject_id: None,
        }
    }

    /// The window from `since` on. Without it, all of history.
    #[must_use]
    pub fn since(mut self, since: impl Into<UsageSince>) -> Self {
        self.since = Some(since.into());
        self
    }
}

/// What a window consumed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize)]
pub struct UsageTotals {
    /// Prompt tokens.
    pub input_tokens: i64,
    /// Generated tokens.
    pub output_tokens: i64,
    /// Billed tokens.
    pub total_tokens: i64,
    /// Seconds of local inference.
    pub duration_seconds: f64,
    /// Rows counted.
    pub calls: i64,
    /// The estimated spend, not rounded. `None` when no price is
    /// configured: "do not show a cost", not "it was free".
    pub cost: Option<f64>,
    /// Tokens read from a cached prefix, already part of `input_tokens`.
    pub cache_hit_tokens: i64,
}

/// One service's share of a window.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ServiceUsage {
    /// The capability.
    pub service: String,
    /// Tokens it spent.
    pub total_tokens: i64,
    /// Percentage of the window's tokens, to one decimal.
    pub share: f64,
}

/// One day of a window.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DailyUsage {
    /// The UTC day.
    pub day: NaiveDate,
    /// The capability, or `None` when the days are not split by service.
    pub service: Option<String>,
    /// Tokens spent that day.
    pub total_tokens: i64,
}

/// One subject's consumption in a window.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct SubjectUsage {
    /// Who; `None` for the calls billed to nobody.
    pub subject_id: Option<Uuid>,
    /// Tokens they spent.
    pub total_tokens: i64,
}

/// The prices of an [`AiUsageStore`], in the currency you report.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct AiUsageStoreOptions {
    /// Cost of 1000 prompt tokens.
    pub price_input_per_1k: f64,
    /// Cost of 1000 generated tokens.
    pub price_output_per_1k: f64,
    /// Cost of 1000 prompt tokens read from a cached prefix. `None` charges
    /// them as any other prompt token; `Some(0.0)` is a price, and makes
    /// them free.
    pub price_cache_hit_per_1k: Option<f64>,
}

/// The arguments of [`AiUsageStore::record`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordUsage {
    /// Who to bill; `None` for a call of the system.
    pub subject_id: Option<Uuid>,
    /// Which capability spent it.
    pub service: String,
    /// What the provider reported.
    pub usage: Option<TokenUsage>,
    /// Which model answered.
    pub model: Option<String>,
}

/// The arguments of [`AiUsageStore::record_duration`].
#[derive(Debug, Clone, PartialEq)]
pub struct RecordDuration {
    /// Who to attribute it to; `None` for a call of the system.
    pub subject_id: Option<Uuid>,
    /// Seconds the work took.
    pub seconds: f64,
    /// Which local model ran.
    pub model: Option<String>,
}

/// The keyword arguments of [`AiUsageStore::per_day`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PerDayOptions {
    /// Split each day by service. Default `true`.
    pub by_service: bool,
}

impl Default for PerDayOptions {
    fn default() -> Self {
        Self { by_service: true }
    }
}

/// The arguments of [`AiUsageStore::top_subjects`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TopSubjectsOptions {
    /// Where the window starts; `None` for all of history.
    pub since: Option<UsageSince>,
    /// How many subjects. Default `20`.
    pub limit: NonZeroU64,
}

impl Default for TopSubjectsOptions {
    fn default() -> Self {
        Self {
            since: None,
            limit: NonZeroU64::new(20).unwrap_or(NonZeroU64::MIN),
        }
    }
}

/// A count of the provider as the column keeps it.
fn token_column(tokens: u64) -> Result<i32, AiUsageError> {
    i32::try_from(tokens).map_err(|_| {
        AiUsageError::Invalid(format!("{tokens} tokens do not fit in the usage table"))
    })
}

/// Python's `tokens / 1000`.
#[expect(
    clippy::cast_precision_loss,
    reason = "Python divides as float; the counts are far below 2**53"
)]
fn thousands(tokens: i64) -> f64 {
    tokens as f64 / 1000.0
}

/// Python's `round(100 * tokens / total, 1)`.
#[expect(
    clippy::cast_precision_loss,
    reason = "Python divides as float; the counts are far below 2**53"
)]
fn share(tokens: i64, total: i64) -> f64 {
    if total == 0 {
        return 0.0;
    }
    round_to(tokens.saturating_mul(100) as f64 / total as f64, 1)
}

/// Record AI consumption and aggregate it: Python's `AIUsageStore`.
///
/// Every method takes one connection of the pool and commits on its own.
pub struct AiUsageStore<E> {
    db: DatabaseConnection,
    options: AiUsageStoreOptions,
    table: PhantomData<fn() -> E>,
}

impl<E: BaseAiUsageModel> fmt::Debug for AiUsageStore<E> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("AiUsageStore")
            .field("model", &E::MODEL_NAME)
            .field("options", &self.options)
            .finish_non_exhaustive()
    }
}

impl<E> AiUsageStore<E>
where
    E: BaseAiUsageModel,
    E::Model: IntoActiveModel<E::ActiveModel> + Send + Sync,
    E::ActiveModel: ActiveModelTrait<Entity = E> + ActiveModelBehavior + Send,
{
    /// A store over the table `E`.
    ///
    /// # Errors
    ///
    /// [`AiUsageError::Invalid`] for a price that is negative or not a
    /// number.
    pub fn new(db: DatabaseConnection, options: AiUsageStoreOptions) -> Result<Self, AiUsageError> {
        let prices: [f64; 3] = [
            options.price_input_per_1k,
            options.price_output_per_1k,
            options.price_cache_hit_per_1k.unwrap_or(0.0),
        ];
        if prices.iter().any(|price| price.is_nan()) {
            return Err(AiUsageError::Invalid("prices must be numbers".to_owned()));
        }
        if prices.iter().any(|price| *price < 0.0) {
            return Err(AiUsageError::Invalid(
                "prices must not be negative".to_owned(),
            ));
        }
        Ok(Self {
            db,
            options,
            table: PhantomData,
        })
    }

    /// Price a set of token counts, or `None` when neither the input nor
    /// the output has a price.
    ///
    /// `input_tokens` includes the cached ones, as the providers report it;
    /// `cache_hit_tokens` is clamped to it. The result is not rounded:
    /// format it where you know whether it is one call or a month.
    #[must_use]
    #[expect(
        clippy::suboptimal_flops,
        reason = "a fused multiply-add rounds once where Python rounds twice"
    )]
    pub fn estimate_cost(
        &self,
        input_tokens: i64,
        output_tokens: i64,
        cache_hit_tokens: i64,
    ) -> Option<f64> {
        let AiUsageStoreOptions {
            price_input_per_1k: input_price,
            price_output_per_1k: output_price,
            price_cache_hit_per_1k: cached_price,
        } = self.options;
        if input_price == 0.0 && output_price == 0.0 {
            return None;
        }
        let cached: i64 = cache_hit_tokens.max(0).min(input_tokens);
        Some(
            thousands(input_tokens - cached) * input_price
                + thousands(cached) * cached_price.unwrap_or(input_price)
                + thousands(output_tokens) * output_price,
        )
    }

    /// Record one paid call: the stored row, or `None` when nothing was
    /// recorded, because the provider reported no usage or zero tokens.
    ///
    /// # Errors
    ///
    /// [`AiUsageError::Database`], and [`AiUsageError::Invalid`] for a count
    /// the `INTEGER` columns do not hold.
    pub async fn record(&self, call: RecordUsage) -> Result<Option<E::Model>, AiUsageError> {
        let Some(usage) = call.usage.filter(|usage| usage.total_tokens != 0) else {
            return Ok(None);
        };
        let mut row: E::ActiveModel = Self::row(call.subject_id, call.model);
        set_column::<E, _>(&mut row, "service", Some(call.service));
        for (column, tokens) in [
            ("input_tokens", usage.input_tokens),
            ("output_tokens", usage.output_tokens),
            ("total_tokens", usage.total_tokens),
            ("cache_hit_tokens", usage.cache_hit_tokens),
        ] {
            set_column::<E, _>(&mut row, column, token_column(tokens)?);
        }
        Ok(Some(row.insert(&self.db).await?))
    }

    /// Record local inference, which costs time instead of tokens.
    /// `service` stays `NULL`, so the row never lands in a token share.
    ///
    /// # Errors
    ///
    /// [`AiUsageError::Database`].
    pub async fn record_duration(&self, call: RecordDuration) -> Result<E::Model, AiUsageError> {
        let mut row: E::ActiveModel = Self::row(call.subject_id, call.model);
        set_column::<E, _>(&mut row, "service", None::<String>);
        set_column::<E, _>(&mut row, "duration_seconds", Some(call.seconds));
        for column in [
            "input_tokens",
            "output_tokens",
            "total_tokens",
            "cache_hit_tokens",
        ] {
            set_column::<E, _>(&mut row, column, 0_i32);
        }
        Ok(row.insert(&self.db).await?)
    }

    /// Sum a window. An empty one gives zeros.
    ///
    /// # Errors
    ///
    /// [`AiUsageError::Database`], and [`AiUsageError::Invalid`] for a
    /// window that starts before the calendar.
    pub async fn totals(&self, window: UsageWindow) -> Result<UsageTotals, AiUsageError> {
        type Sums = (
            Option<i64>,
            Option<i64>,
            Option<i64>,
            Option<f64>,
            i64,
            Option<i64>,
        );
        let query: Select<E> = Self::within(window)?
            .select_only()
            .column_as(E::input_tokens_column().sum(), "input_tokens")
            .column_as(E::output_tokens_column().sum(), "output_tokens")
            .column_as(E::total_tokens_column().sum(), "total_tokens")
            .column_as(E::duration_seconds_column().sum(), "duration_seconds")
            .column_as(E::id_column().count(), "calls")
            .column_as(E::cache_hit_tokens_column().sum(), "cache_hit_tokens");
        let sums: Option<Sums> = query.into_tuple().one(&self.db).await?;
        let (input, output, total, duration, calls, cached): Sums = sums.unwrap_or_default();
        let input_tokens: i64 = input.unwrap_or(0);
        let output_tokens: i64 = output.unwrap_or(0);
        let cache_hit_tokens: i64 = cached.unwrap_or(0);
        Ok(UsageTotals {
            input_tokens,
            output_tokens,
            total_tokens: total.unwrap_or(0),
            duration_seconds: duration.unwrap_or(0.0),
            calls,
            cost: self.estimate_cost(input_tokens, output_tokens, cache_hit_tokens),
            cache_hit_tokens,
        })
    }

    /// Split a window by service, heaviest first. The rows that carry a
    /// duration are left out.
    ///
    /// # Errors
    ///
    /// The ones of [`totals`](Self::totals).
    pub async fn by_service(&self, window: UsageWindow) -> Result<Vec<ServiceUsage>, AiUsageError> {
        let rows: Vec<(String, Option<i64>)> = Self::within(window)?
            .filter(E::service_column().is_not_null())
            .select_only()
            .column(E::service_column())
            .column_as(E::total_tokens_column().sum(), "total_tokens")
            .group_by(E::service_column())
            .order_by(E::total_tokens_column().sum(), Order::Desc)
            .into_tuple()
            .all(&self.db)
            .await?;
        let total: i64 = rows.iter().filter_map(|(_, tokens)| *tokens).sum();
        Ok(rows
            .into_iter()
            .map(|(service, tokens)| {
                let total_tokens: i64 = tokens.unwrap_or(0);
                ServiceUsage {
                    service,
                    total_tokens,
                    share: share(total_tokens, total),
                }
            })
            .collect())
    }

    /// Bucket a window by UTC day, oldest first.
    ///
    /// # Errors
    ///
    /// The ones of [`totals`](Self::totals).
    pub async fn per_day(
        &self,
        window: UsageWindow,
        options: PerDayOptions,
    ) -> Result<Vec<DailyUsage>, AiUsageError> {
        let day: Expr = Self::day();
        let query: Select<E> = Self::within(window)?
            .filter(E::service_column().is_not_null())
            .select_only()
            .column_as(day.clone(), "day")
            .group_by(day.clone())
            .order_by(day, Order::Asc);
        if !options.by_service {
            let rows: Vec<(NaiveDate, Option<i64>)> = query
                .column_as(E::total_tokens_column().sum(), "total_tokens")
                .into_tuple()
                .all(&self.db)
                .await?;
            return Ok(rows
                .into_iter()
                .map(|(day, tokens)| DailyUsage {
                    day,
                    service: None,
                    total_tokens: tokens.unwrap_or(0),
                })
                .collect());
        }
        let rows: Vec<(NaiveDate, String, Option<i64>)> = query
            .column(E::service_column())
            .column_as(E::total_tokens_column().sum(), "total_tokens")
            .group_by(E::service_column())
            .order_by(E::service_column(), Order::Asc)
            .into_tuple()
            .all(&self.db)
            .await?;
        Ok(rows
            .into_iter()
            .map(|(day, service, tokens)| DailyUsage {
                day,
                service: Some(service),
                total_tokens: tokens.unwrap_or(0),
            })
            .collect())
    }

    /// Who spent the most, heaviest first. It reads every subject: an
    /// administrator's view, never a user's.
    ///
    /// # Errors
    ///
    /// The ones of [`totals`](Self::totals).
    pub async fn top_subjects(
        &self,
        options: TopSubjectsOptions,
    ) -> Result<Vec<SubjectUsage>, AiUsageError> {
        let window: UsageWindow = UsageWindow {
            since: options.since,
            subject_id: None,
        };
        let rows: Vec<(Option<Uuid>, Option<i64>)> = Self::within(window)?
            .filter(E::service_column().is_not_null())
            .select_only()
            .column(E::subject_id_column())
            .column_as(E::total_tokens_column().sum(), "total_tokens")
            .group_by(E::subject_id_column())
            .order_by(E::total_tokens_column().sum(), Order::Desc)
            .limit(options.limit.get())
            .into_tuple()
            .all(&self.db)
            .await?;
        Ok(rows
            .into_iter()
            .map(|(subject_id, tokens)| SubjectUsage {
                subject_id,
                total_tokens: tokens.unwrap_or(0),
            })
            .collect())
    }

    /// The columns every recorded row has.
    fn row(subject_id: Option<Uuid>, model: Option<String>) -> E::ActiveModel {
        let mut row: E::ActiveModel = <E::ActiveModel as ActiveModelTrait>::default();
        set_column::<E, _>(&mut row, "subject_id", subject_id);
        set_column::<E, _>(&mut row, "model", model);
        row
    }

    /// The rows of `window`: every aggregate starts here.
    fn within(window: UsageWindow) -> Result<Select<E>, AiUsageError> {
        let mut query: Select<E> = E::find();
        if let Some(since) = window.since {
            query = query.filter(E::created_at_column().gte(since.instant()?));
        }
        if let Some(subject_id) = window.subject_id {
            query = query.filter(E::subject_id_column().eq(subject_id));
        }
        Ok(query)
    }

    /// The UTC day of `created_at`: `SQLite` cuts it in UTC, and sqlx opens
    /// every `PostgreSQL` session in UTC, whatever the server's time zone.
    fn day() -> Expr {
        Func::cust("date")
            .arg(Expr::col(E::created_at_column()))
            .into()
    }
}
