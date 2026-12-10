//! `BaseRepository`: the port of the Python generic repository.

use std::fmt;
use std::marker::PhantomData;
use std::str::FromStr;

use sea_orm::sea_query::{Condition, Expr, ExprTrait};
use sea_orm::{
    ActiveModelBehavior, ActiveModelTrait, ColumnTrait, ConnectionTrait, DatabaseConnection,
    DatabaseTransaction, DbErr, EntityTrait, IntoActiveModel, ModelTrait, Order, PaginatorTrait,
    QueryFilter, QueryOrder, QuerySelect, TransactionTrait,
};
use serde_json::{Map, Value};

use crate::db::errors::is_integrity_error;
use crate::db::filters::{Filters, filters_condition};
use crate::db::handle::ConnectionHandle;
use crate::db::model::TempestModel;
use crate::db::q::Where;
use crate::db::search::{TokenMatchEnum, like_search_condition};
use crate::db::signals::RepositorySignalEnum::{PostDelete, PostSave, PreDelete, PreSave};
use crate::db::signals::SignalInstance::{Stored, Unsaved};
use crate::db::signals::{emit, has_handlers};
use crate::db::values::{DatetimeText, bind_cursor, python_json};
use crate::exceptions::{
    AppError, ConflictException, NotFoundException, OrderByNotAllowedException,
    PageSizeTooLargeException, ValidationException,
};
use crate::schemas::{BasePaginationSchema, CursorPaginationSchema, decode_cursor, encode_cursor};

/// Builds the error a repository raises, from its message: the port of
/// passing an exception class that is instantiated as `cls(message=...)`.
pub type ExceptionFactory = fn(String) -> AppError;

/// The default not-found error: [`NotFoundException`] with the message.
#[must_use]
pub fn not_found_exception(message: String) -> AppError {
    NotFoundException {
        message: Some(message),
        ..Default::default()
    }
    .into()
}

/// The default conflict error: [`ConflictException`] with the message.
#[must_use]
pub fn conflict_exception(message: String) -> AppError {
    ConflictException {
        message: Some(message),
        ..Default::default()
    }
    .into()
}

/// The settings of a repository: the keyword arguments of the Python
/// constructor, with the same names and defaults.
///
/// A message left `None` is derived from [`TempestModel::MODEL_NAME`]:
/// `"ProductModel not found"`, `"Conflict creating ProductModel"`,
/// `"Conflict updating ProductModel"`, `"Conflict creating ProductModel
/// batch"`. A conflict resolves most specific first: the per-operation
/// factory, else `conflict_exception`.
#[derive(Clone)]
pub struct RepositoryOptions {
    /// Raised when a single-record lookup misses.
    pub not_found_exception: ExceptionFactory,
    /// Raised when a write breaks a constraint.
    pub conflict_exception: ExceptionFactory,
    /// Overrides `conflict_exception` for `add`.
    pub create_conflict_exception: Option<ExceptionFactory>,
    /// Overrides `conflict_exception` for `update`.
    pub update_conflict_exception: Option<ExceptionFactory>,
    /// Overrides `conflict_exception` for `add_all`.
    pub bulk_create_conflict_exception: Option<ExceptionFactory>,
    /// Overrides `conflict_exception` for `update_many` and the set-based updates.
    pub bulk_update_conflict_exception: Option<ExceptionFactory>,
    /// Message of a miss.
    pub not_found_message: Option<String>,
    /// Message of a conflict on `add`.
    pub create_conflict_message: Option<String>,
    /// Message of a conflict on `update`.
    pub update_conflict_message: Option<String>,
    /// Message of a conflict on `add_all`.
    pub bulk_create_conflict_message: Option<String>,
    /// Message of a conflict on `update_many` and the set-based updates.
    pub bulk_update_conflict_message: Option<String>,
    /// Columns `order_by` may name. `None` accepts any column.
    pub orderable_columns: Option<Vec<String>>,
    /// Largest `page_size` / `limit`. `None` accepts any.
    pub max_page_size: Option<i64>,
    /// Columns a text search may name. `None` accepts any column that is
    /// not secret.
    pub searchable_columns: Option<Vec<String>>,
}

impl Default for RepositoryOptions {
    fn default() -> Self {
        Self {
            not_found_exception,
            conflict_exception,
            create_conflict_exception: None,
            update_conflict_exception: None,
            bulk_create_conflict_exception: None,
            bulk_update_conflict_exception: None,
            not_found_message: None,
            create_conflict_message: None,
            update_conflict_message: None,
            bulk_create_conflict_message: None,
            bulk_update_conflict_message: None,
            orderable_columns: None,
            max_page_size: None,
            searchable_columns: None,
        }
    }
}

impl fmt::Debug for RepositoryOptions {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("RepositoryOptions")
            .field("not_found_message", &self.not_found_message)
            .field("orderable_columns", &self.orderable_columns)
            .field("max_page_size", &self.max_page_size)
            .field("searchable_columns", &self.searchable_columns)
            .finish_non_exhaustive()
    }
}

/// A repository declared wrong: a column list naming a column the model
/// does not have, or a `max_page_size` below 1. The Python constructor
/// raises `ValueError` with the same message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepositoryConfigError(pub String);

impl fmt::Display for RepositoryConfigError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for RepositoryConfigError {}

/// Options of [`BaseRepository::get`], [`BaseRepository::get_or_none`]
/// and [`BaseRepository::get_by_id`].
#[derive(Debug, Clone, Default)]
pub struct GetOptions {
    /// Lock the row (`SELECT ... FOR UPDATE`). SQLite has no row lock and
    /// ignores it, as SQLAlchemy does.
    pub for_update: bool,
    /// An extra condition, `AND`ed with the filters.
    pub where_: Option<Where>,
}

/// Options of [`BaseRepository::list`] and [`BaseRepository::first`].
#[derive(Debug, Clone)]
pub struct ListOptions<E: EntityTrait> {
    /// Column to sort by. `None` leaves the order to the database.
    pub order_by: Option<E::Column>,
    /// Sort direction.
    pub ascending: bool,
    /// An extra condition, `AND`ed with the filters.
    pub where_: Option<Where>,
}

impl<E: EntityTrait> Default for ListOptions<E> {
    fn default() -> Self {
        Self {
            order_by: None,
            ascending: true,
            where_: None,
        }
    }
}

/// Options of [`BaseRepository::exists`], [`BaseRepository::count`] and
/// [`BaseRepository::delete_many`].
#[derive(Debug, Clone, Default)]
pub struct WhereOptions {
    /// An extra condition, `AND`ed with the filters.
    pub where_: Option<Where>,
}

/// Options of [`BaseRepository::search`].
#[derive(Debug, Clone)]
pub struct SearchOptions<E: EntityTrait> {
    /// Whether every token must match, or any.
    pub token_match: TokenMatchEnum,
    /// Filters `AND`ed with the search.
    pub filters: Filters,
    /// An extra condition, `AND`ed with the search.
    pub where_: Option<Where>,
    /// Column to sort by.
    pub order_by: Option<E::Column>,
    /// Sort direction.
    pub ascending: bool,
    /// Most rows returned.
    pub limit: Option<u64>,
}

impl<E: EntityTrait> Default for SearchOptions<E> {
    fn default() -> Self {
        Self {
            token_match: TokenMatchEnum::All,
            filters: Filters::new(),
            where_: None,
            order_by: None,
            ascending: true,
            limit: None,
        }
    }
}

/// Options of [`BaseRepository::paginate`].
#[derive(Debug, Clone)]
pub struct PaginateOptions {
    /// Column name to sort by. `None` is newest first (`created_at`
    /// descending).
    pub order_by: Option<String>,
    /// Page number, from 1.
    pub page: i64,
    /// Rows per page.
    pub page_size: i64,
    /// Sort direction of `order_by`.
    pub ascending: bool,
    /// An extra condition, `AND`ed with the filters.
    pub where_: Option<Where>,
}

impl Default for PaginateOptions {
    fn default() -> Self {
        Self {
            order_by: None,
            page: 1,
            page_size: 20,
            ascending: true,
            where_: None,
        }
    }
}

/// Options of [`BaseRepository::cursor_paginate`].
#[derive(Debug, Clone)]
pub struct CursorPaginateOptions {
    /// The `next_cursor` of the previous page. `None` starts over.
    pub cursor: Option<String>,
    /// Rows per page.
    pub limit: i64,
    /// Column name to sort by; `id` breaks ties.
    pub order_by: String,
    /// Sort direction.
    pub ascending: bool,
}

impl Default for CursorPaginateOptions {
    fn default() -> Self {
        Self {
            cursor: None,
            limit: 20,
            order_by: "created_at".to_owned(),
            ascending: false,
        }
    }
}

/// The generic repository of a [`TempestModel`].
///
/// Holds a connection: the pool, where each write commits on its own, or
/// a transaction from [`transaction`](Self::transaction), where the
/// caller commits. [`new`](Self::new) borrows it; [`owned`](Self::owned)
/// takes it, for a repository built per request by an extractor. Reads return `Vec` (empty is success); single-record
/// lookups raise the configured not-found error; a write that breaks a
/// constraint raises the configured conflict error; any other database
/// failure is a `500`.
pub struct BaseRepository<'c, E: TempestModel, C = DatabaseConnection> {
    pub(crate) connection: ConnectionHandle<'c, C>,
    pub(crate) options: RepositoryOptions,
    entity: PhantomData<E>,
}

impl<E: TempestModel, C> fmt::Debug for BaseRepository<'_, E, C> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("BaseRepository")
            .field("model", &E::MODEL_NAME)
            .field("options", &self.options)
            .finish_non_exhaustive()
    }
}

/// Whether `name` is a column of `E`, under its `snake_case` field name.
pub(crate) fn column_named<E: EntityTrait>(name: &str) -> Option<E::Column> {
    if name.chars().any(char::is_uppercase) {
        return None;
    }
    E::Column::from_str(name).ok()
}

/// The `422` a cursor that does not decode raises.
fn invalid_cursor() -> AppError {
    ValidationException {
        message: Some("Invalid cursor".to_owned()),
        field: Some("cursor".to_owned()),
        ..Default::default()
    }
    .into()
}

/// `condition AND where_`, resolving the `Where` against `E`.
fn with_where<E: EntityTrait>(
    condition: Condition,
    where_: Option<&Where>,
) -> Result<Condition, AppError> {
    match where_ {
        Some(clause) => Ok(match clause.resolve::<E>()? {
            Some(resolved) => condition.add(resolved),
            None => condition,
        }),
        None => Ok(condition),
    }
}

impl<'c, E, C> BaseRepository<'c, E, C>
where
    E: TempestModel,
    E::Model: IntoActiveModel<E::ActiveModel> + Send + Sync,
    E::ActiveModel: ActiveModelTrait<Entity = E> + ActiveModelBehavior + Send,
    C: ConnectionTrait + TransactionTrait<Transaction = DatabaseTransaction>,
{
    /// A repository with the default options.
    #[must_use]
    pub fn new(connection: &'c C) -> Self {
        Self {
            connection: ConnectionHandle::Borrowed(connection),
            options: RepositoryOptions::default(),
            entity: PhantomData,
        }
    }

    /// A repository that owns its connection, with the default options.
    ///
    /// `DatabaseConnection` is a pool handle, so this is a cheap clone of
    /// it. The repository then borrows nothing and can be returned by a
    /// request extractor (see `api::Inject`).
    #[must_use]
    pub fn owned(connection: C) -> Self {
        Self {
            connection: ConnectionHandle::Owned(connection),
            options: RepositoryOptions::default(),
            entity: PhantomData,
        }
    }

    /// A repository with `options`, checked against the model.
    ///
    /// # Errors
    ///
    /// [`RepositoryConfigError`] when `orderable_columns` or
    /// `searchable_columns` names a column `E` does not have, or
    /// `max_page_size` is below 1.
    pub fn with_options(
        connection: &'c C,
        options: RepositoryOptions,
    ) -> Result<Self, RepositoryConfigError> {
        Self::checked(ConnectionHandle::Borrowed(connection), options)
    }

    /// [`with_options`](Self::with_options) on an owned connection.
    ///
    /// # Errors
    ///
    /// The same [`RepositoryConfigError`].
    pub fn owned_with_options(
        connection: C,
        options: RepositoryOptions,
    ) -> Result<Self, RepositoryConfigError> {
        Self::checked(ConnectionHandle::Owned(connection), options)
    }

    fn checked(
        connection: ConnectionHandle<'c, C>,
        options: RepositoryOptions,
    ) -> Result<Self, RepositoryConfigError> {
        for (label, list) in [
            ("orderable_columns", &options.orderable_columns),
            ("searchable_columns", &options.searchable_columns),
        ] {
            if let Some(names) = list {
                let mut unknown: Vec<&str> = names
                    .iter()
                    .map(String::as_str)
                    .filter(|name| column_named::<E>(name).is_none())
                    .collect();
                if !unknown.is_empty() {
                    unknown.sort_unstable();
                    return Err(RepositoryConfigError(format!(
                        "{label} names columns {} does not map: {unknown:?}",
                        crate::python::repr_str(E::MODEL_NAME)
                    )));
                }
            }
        }
        if let Some(ceiling) = options.max_page_size
            && ceiling < 1
        {
            return Err(RepositoryConfigError(format!(
                "max_page_size must be at least 1, got {ceiling}"
            )));
        }
        Ok(Self {
            connection,
            options,
            entity: PhantomData,
        })
    }

    /// The connection the repository runs on.
    #[must_use]
    pub const fn connection(&self) -> &C {
        self.connection.get()
    }

    /// The options in effect.
    #[must_use]
    pub fn options(&self) -> &RepositoryOptions {
        &self.options
    }

    /// Begin a transaction on the repository's connection. On a
    /// transaction it is a savepoint.
    ///
    /// # Errors
    ///
    /// The driver's error, as a `500`.
    pub async fn transaction(&self) -> Result<DatabaseTransaction, AppError> {
        Ok(self.connection.get().begin().await?)
    }

    /// A savepoint: a nested transaction whose rollback undoes only its
    /// own work.
    ///
    /// # Errors
    ///
    /// The driver's error, as a `500`.
    pub async fn savepoint(&self) -> Result<DatabaseTransaction, AppError> {
        self.transaction().await
    }

    /// The not-found error with the configured message.
    pub(crate) fn not_found(&self) -> AppError {
        (self.options.not_found_exception)(
            self.options
                .not_found_message
                .clone()
                .unwrap_or_else(|| format!("{} not found", E::MODEL_NAME)),
        )
    }

    /// The conflict error of an operation: its own factory or the
    /// shared one, with its own message or `default_message`.
    pub(crate) fn conflict(
        &self,
        factory: Option<ExceptionFactory>,
        message: Option<&String>,
        default_message: String,
    ) -> AppError {
        factory.unwrap_or(self.options.conflict_exception)(
            message.cloned().unwrap_or(default_message),
        )
    }

    /// The conflict error of an insert.
    pub(crate) fn create_conflict(&self) -> AppError {
        self.conflict(
            self.options.create_conflict_exception,
            self.options.create_conflict_message.as_ref(),
            format!("Conflict creating {}", E::MODEL_NAME),
        )
    }

    /// The conflict error of an update.
    pub(crate) fn update_conflict(&self) -> AppError {
        self.conflict(
            self.options.update_conflict_exception,
            self.options.update_conflict_message.as_ref(),
            format!("Conflict updating {}", E::MODEL_NAME),
        )
    }

    /// Translate a write failure: a constraint violation is `conflict`,
    /// anything else a `500`.
    pub(crate) fn write_error(error: DbErr, operation: &str, conflict: AppError) -> AppError {
        if is_integrity_error(&error) {
            tracing::warn!(model = E::MODEL_NAME, operation, "integrity error");
            conflict
        } else {
            AppError::from(error)
        }
    }

    /// Refuse a page size above `max_page_size`.
    fn check_page_size(&self, page_size: i64) -> Result<(), AppError> {
        match self.options.max_page_size {
            Some(ceiling) if page_size > ceiling => Err(PageSizeTooLargeException {
                page_size: u64::try_from(page_size).unwrap_or_default(),
                max_page_size: u64::try_from(ceiling).unwrap_or_default(),
            }
            .into()),
            _ => Ok(()),
        }
    }

    /// The column `order_by` names, when it is a column and allowed.
    fn resolve_order_column(&self, order_by: &str) -> Result<E::Column, AppError> {
        let allowed: Option<&Vec<String>> = self.options.orderable_columns.as_ref();
        match column_named::<E>(order_by) {
            Some(column)
                if allowed.is_none_or(|names| names.iter().any(|name| name == order_by)) =>
            {
                Ok(column)
            }
            _ => Err(OrderByNotAllowedException {
                order_by: order_by.to_owned(),
                allowed: allowed.cloned(),
            }
            .into()),
        }
    }

    /// The `WHERE` of a read: the filters and the extra condition.
    pub(crate) fn condition(
        filters: &Filters,
        where_: Option<&Where>,
    ) -> Result<Condition, AppError> {
        with_where::<E>(filters_condition::<E>(filters)?, where_)
    }

    /// The record matching `filters`.
    ///
    /// # Errors
    ///
    /// The not-found error when nothing matches; the filter errors; a
    /// `500` when more than one row matches.
    pub async fn get(&self, filters: &Filters, options: GetOptions) -> Result<E::Model, AppError> {
        self.get_or_none(filters, options)
            .await?
            .ok_or_else(|| self.not_found())
    }

    /// The record matching `filters`, or `None`.
    ///
    /// # Errors
    ///
    /// The filter errors; a `500` when more than one row matches, as
    /// SQLAlchemy's `one_or_none`.
    pub async fn get_or_none(
        &self,
        filters: &Filters,
        options: GetOptions,
    ) -> Result<Option<E::Model>, AppError> {
        let mut query = E::find().filter(Self::condition(filters, options.where_.as_ref())?);
        if options.for_update {
            query = query.lock_exclusive();
        }
        let mut rows: Vec<E::Model> = query.limit(2).all(self.connection.get()).await?;
        if rows.len() > 1 {
            return Err(DbErr::Custom(format!(
                "Multiple {} rows were found when one or none was required",
                E::MODEL_NAME
            ))
            .into());
        }
        Ok(rows.pop())
    }

    /// The record with this `id`.
    ///
    /// # Errors
    ///
    /// The not-found error when there is none.
    pub async fn get_by_id(
        &self,
        id: impl Into<sea_orm::Value> + Send,
        options: GetOptions,
    ) -> Result<E::Model, AppError> {
        let condition: Condition = with_where::<E>(
            Condition::all().add(E::id_column().eq(id)),
            options.where_.as_ref(),
        )?;
        let mut query = E::find().filter(condition);
        if options.for_update {
            query = query.lock_exclusive();
        }
        query
            .one(self.connection.get())
            .await?
            .ok_or_else(|| self.not_found())
    }

    /// Whether a record matches.
    ///
    /// # Errors
    ///
    /// The filter errors.
    pub async fn exists(&self, filters: &Filters, options: WhereOptions) -> Result<bool, AppError> {
        Ok(E::find()
            .filter(Self::condition(filters, options.where_.as_ref())?)
            .one(self.connection.get())
            .await?
            .is_some())
    }

    /// The first record in the given order, or `None`.
    ///
    /// # Errors
    ///
    /// The filter errors.
    pub async fn first(
        &self,
        filters: &Filters,
        options: ListOptions<E>,
    ) -> Result<Option<E::Model>, AppError> {
        let mut query = E::find().filter(Self::condition(filters, options.where_.as_ref())?);
        if let Some(column) = options.order_by {
            query = query.order_by(column, Self::direction(options.ascending));
        }
        Ok(query.one(self.connection.get()).await?)
    }

    /// Every record matching `filters`. Empty is success.
    ///
    /// # Errors
    ///
    /// The filter errors.
    pub async fn list(
        &self,
        filters: &Filters,
        options: ListOptions<E>,
    ) -> Result<Vec<E::Model>, AppError> {
        let mut query = E::find().filter(Self::condition(filters, options.where_.as_ref())?);
        if let Some(column) = options.order_by {
            query = query.order_by(column, Self::direction(options.ascending));
        }
        Ok(query.all(self.connection.get()).await?)
    }

    /// How many records match.
    ///
    /// # Errors
    ///
    /// The filter errors.
    pub async fn count(&self, filters: &Filters, options: WhereOptions) -> Result<u64, AppError> {
        Ok(E::find()
            .filter(Self::condition(filters, options.where_.as_ref())?)
            .count(self.connection.get())
            .await?)
    }

    /// Records whose `fields` contain the words of `term`.
    ///
    /// A blank term applies no search condition. Empty is success.
    ///
    /// # Errors
    ///
    /// [`ValidationException`] when `fields` is empty or names a column
    /// that is not searchable; the filter errors.
    pub async fn search(
        &self,
        term: &str,
        fields: &[&str],
        options: SearchOptions<E>,
    ) -> Result<Vec<E::Model>, AppError> {
        let mut condition: Condition = Condition::all();
        if let Some(search) = like_search_condition::<E>(
            term,
            fields,
            options.token_match,
            self.options.searchable_columns.as_deref(),
        )? {
            condition = condition.add(search);
        }
        condition = condition.add(Self::condition(&options.filters, options.where_.as_ref())?);
        let mut query = E::find().filter(condition);
        if let Some(column) = options.order_by {
            query = query.order_by(column, Self::direction(options.ascending));
        }
        if let Some(limit) = options.limit {
            query = query.limit(limit);
        }
        Ok(query.all(self.connection.get()).await?)
    }

    /// One numbered page.
    ///
    /// Without `order_by`, newest first. `total` counts every match and
    /// `pages` is `ceil(total / page_size)`; a page past the end is empty.
    ///
    /// # Errors
    ///
    /// [`PageSizeTooLargeException`] above `max_page_size`;
    /// [`OrderByNotAllowedException`] for a column that is not one or not
    /// in `orderable_columns`; the filter errors.
    pub async fn paginate(
        &self,
        filters: &Filters,
        options: PaginateOptions,
    ) -> Result<BasePaginationSchema<E::Model>, AppError> {
        self.check_page_size(options.page_size)?;
        let condition: Condition = Self::condition(filters, options.where_.as_ref())?;
        let (column, order) = match options.order_by.as_deref() {
            None => (E::created_at_column(), Order::Desc),
            Some(name) => (
                self.resolve_order_column(name)?,
                Self::direction(options.ascending),
            ),
        };
        let total: u64 = E::find()
            .filter(condition.clone())
            .count(self.connection.get())
            .await?;
        let offset: u64 =
            u64::try_from((options.page - 1).saturating_mul(options.page_size)).unwrap_or_default();
        let items: Vec<E::Model> = E::find()
            .filter(condition)
            .order_by(column, order)
            .offset(offset)
            .limit(u64::try_from(options.page_size).unwrap_or_default())
            .all(self.connection.get())
            .await?;
        let total: i64 = i64::try_from(total).unwrap_or(i64::MAX);
        let pages: i64 = if options.page_size > 0 {
            (total + options.page_size - 1) / options.page_size
        } else {
            0
        };
        Ok(BasePaginationSchema {
            items,
            total,
            page: options.page,
            page_size: options.page_size,
            pages,
        })
    }

    /// One page after a cursor, for lists that grow while the client
    /// scrolls.
    ///
    /// Sorted by `order_by` then `id`, both in the same direction. The
    /// cursor holds the last row's `order_by` value and `id`, encoded as
    /// the Python SDK encodes it, so a cursor from either SDK reads on
    /// the other.
    ///
    /// # Errors
    ///
    /// [`PageSizeTooLargeException`] above `max_page_size`;
    /// [`OrderByNotAllowedException`]; a `422` [`ValidationException`]
    /// when the cursor does not decode; the filter errors.
    pub async fn cursor_paginate(
        &self,
        filters: &Filters,
        options: CursorPaginateOptions,
    ) -> Result<CursorPaginationSchema<E::Model>, AppError> {
        self.check_page_size(options.limit)?;
        let column: E::Column = self.resolve_order_column(&options.order_by)?;
        let id_column: E::Column = E::id_column();
        let mut condition: Condition = filters_condition::<E>(filters)?;
        if let Some(cursor) = options.cursor.as_deref() {
            let payload: Map<String, Value> =
                decode_cursor(cursor).map_err(|_| invalid_cursor())?;
            let value: &Value = payload.get("value").unwrap_or(&Value::Null);
            let last_id: &Value = payload.get("id").unwrap_or(&Value::Null);
            let last_value =
                bind_cursor(column.def().get_column_type(), value).map_err(|_| invalid_cursor())?;
            let last_id = bind_cursor(id_column.def().get_column_type(), last_id)
                .map_err(|_| invalid_cursor())?;
            let target: Expr = Expr::col((E::default(), column));
            let id_target: Expr = Expr::col((E::default(), id_column));
            let keyset: Condition = if options.ascending {
                Condition::any()
                    .add(target.clone().gt(last_value.clone()))
                    .add(
                        Condition::all()
                            .add(target.eq(last_value))
                            .add(id_target.gt(last_id)),
                    )
            } else {
                Condition::any()
                    .add(target.clone().lt(last_value.clone()))
                    .add(
                        Condition::all()
                            .add(target.eq(last_value))
                            .add(id_target.lt(last_id)),
                    )
            };
            condition = condition.add(keyset);
        }
        let order: Order = Self::direction(options.ascending);
        let limit: u64 = u64::try_from(options.limit).unwrap_or_default();
        let mut rows: Vec<E::Model> = E::find()
            .filter(condition)
            .order_by(column, order.clone())
            .order_by(id_column, order)
            .limit(limit + 1)
            .all(self.connection.get())
            .await?;
        let has_more: bool = rows.len() as u64 > limit;
        rows.truncate(usize::try_from(limit).unwrap_or(usize::MAX));
        let next_cursor: Option<String> = match rows.last() {
            Some(last) if has_more => {
                let mut payload: Map<String, Value> = Map::new();
                payload.insert(
                    "value".to_owned(),
                    python_json(&last.get(column), DatetimeText::Str),
                );
                payload.insert(
                    "id".to_owned(),
                    python_json(&last.get(id_column), DatetimeText::Str),
                );
                Some(encode_cursor(&payload))
            }
            _ => None,
        };
        Ok(CursorPaginationSchema {
            items: rows,
            next_cursor,
            has_more,
            limit: options.limit,
        })
    }

    /// Insert one record and return it as stored.
    ///
    /// # Errors
    ///
    /// The create conflict error when a constraint is broken.
    pub async fn add(&self, model: E::ActiveModel) -> Result<E::Model, AppError> {
        emit::<E>(PreSave, Unsaved(model.clone())).await?;
        let stored: E::Model = model
            .insert(self.connection.get())
            .await
            .map_err(|error| Self::write_error(error, "add", self.create_conflict()))?;
        emit::<E>(PostSave, Stored(stored.clone())).await?;
        Ok(stored)
    }

    /// Insert every record in one transaction: all or none.
    ///
    /// # Errors
    ///
    /// The bulk create conflict error when a constraint is broken; then
    /// nothing is inserted.
    pub async fn add_all(&self, models: Vec<E::ActiveModel>) -> Result<Vec<E::Model>, AppError> {
        for model in &models {
            emit::<E>(PreSave, Unsaved(model.clone())).await?;
        }
        let transaction: DatabaseTransaction = self.connection.get().begin().await?;
        let mut stored: Vec<E::Model> = Vec::with_capacity(models.len());
        for model in models {
            match model.insert(&transaction).await {
                Ok(row) => stored.push(row),
                Err(error) => {
                    transaction.rollback().await?;
                    let conflict: AppError = self.conflict(
                        self.options.bulk_create_conflict_exception,
                        self.options.bulk_create_conflict_message.as_ref(),
                        format!("Conflict creating {} batch", E::MODEL_NAME),
                    );
                    return Err(Self::write_error(error, "add_all", conflict));
                }
            }
        }
        transaction.commit().await?;
        for row in &stored {
            emit::<E>(PostSave, Stored(row.clone())).await?;
        }
        Ok(stored)
    }

    /// Save the changes of a record and return it as stored.
    ///
    /// # Errors
    ///
    /// The not-found error when the row is gone; the update conflict
    /// error when a constraint is broken.
    pub async fn update(&self, model: E::ActiveModel) -> Result<E::Model, AppError> {
        emit::<E>(PreSave, Unsaved(model.clone())).await?;
        let stored: E::Model = match model.update(self.connection.get()).await {
            Ok(row) => row,
            Err(DbErr::RecordNotUpdated) => return Err(self.not_found()),
            Err(error) => return Err(Self::write_error(error, "update", self.update_conflict())),
        };
        emit::<E>(PostSave, Stored(stored.clone())).await?;
        Ok(stored)
    }

    /// Delete the record with this `id`.
    ///
    /// # Errors
    ///
    /// The not-found error when there is none.
    pub async fn delete(&self, id: impl Into<sea_orm::Value> + Send) -> Result<(), AppError> {
        let id: sea_orm::Value = id.into();
        let row: Option<E::Model> = if has_handlers::<E>(PreDelete) || has_handlers::<E>(PostDelete)
        {
            let row: E::Model = self.get_by_id(id.clone(), GetOptions::default()).await?;
            emit::<E>(PreDelete, Stored(row.clone())).await?;
            Some(row)
        } else {
            None
        };
        let result = E::delete_many()
            .filter(E::id_column().eq(id))
            .exec(self.connection.get())
            .await?;
        if result.rows_affected == 0 {
            return Err(self.not_found());
        }
        if let Some(row) = row {
            emit::<E>(PostDelete, Stored(row)).await?;
        }
        Ok(())
    }

    /// Delete every record matching, and return how many.
    ///
    /// Empty filters and no `where_` delete the whole table, as in
    /// Python; an unknown key is refused before anything runs.
    ///
    /// # Errors
    ///
    /// The filter errors.
    pub async fn delete_many(
        &self,
        filters: &Filters,
        options: WhereOptions,
    ) -> Result<u64, AppError> {
        let condition: Condition = Self::condition(filters, options.where_.as_ref())?;
        Ok(E::delete_many()
            .filter(condition)
            .exec(self.connection.get())
            .await?
            .rows_affected)
    }

    /// Set `is_active` and save.
    async fn set_active(
        &self,
        id: impl Into<sea_orm::Value> + Send,
        active: bool,
    ) -> Result<E::Model, AppError> {
        let found: E::Model = self.get_by_id(id, GetOptions::default()).await?;
        let mut changed: E::ActiveModel = found.into_active_model();
        changed.set(E::is_active_column(), active.into());
        self.update(changed).await
    }

    /// Mark the record inactive and return it.
    ///
    /// # Errors
    ///
    /// The not-found error when there is none.
    pub async fn soft_delete(
        &self,
        id: impl Into<sea_orm::Value> + Send,
    ) -> Result<E::Model, AppError> {
        self.set_active(id, false).await
    }

    /// Mark the record active again and return it.
    ///
    /// # Errors
    ///
    /// The not-found error when there is none.
    pub async fn restore(
        &self,
        id: impl Into<sea_orm::Value> + Send,
    ) -> Result<E::Model, AppError> {
        self.set_active(id, true).await
    }

    /// `Order` for a direction.
    fn direction(ascending: bool) -> Order {
        if ascending { Order::Asc } else { Order::Desc }
    }
}
