//! The reads of [`BaseRepository`] past the first page: the cursor page,
//! `resolve`, `exists_excluding`, the delta-sync pull and the full-text
//! search. Split from `repository.rs` to keep it under 1000 lines.

use chrono::{DateTime, TimeDelta, Utc};
use sea_orm::sea_query::{Condition, Expr, ExprTrait};
use sea_orm::{
    ActiveModelBehavior, ActiveModelTrait, ColumnTrait, ConnectionTrait, DatabaseTransaction,
    EntityTrait, IntoActiveModel, ModelTrait, Order, QueryFilter, QueryOrder, QuerySelect,
    TransactionTrait,
};
use serde_json::{Map, Value};

use crate::db::filters::{Filters, filters_condition};
use crate::db::model::{TempestModel, utc_now};
use crate::db::q::Where;
use crate::db::repository::{
    BaseRepository, CursorPaginateOptions, GetOptions, WhereOptions, invalid_cursor,
};
use crate::db::search::{
    FullTextOptions, TokenMatchEnum, full_text_condition, full_text_rank, supports_full_text,
};
use crate::db::values::{DatetimeText, bind_cursor, python_json};
use crate::exceptions::AppError;
use crate::schemas::{CursorPaginationSchema, SyncPaginationSchema, decode_cursor, encode_cursor};

/// How far [`BaseRepository::changes_since`] sets its mark behind "now":
/// five seconds.
///
/// `updated_at` is stamped before the commit, so a write still open when a
/// pull runs carries an `updated_at` older than the pull; a mark at "now"
/// would skip it forever. Ported from tempest-fastapi-sdk's
/// `DEFAULT_SYNC_WATERMARK_LAG`.
pub const DEFAULT_SYNC_WATERMARK_LAG: TimeDelta = TimeDelta::seconds(5);

/// A primary key or an already-loaded row: what
/// [`BaseRepository::resolve`] takes.
#[derive(Debug, Clone)]
pub enum ModelRef<M> {
    /// Look the row up by primary key.
    Id(sea_orm::Value),
    /// The row itself.
    Model(M),
}

/// Options of [`BaseRepository::changes_since`].
#[derive(Debug, Clone)]
pub struct ChangesSinceOptions {
    /// Extra filters, typically the owner scope. The pull never scopes by
    /// itself.
    pub filters: Filters,
    /// The `next_cursor` of the previous page.
    pub cursor: Option<String>,
    /// Rows per page.
    pub limit: i64,
    /// The timestamp column the watermark applies to.
    pub order_by: String,
    /// Whether soft-deleted rows come back as tombstones; ignored without
    /// a `deleted_at` column.
    pub include_deleted: bool,
    /// How far behind the query start `server_time` is set. Negative is a
    /// `500`, Python's `ValueError`.
    pub watermark_lag: TimeDelta,
}

impl Default for ChangesSinceOptions {
    fn default() -> Self {
        Self {
            filters: Filters::new(),
            cursor: None,
            limit: 50,
            order_by: "updated_at".to_owned(),
            include_deleted: true,
            watermark_lag: DEFAULT_SYNC_WATERMARK_LAG,
        }
    }
}

/// Options of [`BaseRepository::full_text_search`].
#[derive(Debug, Clone)]
pub struct FullTextSearchOptions<E: EntityTrait> {
    /// Stemming language and column weights.
    pub full_text: FullTextOptions,
    /// Used only on the fallback (non-PostgreSQL) path.
    pub token_match: TokenMatchEnum,
    /// Filters `AND`ed in.
    pub filters: Filters,
    /// An extra condition, `AND`ed in.
    pub where_: Option<Where>,
    /// An explicit ordering that replaces the relevance ranking.
    pub order_by: Option<E::Column>,
    /// Direction of `order_by`.
    pub ascending: bool,
    /// Most rows returned.
    pub limit: Option<u64>,
}

impl<E: EntityTrait> Default for FullTextSearchOptions<E> {
    fn default() -> Self {
        Self {
            full_text: FullTextOptions::default(),
            token_match: TokenMatchEnum::All,
            filters: Filters::new(),
            where_: None,
            order_by: None,
            ascending: true,
            limit: None,
        }
    }
}

impl<E, C> BaseRepository<'_, E, C>
where
    E: TempestModel,
    E::Model: IntoActiveModel<E::ActiveModel> + Send + Sync,
    E::ActiveModel: ActiveModelTrait<Entity = E> + ActiveModelBehavior + Send,
    C: ConnectionTrait + TransactionTrait<Transaction = DatabaseTransaction>,
{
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
    /// [`PageSizeTooLargeException`](crate::exceptions::PageSizeTooLargeException) above `max_page_size`;
    /// [`OrderByNotAllowedException`](crate::exceptions::OrderByNotAllowedException);
    /// a `422` [`ValidationException`](crate::exceptions::ValidationException)
    /// when the cursor does not decode; the filter errors.
    pub async fn cursor_paginate(
        &self,
        filters: &Filters,
        options: CursorPaginateOptions,
    ) -> Result<CursorPaginationSchema<E::Model>, AppError> {
        self.cursor_page(filters, None, options).await
    }

    /// [`cursor_paginate`](Self::cursor_paginate) with an extra condition.
    async fn cursor_page(
        &self,
        filters: &Filters,
        extra: Option<Condition>,
        options: CursorPaginateOptions,
    ) -> Result<CursorPaginationSchema<E::Model>, AppError> {
        self.check_page_size(options.limit)?;
        let column: E::Column = self.resolve_cursor_order_column(&options.order_by)?;
        let id_column: E::Column = E::id_column();
        let mut condition: Condition = self.scoped(filters_condition::<E>(filters)?);
        if let Some(extra) = extra {
            condition = condition.add(extra);
        }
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

    /// The row a [`ModelRef`] names: looked up by id, or returned as given.
    ///
    /// Python re-attaches a detached instance to the session; a `SeaORM`
    /// model has no session, so it comes back unchanged.
    ///
    /// # Errors
    ///
    /// The not-found error for an id with no row.
    pub async fn resolve(
        &self,
        reference: ModelRef<E::Model>,
        options: GetOptions,
    ) -> Result<E::Model, AppError> {
        match reference {
            ModelRef::Id(id) => self.get_by_id(id, options).await,
            ModelRef::Model(model) => Ok(model),
        }
    }

    /// Whether a row other than `exclude_id` matches: the "is this value
    /// taken by someone else?" check of a unique field on update. `None`
    /// excludes nothing, as [`exists`](Self::exists).
    ///
    /// # Errors
    ///
    /// The filter errors.
    pub async fn exists_excluding(
        &self,
        filters: &Filters,
        exclude_id: Option<Value>,
    ) -> Result<bool, AppError> {
        let mut effective: Filters = filters.clone();
        if let Some(id) = exclude_id {
            effective.insert("id__ne".to_owned(), id);
        }
        self.exists(&effective, WhereOptions::default()).await
    }

    /// The rows changed since a high-water mark, oldest change first: the
    /// delta-sync pull of an offline-first client.
    ///
    /// The filter is `order_by > since` (strict); `None` returns every
    /// row. `server_time` is the query start minus `watermark_lag`: the
    /// client stores it, not the newest `updated_at`, as the next `since`,
    /// and applies items idempotently, since rows inside the lag window
    /// arrive twice.
    ///
    /// # Errors
    ///
    /// A `500` for a negative `watermark_lag`; the
    /// [`cursor_paginate`](Self::cursor_paginate) errors.
    pub async fn changes_since(
        &self,
        since: Option<DateTime<Utc>>,
        options: ChangesSinceOptions,
    ) -> Result<SyncPaginationSchema<E::Model>, AppError> {
        if options.watermark_lag < TimeDelta::zero() {
            tracing::error!(lag = %options.watermark_lag, "watermark_lag must not be negative");
            return Err(AppError::default());
        }
        let server_time: DateTime<Utc> = utc_now() - options.watermark_lag;
        let mut filters: Filters = options.filters;
        if let Some(since) = since {
            filters.insert(
                format!("{}__gt", options.order_by),
                python_json(&since.into(), DatetimeText::Str),
            );
        }
        let extra: Option<Condition> = match E::deleted_at_column() {
            Some(column) if !options.include_deleted => {
                Some(Condition::all().add(Expr::col((E::default(), column)).is_null()))
            }
            _ => None,
        };
        let page: CursorPaginationSchema<E::Model> = self
            .cursor_page(
                &filters,
                extra,
                CursorPaginateOptions {
                    cursor: options.cursor,
                    limit: options.limit,
                    order_by: options.order_by,
                    ascending: true,
                },
            )
            .await?;
        Ok(SyncPaginationSchema {
            items: page.items,
            next_cursor: page.next_cursor,
            has_more: page.has_more,
            limit: page.limit,
            server_time,
        })
    }

    /// Whether this repository's backend ranks full-text matches.
    #[must_use]
    pub fn supports_full_text(&self) -> bool {
        supports_full_text(self.connection.get().get_database_backend())
    }

    /// Rows matching `term`, ranked by `ts_rank` on PostgreSQL (stemmed,
    /// stop words dropped, `"phrase"` and `-excluded` understood); on
    /// another backend the [`search`](Self::search) rows, unranked.
    ///
    /// # Errors
    ///
    /// [`ValidationException`](crate::exceptions::ValidationException)
    /// when `fields` is empty or names a column that is not searchable;
    /// the filter errors.
    pub async fn full_text_search(
        &self,
        term: &str,
        fields: &[&str],
        options: FullTextSearchOptions<E>,
    ) -> Result<Vec<E::Model>, AppError> {
        let backend = self.connection.get().get_database_backend();
        let searchable: Option<&[String]> = self.options.searchable_columns.as_deref();
        let mut condition: Condition = Condition::all();
        if let Some(text) = full_text_condition::<E>(
            term,
            fields,
            &options.full_text,
            backend,
            options.token_match,
            searchable,
        )? {
            condition = condition.add(text);
        }
        condition = condition.add(self.condition(&options.filters, options.where_.as_ref())?);
        let mut query = E::find().filter(condition);
        let rank: Option<Expr> = if options.order_by.is_some() {
            None
        } else {
            full_text_rank::<E>(term, fields, &options.full_text, backend, searchable)?
        };
        if let Some(rank) = rank {
            query = query.order_by(rank, Order::Desc);
        } else if let Some(column) = options.order_by {
            query = query.order_by(column, Self::direction(options.ascending));
        }
        if let Some(limit) = options.limit {
            query = query.limit(limit);
        }
        Ok(query.all(self.connection.get()).await?)
    }
}
