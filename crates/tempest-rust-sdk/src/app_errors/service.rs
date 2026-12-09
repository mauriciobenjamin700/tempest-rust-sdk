//! Business rules of client error reports: the port of
//! `tempest_fastapi_sdk.app_errors.service`.
//!
//! Two operations and one rule: store a report, page through the reports,
//! and a report over the column limit is **shortened, never refused**.

use std::fmt;

use chrono::{DateTime, NaiveDate, TimeDelta, Utc};
use sea_orm::sea_query::ValueType;
use sea_orm::{
    ActiveModelBehavior, ActiveModelTrait, ColumnTrait, Condition, ConnectionTrait,
    DatabaseConnection, DatabaseTransaction, DbErr, IntoActiveModel, TransactionTrait,
};
use uuid::Uuid;

use super::constants::{
    APP_ERROR_CODE_MAX_LENGTH, APP_ERROR_MESSAGE_MAX_LENGTH, APP_ERROR_TEXT_FIELD_MAX_LENGTH,
    APP_ERROR_TRUNCATION_SUFFIX,
};
use super::models::BaseAppErrorModel;
use super::schemas::{
    AppErrorCreateSchema, AppErrorFilterSchema, AppErrorReportSchema, AppErrorResponseSchema,
    AppPlatformEnum,
};
use crate::alerts::{AlertNotifier, AppErrorAlertOptions, app_error_alert};
use crate::core::AppErrorSeverityEnum;
use crate::db::model::{read_column, set_column};
use crate::db::{BaseRepository, PaginateOptions, TempestModel, Where};
use crate::exceptions::AppError;
use crate::schemas::BasePaginationSchema;

/// The options of [`AppErrorService::with_options`]: Python's keyword
/// arguments.
#[derive(Clone)]
pub struct AppErrorServiceOptions {
    /// Alerts the admins about a stored report at or above
    /// `alert_min_severity`; `None` (default) alerts nobody. The alert is
    /// scheduled with [`AlertNotifier::dispatch`], so the client gets its
    /// `201` without waiting for the e-mail.
    pub notifier: Option<AlertNotifier>,
    /// The lowest severity that alerts (`ALERT_APP_MIN_SEVERITY`). Default
    /// `fatal`.
    pub alert_min_severity: AppErrorSeverityEnum,
}

impl Default for AppErrorServiceOptions {
    fn default() -> Self {
        Self {
            notifier: None,
            alert_min_severity: AppErrorSeverityEnum::Fatal,
        }
    }
}

impl fmt::Debug for AppErrorServiceOptions {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("AppErrorServiceOptions")
            .field("notifier", &self.notifier.as_ref().map(|_| "AlertNotifier"))
            .field("alert_min_severity", &self.alert_min_severity)
            .finish()
    }
}

/// Store and read the errors a client application reports.
///
/// Build it per request on the pool ([`BaseRepository::owned`]) or on a
/// transaction.
pub struct AppErrorService<'c, E, C = DatabaseConnection>
where
    E: BaseAppErrorModel,
{
    /// Repository of the concrete app-error table.
    pub repository: BaseRepository<'c, E, C>,
    /// Alerts the admins about reports at or above
    /// [`alert_min_severity`](Self::alert_min_severity).
    pub notifier: Option<AlertNotifier>,
    /// The lowest severity that alerts.
    pub alert_min_severity: AppErrorSeverityEnum,
}

impl<E: BaseAppErrorModel, C> fmt::Debug for AppErrorService<'_, E, C> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("AppErrorService")
            .field("model", &E::MODEL_NAME)
            .field("notifier", &self.notifier.as_ref().map(|_| "AlertNotifier"))
            .field("alert_min_severity", &self.alert_min_severity)
            .finish_non_exhaustive()
    }
}

/// Shorten `value` to `limit` characters, marking where it was cut:
/// `AppErrorService.truncate`.
///
/// The text when it already fits; otherwise its head followed by
/// [`APP_ERROR_TRUNCATION_SUFFIX`], the whole cut again to `limit`, so a
/// limit shorter than the suffix keeps the start of the suffix. Counts
/// characters, as Python's `len` does.
///
/// ```
/// use tempest_rust_sdk::app_errors::truncate;
///
/// assert_eq!(truncate(Some("abc"), 3).as_deref(), Some("abc"));
/// assert_eq!(truncate(Some("abcdefghijklmnop"), 12).as_deref(), Some("a…[truncado]"));
/// assert_eq!(truncate(Some("abcd"), 3).as_deref(), Some("…[t"));
/// assert_eq!(truncate(None, 10), None);
/// ```
#[must_use]
pub fn truncate(value: Option<&str>, limit: usize) -> Option<String> {
    let value: &str = value?;
    if value.chars().count() <= limit {
        return Some(value.to_owned());
    }
    let keep: usize = limit.saturating_sub(APP_ERROR_TRUNCATION_SUFFIX.chars().count());
    Some(
        value
            .chars()
            .take(keep)
            .chain(APP_ERROR_TRUNCATION_SUFFIX.chars())
            .take(limit)
            .collect(),
    )
}

/// A column every `#[model(..., app_error)]` table has; a table that
/// implements the marker trait by hand without it is a `500`.
fn column<E: TempestModel, T: ValueType>(row: &E::Model, name: &str) -> Result<T, AppError> {
    read_column::<E, T>(row, name).ok_or_else(|| {
        AppError::from(DbErr::Custom(format!(
            "{} has no readable column {name}",
            E::MODEL_NAME
        )))
    })
}

/// A stored enum value the schema does not know: a row written around the
/// service, answered as a `500`, as Pydantic's `model_validate` raises.
fn unknown_value<E: TempestModel>(name: &str, value: &str) -> AppError {
    AppError::from(DbErr::Custom(format!(
        "{} column {name} holds {value:?}, not a member of its enum",
        E::MODEL_NAME
    )))
}

/// A stored row as its response schema.
fn response<E: BaseAppErrorModel>(row: &E::Model) -> Result<AppErrorResponseSchema, AppError> {
    let platform: String = column::<E, String>(row, "platform")?;
    let severity: Option<AppErrorSeverityEnum> = read_column::<E, String>(row, "severity")
        .map(|value| {
            AppErrorSeverityEnum::from_value(&value)
                .ok_or_else(|| unknown_value::<E>("severity", &value))
        })
        .transpose()?;
    Ok(AppErrorResponseSchema {
        platform: AppPlatformEnum::from_value(&platform)
            .ok_or_else(|| unknown_value::<E>("platform", &platform))?,
        os_version: read_column::<E, String>(row, "os_version"),
        app_version: read_column::<E, String>(row, "app_version"),
        device_model: read_column::<E, String>(row, "device_model"),
        device_id: read_column::<E, String>(row, "device_id"),
        id: column::<E, Uuid>(row, "id")?,
        code: column::<E, String>(row, "code")?,
        message: column::<E, String>(row, "message")?,
        severity,
        user_id: read_column::<E, Uuid>(row, "user_id"),
        created_at: column::<E, DateTime<Utc>>(row, "created_at")?,
    })
}

/// Midnight UTC of `day`.
fn midnight(day: NaiveDate) -> DateTime<Utc> {
    day.and_time(chrono::NaiveTime::MIN).and_utc()
}

impl<'c, E, C> AppErrorService<'c, E, C>
where
    E: BaseAppErrorModel,
    E::Model: IntoActiveModel<E::ActiveModel> + Send + Sync,
    E::ActiveModel: ActiveModelTrait<Entity = E> + ActiveModelBehavior + Send,
    C: ConnectionTrait + TransactionTrait<Transaction = DatabaseTransaction>,
{
    /// A service over `repository` that alerts nobody.
    #[must_use]
    pub fn new(repository: BaseRepository<'c, E, C>) -> Self {
        Self::with_options(repository, AppErrorServiceOptions::default())
    }

    /// A service over `repository` with Python's keyword arguments.
    #[must_use]
    pub fn with_options(
        repository: BaseRepository<'c, E, C>,
        options: AppErrorServiceOptions,
    ) -> Self {
        Self {
            repository,
            notifier: options.notifier,
            alert_min_severity: options.alert_min_severity,
        }
    }

    /// Persist a report sent by the client application.
    ///
    /// `user_id` is the authenticated caller, when there was one. It comes
    /// from the token, never from the request body, which is why it is an
    /// argument and not a field the client can set. Every text field is
    /// cut to its column with [`truncate`].
    ///
    /// The alert, when a notifier is set and the severity reaches
    /// [`alert_min_severity`](Self::alert_min_severity), is built from the
    /// **stored** report (truncated, with its id) and never carries
    /// `user_id`.
    ///
    /// # Errors
    ///
    /// The repository's create errors.
    pub async fn report_error(
        &self,
        data: AppErrorReportSchema,
        user_id: Option<Uuid>,
    ) -> Result<AppErrorResponseSchema, AppError> {
        let severity: AppErrorSeverityEnum = data.severity;
        let create: AppErrorCreateSchema = AppErrorCreateSchema::from_report(data, user_id);
        let device = |value: Option<&str>| truncate(value, APP_ERROR_TEXT_FIELD_MAX_LENGTH);
        let mut row: E::ActiveModel = E::ActiveModel::default();
        set_column::<E, _>(
            &mut row,
            "code",
            truncate(Some(&create.code), APP_ERROR_CODE_MAX_LENGTH).unwrap_or_default(),
        );
        set_column::<E, _>(
            &mut row,
            "message",
            truncate(Some(&create.message), APP_ERROR_MESSAGE_MAX_LENGTH).unwrap_or_default(),
        );
        set_column::<E, _>(&mut row, "severity", Some(create.severity.value()));
        set_column::<E, _>(&mut row, "platform", create.platform.value());
        set_column::<E, _>(&mut row, "os_version", device(create.os_version.as_deref()));
        set_column::<E, _>(
            &mut row,
            "app_version",
            device(create.app_version.as_deref()),
        );
        set_column::<E, _>(
            &mut row,
            "device_model",
            device(create.device_model.as_deref()),
        );
        set_column::<E, _>(&mut row, "device_id", device(create.device_id.as_deref()));
        set_column::<E, _>(&mut row, "user_id", create.user_id);
        let stored: AppErrorResponseSchema = response::<E>(&self.repository.add(row).await?)?;
        if let Some(notifier) = &self.notifier
            && severity.at_least(self.alert_min_severity)
            && let Err(error) =
                notifier.dispatch(app_error_alert(&stored, &AppErrorAlertOptions::default()))
        {
            tracing::warn!(error = %error, "app error alert not scheduled");
        }
        Ok(stored)
    }

    /// One page of the reports matching `filters`, newest first.
    ///
    /// Empty when nothing matches: a filtered query with no results is a
    /// success, not a `404`. The date range is a half-open range over the
    /// column itself (`created_at >= start` and `created_at < end + 1
    /// day`), at UTC midnight: a function on the column would discard its
    /// index, and the server's zone must not change the answer.
    ///
    /// # Errors
    ///
    /// The repository's pagination errors (`PAGE_SIZE_TOO_LARGE` past its
    /// `max_page_size`).
    pub async fn list_errors(
        &self,
        filters: &AppErrorFilterSchema,
        page: i64,
        page_size: i64,
    ) -> Result<BasePaginationSchema<AppErrorResponseSchema>, AppError> {
        let result = self
            .repository
            .paginate(
                &filters.as_filters(),
                PaginateOptions {
                    order_by: None,
                    page,
                    page_size,
                    ascending: true,
                    where_: Self::date_range(filters),
                },
            )
            .await?;
        Ok(BasePaginationSchema {
            items: result
                .items
                .iter()
                .map(response::<E>)
                .collect::<Result<Vec<AppErrorResponseSchema>, AppError>>()?,
            total: result.total,
            page: result.page,
            page_size: result.page_size,
            pages: result.pages,
        })
    }

    /// The creation-date condition, when the caller asked for one.
    fn date_range(filters: &AppErrorFilterSchema) -> Option<Where> {
        if filters.start_date.is_none() && filters.end_date.is_none() {
            return None;
        }
        let created_at: E::Column = <E as TempestModel>::created_at_column();
        let mut condition: Condition = Condition::all();
        if let Some(start) = filters.start_date {
            condition = condition.add(created_at.gte(midnight(start)));
        }
        if let Some(end) = filters.end_date {
            condition = condition.add(created_at.lt(midnight(end) + TimeDelta::days(1)));
        }
        Some(Where::Condition(condition))
    }
}
