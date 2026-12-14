//! The bridge between a `SeaORM` entity and the panel: column metadata,
//! and the reads and writes the routes run, over typed [`AdminValue`]s.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::marker::PhantomData;

use chrono::{DateTime, Utc};
use indexmap::IndexMap;
use sea_orm::sea_query::{Expr, Func, LikeExpr};
use sea_orm::{
    ActiveModelBehavior, ActiveModelTrait, ColumnTrait, Condition, ConnectionTrait,
    DatabaseConnection, DatabaseTransaction, EntityTrait, IntoActiveModel, Iterable, ModelTrait,
    Order, PaginatorTrait, QueryFilter, QueryOrder, QuerySelect, QueryTrait, RelationTrait, SqlErr,
    TransactionTrait, Value,
};
use serde_json::{Map, Value as Json};
use uuid::Uuid;

use super::audit::{AdminAuditRecord, AdminAuditWrite};
pub use super::column::{AdminColumn, AdminForeignKey, ColumnKind};
pub(crate) use super::column::{admin_value, candidates};
use super::junction::replace_links;
use super::m2m::AdminLinks;
use super::value::AdminValue;
use crate::core::BoxFuture;
use crate::db::{
    AuditActionEnum, BaseRepository, Filters, TempestModel, TokenMatchEnum, audit_update_changes,
    escape_like, filters_condition, snapshot_model,
};
use crate::exceptions::AppError;

/// Columns the SDK mixins give a default, so a form never requires them:
/// `BaseModel`'s and `BaseUserModel.is_admin`.
const MIXIN_DEFAULTS: [&str; 5] = ["id", "is_active", "created_at", "updated_at", "is_admin"];

/// One row: every column's value, in the model's column order.
pub type AdminRow = IndexMap<String, AdminValue>;

/// A page of rows to read.
#[derive(Debug, Clone)]
pub struct PageQuery {
    /// Equality filters, as [`BaseRepository`] reads them.
    pub filters: Filters,
    /// An extra condition, the text search.
    pub condition: Option<Condition>,
    /// Column and direction; `None` is `created_at` descending.
    pub order: Option<(String, bool)>,
    /// Rows skipped.
    pub offset: u64,
    /// Most rows returned.
    pub limit: u64,
}

/// What [`AdminEntity::update`] did.
#[derive(Debug, Clone, PartialEq)]
pub enum AdminUpdate {
    /// The row as saved (or as it was, when nothing changed).
    Saved(AdminRow),
    /// `expected_updated_at` no longer matched: another save landed first.
    Conflict,
    /// The saved row fell outside the row scope; the write was rolled back.
    OutOfScope,
}

/// What [`AdminEntity::insert_in`] did with one row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AdminInsert {
    /// The row went in.
    Inserted,
    /// The row fell outside the scope; its savepoint was rolled back.
    OutOfScope,
    /// The database refused it (a unique or foreign-key constraint); its
    /// savepoint was rolled back.
    Refused,
}

/// What [`AdminEntity::update_many`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AdminBulkUpdate {
    /// How many rows the `UPDATE` touched.
    Updated(u64),
    /// The new value took a row out of the row scope; rolled back.
    OutOfScope,
    /// The database refused the value (a unique or foreign-key
    /// constraint); rolled back.
    Refused,
}

/// The reads and writes the panel runs on one model, object safe so a
/// site holds models of different types.
///
/// Implemented for every [`TempestModel`] by [`AdminModel::new`](super::AdminModel::new).
pub trait AdminEntity: Send + Sync {
    /// The Python class name (`ProductModel`).
    fn model_name(&self) -> &'static str;
    /// The table name, the model's URL slug.
    fn table_name(&self) -> String;
    /// Python's `audit_redacted_columns`: never stored by an audit entry.
    fn audit_redacted(&self) -> BTreeSet<&'static str>;
    /// Every column, in Python's mapper order.
    fn columns(&self) -> &[AdminColumn];
    /// Columns never shown: Python's `get_secret_columns()`.
    fn secret_columns(&self) -> &'static [&'static str];
    /// The text search over `fields`, `None` for a blank term.
    ///
    /// # Errors
    ///
    /// A `422` when a field is not a searchable column.
    fn search_condition(
        &self,
        term: &str,
        fields: &[String],
    ) -> Result<Option<Condition>, AppError>;
    /// The case-insensitive substring condition an autocomplete search
    /// builds over `fields` (whole stripped `term`, `OR`ed across known
    /// columns, `None` when blank or no column matches).
    fn autocomplete_condition(&self, term: &str, fields: &[String]) -> Option<Condition>;
    /// The condition `column = value`, bound as the column's type.
    ///
    /// # Errors
    ///
    /// A `500` when the entity has no column `column` or it takes no
    /// value of that shape.
    fn equals_condition(&self, column: &str, value: &AdminValue) -> Result<Condition, AppError>;
    /// Up to `limit` rows matching `condition` in storage order (no
    /// `ORDER BY`), as Python's `BaseRepository.list` and autocomplete do.
    fn list<'a>(
        &'a self,
        db: &'a DatabaseConnection,
        condition: Option<Condition>,
        limit: u64,
    ) -> BoxFuture<'a, Result<Vec<AdminRow>, AppError>>;
    /// How many rows match.
    fn count<'a>(
        &'a self,
        db: &'a DatabaseConnection,
        filters: &'a Filters,
        condition: Option<Condition>,
    ) -> BoxFuture<'a, Result<u64, AppError>>;
    /// How many rows match `condition`, read inside `transaction` so the
    /// writes it holds count.
    fn count_in<'a>(
        &'a self,
        transaction: &'a DatabaseTransaction,
        condition: Option<Condition>,
    ) -> BoxFuture<'a, Result<u64, AppError>>;
    /// One page of rows.
    fn page<'a>(
        &'a self,
        db: &'a DatabaseConnection,
        query: PageQuery,
    ) -> BoxFuture<'a, Result<Vec<AdminRow>, AppError>>;
    /// The row whose `column` equals `value`, inside `scope`.
    fn find<'a>(
        &'a self,
        db: &'a DatabaseConnection,
        column: &'a str,
        value: AdminValue,
        scope: Option<Condition>,
    ) -> BoxFuture<'a, Result<Option<AdminRow>, AppError>>;
    /// Insert a row; `values` include `id` and both timestamps, `links`
    /// the many-to-many sets stored in the same transaction. `Ok(None)`
    /// when the row would fall outside `scope`: nothing is written.
    fn insert<'a>(
        &'a self,
        db: &'a DatabaseConnection,
        values: Vec<(String, AdminValue)>,
        links: Vec<AdminLinks>,
        scope: Option<Condition>,
    ) -> BoxFuture<'a, Result<Option<AdminRow>, AppError>>;
    /// Insert a row inside `transaction`, in a savepoint of its own so a
    /// refused row leaves the others usable: one row of an import.
    fn insert_in<'a>(
        &'a self,
        transaction: &'a DatabaseTransaction,
        values: Vec<(String, AdminValue)>,
        scope: Option<Condition>,
    ) -> BoxFuture<'a, Result<AdminInsert, AppError>>;
    /// Update the row `id` and replace its `links`; a row that leaves
    /// `scope` is rolled back, links included.
    #[expect(
        clippy::too_many_arguments,
        reason = "Python's edit: values, links, version, clock and scope"
    )]
    fn update<'a>(
        &'a self,
        db: &'a DatabaseConnection,
        id: AdminValue,
        values: Vec<(String, AdminValue)>,
        links: Vec<AdminLinks>,
        expected_updated_at: Option<DateTime<Utc>>,
        now: DateTime<Utc>,
        scope: Option<Condition>,
    ) -> BoxFuture<'a, Result<AdminUpdate, AppError>>;
    /// Up to `limit` rows matching `condition`, by `created_at` then `id`:
    /// Python's `_m2m_order`.
    fn list_in_creation_order<'a>(
        &'a self,
        db: &'a DatabaseConnection,
        condition: Option<Condition>,
        limit: u64,
    ) -> BoxFuture<'a, Result<Vec<AdminRow>, AppError>>;
    /// Delete the rows `ids` inside `scope` and return how many went.
    fn delete<'a>(
        &'a self,
        db: &'a DatabaseConnection,
        ids: Vec<AdminValue>,
        scope: Option<Condition>,
    ) -> BoxFuture<'a, Result<u64, AppError>>;
    /// Set `values` (and `updated_at`) on the rows `ids` inside `scope`
    /// with one `UPDATE ... WHERE id IN (...)`, in a transaction rolled
    /// back when the change takes a row out of `scope` or the database
    /// refuses it.
    fn update_many<'a>(
        &'a self,
        db: &'a DatabaseConnection,
        ids: Vec<AdminValue>,
        values: Vec<(String, AdminValue)>,
        now: DateTime<Utc>,
        scope: Option<Condition>,
        audit: Option<AdminAuditWrite>,
    ) -> BoxFuture<'a, Result<AdminBulkUpdate, AppError>>;
    /// How many rows inside `scope` hold each of `keys` in `column`: one
    /// `SELECT column, COUNT(*) ... WHERE column IN (keys) GROUP BY column`.
    /// A key no row holds is left out.
    fn count_by<'a>(
        &'a self,
        db: &'a DatabaseConnection,
        column: &'a str,
        keys: Vec<AdminValue>,
        scope: Option<Condition>,
    ) -> BoxFuture<'a, Result<Vec<(AdminValue, u64)>, AppError>>;
    /// Set `is_active` on the rows `ids` inside `scope`, bumping
    /// `updated_at`; how many changed, or `Ok(None)` when the change took
    /// a row out of `scope` and was rolled back.
    fn set_active<'a>(
        &'a self,
        db: &'a DatabaseConnection,
        ids: Vec<AdminValue>,
        active: bool,
        now: DateTime<Utc>,
        scope: Option<Condition>,
    ) -> BoxFuture<'a, Result<Option<u64>, AppError>>;
}

/// Whether the database refused a write on a unique or foreign-key
/// constraint: SQLAlchemy's `IntegrityError`.
fn refused(error: &sea_orm::DbErr) -> bool {
    matches!(
        error.sql_err(),
        Some(SqlErr::UniqueConstraintViolation(_) | SqlErr::ForeignKeyConstraintViolation(_))
    )
}

/// `condition AND scope`, either side optional.
fn scoped(condition: Condition, scope: Option<Condition>) -> Condition {
    match scope {
        Some(scope) => condition.add(scope),
        None => condition,
    }
}

/// The [`AdminEntity`] of a [`TempestModel`].
pub(crate) struct EntityAdapter<E: TempestModel> {
    columns: Vec<AdminColumn>,
    entity: PhantomData<fn() -> E>,
}

impl<E: TempestModel> fmt::Debug for EntityAdapter<E> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("EntityAdapter")
            .field("model", &E::MODEL_NAME)
            .finish_non_exhaustive()
    }
}

fn column_of<E: EntityTrait>(name: &str) -> Option<E::Column> {
    E::Column::iter().find(|column| sea_orm::IdenStatic::as_str(column) == name)
}

/// A `500` for a model the panel cannot drive: a bug, never user input.
pub(crate) fn misuse(message: &str) -> AppError {
    tracing::error!(%message, "admin model misuse");
    AppError::default()
}

impl<E> EntityAdapter<E>
where
    E: TempestModel,
    E::Model: IntoActiveModel<E::ActiveModel> + Send + Sync,
    E::ActiveModel: ActiveModelTrait<Entity = E> + ActiveModelBehavior + Send,
{
    /// The adapter of `E`, its columns read once.
    pub(crate) fn new() -> Self {
        let mut names: Vec<String> = E::COLUMN_ORDER
            .iter()
            .map(|name| (*name).to_owned())
            .collect();
        for column in E::Column::iter() {
            let name: &str = sea_orm::IdenStatic::as_str(&column);
            if !names.iter().any(|known| known == name) {
                names.push(name.to_owned());
            }
        }
        let mut foreign_keys: BTreeMap<String, AdminForeignKey> = BTreeMap::new();
        for relation in E::Relation::iter() {
            let definition = relation.def();
            if definition.is_owner || definition.skip_fk {
                continue;
            }
            let table: String = definition.to_tbl.sea_orm_table().to_string();
            for (from, to) in definition.from_col.iter().zip(definition.to_col.iter()) {
                foreign_keys
                    .entry(from.to_string())
                    .or_insert_with(|| AdminForeignKey {
                        table: table.clone(),
                        column: to.to_string(),
                    });
            }
        }
        let columns: Vec<AdminColumn> = names
            .into_iter()
            .filter_map(|name| {
                let column: E::Column = column_of::<E>(&name)?;
                let definition = column.def();
                let foreign_key: Option<AdminForeignKey> = foreign_keys.get(&name).cloned();
                Some(AdminColumn {
                    kind: ColumnKind::of(definition.get_column_type()),
                    nullable: definition.is_null(),
                    has_default: definition.get_column_default().is_some()
                        || MIXIN_DEFAULTS.contains(&name.as_str()),
                    foreign_key,
                    unique: definition.is_unique(),
                    name,
                })
            })
            .collect();
        Self {
            columns,
            entity: PhantomData,
        }
    }

    fn row(&self, model: &E::Model) -> AdminRow {
        self.columns
            .iter()
            .filter_map(|column| {
                let found: E::Column = column_of::<E>(&column.name)?;
                Some((column.name.clone(), admin_value(model.get(found))))
            })
            .collect()
    }

    fn column(&self, name: &str) -> Result<(E::Column, ColumnKind), AppError> {
        let kind: ColumnKind = self
            .columns
            .iter()
            .find(|column| column.name == name)
            .map_or(ColumnKind::Other, |column| column.kind);
        column_of::<E>(name)
            .map(|column| (column, kind))
            .ok_or_else(|| misuse(&format!("{} has no column {name}", E::MODEL_NAME)))
    }

    fn assign(
        &self,
        active: &mut E::ActiveModel,
        name: &str,
        value: &AdminValue,
    ) -> Result<(), AppError> {
        let (column, kind) = self.column(name)?;
        for candidate in candidates(value, kind) {
            if active.try_set(column, candidate).is_ok() {
                return Ok(());
            }
        }
        Err(misuse(&format!(
            "{}.{name} does not accept {value:?}",
            E::MODEL_NAME
        )))
    }

    fn sea_value(&self, name: &str, value: &AdminValue) -> Result<Value, AppError> {
        let (_, kind) = self.column(name)?;
        candidates(value, kind)
            .into_iter()
            .next()
            .ok_or_else(|| misuse(&format!("{}.{name} takes no value", E::MODEL_NAME)))
    }

    /// How many of the rows `condition` names are inside `scope`.
    async fn reachable<C: ConnectionTrait>(
        connection: &C,
        condition: Condition,
        scope: Condition,
    ) -> Result<u64, AppError> {
        Ok(E::find()
            .filter(condition.add(scope))
            .count(connection)
            .await?)
    }

    /// The snapshot of every row `condition` names, in storage order.
    async fn snapshots(
        transaction: &DatabaseTransaction,
        condition: Condition,
    ) -> Result<Vec<Map<String, Json>>, AppError> {
        let rows: Vec<E::Model> = E::find().filter(condition).all(transaction).await?;
        Ok(rows.iter().map(snapshot_model::<E>).collect())
    }

    /// Python's `audit_model.for_update(row, before[row.id], actor=...)`
    /// for each row a bulk edit changed, in the order they were read.
    async fn audit_updates(
        transaction: &DatabaseTransaction,
        condition: Condition,
        before: Vec<Map<String, Json>>,
        audit: AdminAuditWrite,
    ) -> Result<(), AppError> {
        let after: Vec<Map<String, Json>> = Self::snapshots(transaction, condition).await?;
        for previous in before {
            let Some(current) = after.iter().find(|row| row.get("id") == previous.get("id")) else {
                continue;
            };
            let entity_id: String = previous
                .get("id")
                .and_then(Json::as_str)
                .unwrap_or_default()
                .to_owned();
            let record = AdminAuditRecord {
                id: (audit.uuid_factory)(),
                at: audit.at,
                entity: E::MODEL_NAME.to_owned(),
                entity_id,
                action: AuditActionEnum::Update,
                changes: Json::Object(audit_update_changes::<E>(&previous, current)),
                actor: audit.actor.clone(),
                context: None,
            };
            audit.log.record(transaction, record).await?;
        }
        Ok(())
    }

    async fn update_on<C: ConnectionTrait + TransactionTrait<Transaction = DatabaseTransaction>>(
        &self,
        connection: &C,
        key: Value,
        values: &[(String, AdminValue)],
        expected_updated_at: Option<DateTime<Utc>>,
        now: DateTime<Utc>,
    ) -> Result<Option<E::Model>, AppError> {
        if let Some(expected) = expected_updated_at {
            let claimed: u64 = E::update_many()
                .col_expr(E::updated_at_column(), Expr::col(E::updated_at_column()))
                .filter(E::id_column().eq(key.clone()))
                .filter(E::updated_at_column().eq(expected))
                .exec(connection)
                .await?
                .rows_affected;
            if claimed == 0 {
                return Ok(None);
            }
        }
        let Some(current) = E::find()
            .filter(E::id_column().eq(key))
            .one(connection)
            .await?
        else {
            return Err(BaseRepository::<E, C>::new(connection).not_found());
        };
        let mut active: E::ActiveModel = current.clone().into_active_model();
        let mut changed: bool = false;
        for (name, value) in values {
            let (column, _) = self.column(name)?;
            if admin_value(current.get(column)) != *value {
                self.assign(&mut active, name, value)?;
                changed = true;
            }
        }
        if !changed {
            return Ok(Some(current));
        }
        self.assign(&mut active, "updated_at", &AdminValue::DateTime(now))?;
        Ok(Some(
            BaseRepository::<E, C>::new(connection)
                .update(active)
                .await?,
        ))
    }

    fn ids_condition(&self, ids: &[AdminValue]) -> Result<Condition, AppError> {
        let values: Vec<Value> = ids
            .iter()
            .map(|id| self.sea_value("id", id))
            .collect::<Result<_, _>>()?;
        Ok(Condition::all().add(E::id_column().is_in(values)))
    }
}

impl<E> AdminEntity for EntityAdapter<E>
where
    E: TempestModel,
    E::Model: IntoActiveModel<E::ActiveModel> + Send + Sync,
    E::ActiveModel: ActiveModelTrait<Entity = E> + ActiveModelBehavior + Send,
{
    fn model_name(&self) -> &'static str {
        E::MODEL_NAME
    }

    fn table_name(&self) -> String {
        E::default().table_name().to_owned()
    }

    fn audit_redacted(&self) -> BTreeSet<&'static str> {
        crate::db::audit_redacted_columns::<E>()
    }

    fn columns(&self) -> &[AdminColumn] {
        &self.columns
    }

    fn secret_columns(&self) -> &'static [&'static str] {
        E::SECRET_COLUMNS
    }

    fn search_condition(
        &self,
        term: &str,
        fields: &[String],
    ) -> Result<Option<Condition>, AppError> {
        let names: Vec<&str> = fields.iter().map(String::as_str).collect();
        crate::db::like_search_condition::<E>(term, &names, TokenMatchEnum::All, None)
    }

    fn autocomplete_condition(&self, term: &str, fields: &[String]) -> Option<Condition> {
        use sea_orm::sea_query::ExprTrait;

        if term.is_empty() {
            return None;
        }
        let pattern: String = format!("%{}%", escape_like(term)).to_lowercase();
        let mut any_column: Condition = Condition::any();
        let mut added: bool = false;
        for field in fields {
            let Some(column) = column_of::<E>(field) else {
                continue;
            };
            let lowered: Expr = Func::lower(Expr::col((E::default(), column))).into();
            any_column = any_column.add(lowered.like(LikeExpr::new(pattern.clone()).escape('\\')));
            added = true;
        }
        added.then_some(any_column)
    }

    fn equals_condition(&self, column: &str, value: &AdminValue) -> Result<Condition, AppError> {
        let (found, _) = self.column(column)?;
        let bound: Value = self.sea_value(column, value)?;
        Ok(Condition::all().add(found.eq(bound)))
    }

    fn list<'a>(
        &'a self,
        db: &'a DatabaseConnection,
        condition: Option<Condition>,
        limit: u64,
    ) -> BoxFuture<'a, Result<Vec<AdminRow>, AppError>> {
        Box::pin(async move {
            let mut query = E::find();
            if let Some(extra) = condition {
                query = query.filter(extra);
            }
            let models: Vec<E::Model> = query.limit(limit).all(db).await?;
            Ok(models.iter().map(|model| self.row(model)).collect())
        })
    }

    fn count<'a>(
        &'a self,
        db: &'a DatabaseConnection,
        filters: &'a Filters,
        condition: Option<Condition>,
    ) -> BoxFuture<'a, Result<u64, AppError>> {
        Box::pin(async move {
            let mut filter: Condition = filters_condition::<E>(filters)?;
            if let Some(extra) = condition {
                filter = filter.add(extra);
            }
            Ok(E::find().filter(filter).count(db).await?)
        })
    }

    fn count_in<'a>(
        &'a self,
        transaction: &'a DatabaseTransaction,
        condition: Option<Condition>,
    ) -> BoxFuture<'a, Result<u64, AppError>> {
        Box::pin(async move {
            Ok(E::find()
                .filter(condition.unwrap_or_else(Condition::all))
                .count(transaction)
                .await?)
        })
    }

    fn page<'a>(
        &'a self,
        db: &'a DatabaseConnection,
        query: PageQuery,
    ) -> BoxFuture<'a, Result<Vec<AdminRow>, AppError>> {
        Box::pin(async move {
            let mut filter: Condition = filters_condition::<E>(&query.filters)?;
            if let Some(extra) = query.condition {
                filter = filter.add(extra);
            }
            let (column, order) = match &query.order {
                None => (E::created_at_column(), Order::Desc),
                Some((name, ascending)) => (
                    self.column(name)?.0,
                    if *ascending { Order::Asc } else { Order::Desc },
                ),
            };
            let models: Vec<E::Model> = E::find()
                .filter(filter)
                .order_by(column, order)
                .offset(query.offset)
                .limit(query.limit)
                .all(db)
                .await?;
            Ok(models.iter().map(|model| self.row(model)).collect())
        })
    }

    fn find<'a>(
        &'a self,
        db: &'a DatabaseConnection,
        column: &'a str,
        value: AdminValue,
        scope: Option<Condition>,
    ) -> BoxFuture<'a, Result<Option<AdminRow>, AppError>> {
        Box::pin(async move {
            let (found, kind) = self.column(column)?;
            if kind == ColumnKind::Uuid && !matches!(value, AdminValue::Uuid(_)) {
                return Ok(None);
            }
            let bound: Value = self.sea_value(column, &value)?;
            let model: Option<E::Model> = E::find()
                .filter(scoped(Condition::all().add(found.eq(bound)), scope))
                .one(db)
                .await?;
            Ok(model.map(|model| self.row(&model)))
        })
    }

    fn insert<'a>(
        &'a self,
        db: &'a DatabaseConnection,
        values: Vec<(String, AdminValue)>,
        links: Vec<AdminLinks>,
        scope: Option<Condition>,
    ) -> BoxFuture<'a, Result<Option<AdminRow>, AppError>> {
        Box::pin(async move {
            let mut active: E::ActiveModel = E::ActiveModel::default();
            for (name, value) in &values {
                self.assign(&mut active, name, value)?;
            }
            if scope.is_none() && links.is_empty() {
                let stored: E::Model = BaseRepository::<E>::new(db).add(active).await?;
                return Ok(Some(self.row(&stored)));
            }
            let transaction: DatabaseTransaction = db.begin().await?;
            let stored: E::Model = BaseRepository::<E, DatabaseTransaction>::new(&transaction)
                .add(active)
                .await?;
            let row: AdminRow = self.row(&stored);
            let id: AdminValue = row.get("id").cloned().unwrap_or(AdminValue::None);
            replace_links(&transaction, &id, &links).await?;
            if let Some(scope) = scope {
                let key: Condition =
                    Condition::all().add(E::id_column().eq(stored.get(E::id_column())));
                if Self::reachable(&transaction, key, scope).await? == 0 {
                    transaction.rollback().await?;
                    return Ok(None);
                }
            }
            transaction.commit().await?;
            Ok(Some(row))
        })
    }

    fn insert_in<'a>(
        &'a self,
        transaction: &'a DatabaseTransaction,
        values: Vec<(String, AdminValue)>,
        scope: Option<Condition>,
    ) -> BoxFuture<'a, Result<AdminInsert, AppError>> {
        Box::pin(async move {
            let mut active: E::ActiveModel = E::ActiveModel::default();
            for (name, value) in &values {
                self.assign(&mut active, name, value)?;
            }
            let savepoint: DatabaseTransaction = transaction.begin().await?;
            let stored: E::Model = match active.insert(&savepoint).await {
                Ok(stored) => stored,
                Err(error) if refused(&error) => {
                    savepoint.rollback().await?;
                    return Ok(AdminInsert::Refused);
                }
                Err(error) => return Err(error.into()),
            };
            if let Some(scope) = scope {
                let key: Condition =
                    Condition::all().add(E::id_column().eq(stored.get(E::id_column())));
                if Self::reachable(&savepoint, key, scope).await? == 0 {
                    savepoint.rollback().await?;
                    return Ok(AdminInsert::OutOfScope);
                }
            }
            savepoint.commit().await?;
            Ok(AdminInsert::Inserted)
        })
    }

    fn update<'a>(
        &'a self,
        db: &'a DatabaseConnection,
        id: AdminValue,
        values: Vec<(String, AdminValue)>,
        links: Vec<AdminLinks>,
        expected_updated_at: Option<DateTime<Utc>>,
        now: DateTime<Utc>,
        scope: Option<Condition>,
    ) -> BoxFuture<'a, Result<AdminUpdate, AppError>> {
        Box::pin(async move {
            let key: Value = self.sea_value("id", &id)?;
            if scope.is_none() && links.is_empty() {
                return Ok(self
                    .update_on(db, key, &values, expected_updated_at, now)
                    .await?
                    .map_or(AdminUpdate::Conflict, |stored| {
                        AdminUpdate::Saved(self.row(&stored))
                    }));
            }
            let transaction: DatabaseTransaction = db.begin().await?;
            let Some(stored) = self
                .update_on(&transaction, key.clone(), &values, expected_updated_at, now)
                .await?
            else {
                transaction.rollback().await?;
                return Ok(AdminUpdate::Conflict);
            };
            replace_links(&transaction, &id, &links).await?;
            if let Some(scope) = scope {
                let named: Condition = Condition::all().add(E::id_column().eq(key));
                if Self::reachable(&transaction, named, scope).await? == 0 {
                    transaction.rollback().await?;
                    return Ok(AdminUpdate::OutOfScope);
                }
            }
            transaction.commit().await?;
            Ok(AdminUpdate::Saved(self.row(&stored)))
        })
    }

    fn list_in_creation_order<'a>(
        &'a self,
        db: &'a DatabaseConnection,
        condition: Option<Condition>,
        limit: u64,
    ) -> BoxFuture<'a, Result<Vec<AdminRow>, AppError>> {
        Box::pin(async move {
            let mut query = E::find();
            if let Some(extra) = condition {
                query = query.filter(extra);
            }
            let models: Vec<E::Model> = query
                .order_by(E::created_at_column(), Order::Asc)
                .order_by(E::id_column(), Order::Asc)
                .limit(limit)
                .all(db)
                .await?;
            Ok(models.iter().map(|model| self.row(model)).collect())
        })
    }

    fn delete<'a>(
        &'a self,
        db: &'a DatabaseConnection,
        ids: Vec<AdminValue>,
        scope: Option<Condition>,
    ) -> BoxFuture<'a, Result<u64, AppError>> {
        Box::pin(async move {
            let condition: Condition = scoped(self.ids_condition(&ids)?, scope);
            Ok(E::delete_many()
                .filter(condition)
                .exec(db)
                .await?
                .rows_affected)
        })
    }

    fn update_many<'a>(
        &'a self,
        db: &'a DatabaseConnection,
        ids: Vec<AdminValue>,
        values: Vec<(String, AdminValue)>,
        now: DateTime<Utc>,
        scope: Option<Condition>,
        audit: Option<AdminAuditWrite>,
    ) -> BoxFuture<'a, Result<AdminBulkUpdate, AppError>> {
        Box::pin(async move {
            let condition: Condition = self.ids_condition(&ids)?;
            let mut update = E::update_many().col_expr(E::updated_at_column(), Expr::value(now));
            for (name, value) in &values {
                let (column, _) = self.column(name)?;
                update = update.col_expr(column, Expr::value(self.sea_value(name, value)?));
            }
            let filter: Condition = match &scope {
                Some(scope) => condition.clone().add(scope.clone()),
                None => condition.clone(),
            };
            let transaction: DatabaseTransaction = db.begin().await?;
            let before: Vec<Map<String, Json>> = match &audit {
                Some(_) => Self::snapshots(&transaction, filter.clone()).await?,
                None => Vec::new(),
            };
            let touched: u64 = match update.filter(filter).exec(&transaction).await {
                Ok(result) => result.rows_affected,
                Err(error)
                    if matches!(
                        error.sql_err(),
                        Some(
                            SqlErr::UniqueConstraintViolation(_)
                                | SqlErr::ForeignKeyConstraintViolation(_)
                        )
                    ) =>
                {
                    transaction.rollback().await?;
                    return Ok(AdminBulkUpdate::Refused);
                }
                Err(error) => return Err(error.into()),
            };
            if let Some(scope) = scope
                && Self::reachable(&transaction, condition.clone(), scope).await? < touched
            {
                transaction.rollback().await?;
                return Ok(AdminBulkUpdate::OutOfScope);
            }
            if let Some(audit) = audit {
                Self::audit_updates(&transaction, condition, before, audit).await?;
            }
            transaction.commit().await?;
            Ok(AdminBulkUpdate::Updated(touched))
        })
    }

    fn count_by<'a>(
        &'a self,
        db: &'a DatabaseConnection,
        column: &'a str,
        keys: Vec<AdminValue>,
        scope: Option<Condition>,
    ) -> BoxFuture<'a, Result<Vec<(AdminValue, u64)>, AppError>> {
        Box::pin(async move {
            let (found, kind) = self.column(column)?;
            let values: Vec<Value> = keys
                .iter()
                .map(|key| self.sea_value(column, key))
                .collect::<Result<_, _>>()?;
            let condition: Condition = scoped(Condition::all().add(found.is_in(values)), scope);
            let statement = E::find()
                .select_only()
                .column_as(found, "key")
                .column_as(Expr::from(Func::count(Expr::col(found))), "total")
                .filter(condition)
                .group_by(found)
                .build(db.get_database_backend());
            let mut counts: Vec<(AdminValue, u64)> = Vec::new();
            for row in db.query_all_raw(statement).await? {
                let key: AdminValue = match kind {
                    ColumnKind::Uuid => row
                        .try_get::<Option<Uuid>>("", "key")?
                        .map_or(AdminValue::None, AdminValue::Uuid),
                    ColumnKind::Int => row
                        .try_get::<Option<i64>>("", "key")?
                        .map_or(AdminValue::None, AdminValue::Int),
                    _ => row
                        .try_get::<Option<String>>("", "key")?
                        .map_or(AdminValue::None, AdminValue::Text),
                };
                let total: i64 = row.try_get("", "total")?;
                counts.push((key, u64::try_from(total).unwrap_or_default()));
            }
            Ok(counts)
        })
    }

    fn set_active<'a>(
        &'a self,
        db: &'a DatabaseConnection,
        ids: Vec<AdminValue>,
        active: bool,
        now: DateTime<Utc>,
        scope: Option<Condition>,
    ) -> BoxFuture<'a, Result<Option<u64>, AppError>> {
        Box::pin(async move {
            let condition: Condition = self.ids_condition(&ids)?;
            let update = || {
                E::update_many()
                    .col_expr(E::is_active_column(), Expr::value(active))
                    .col_expr(E::updated_at_column(), Expr::value(now))
            };
            let Some(scope) = scope else {
                return Ok(Some(
                    update().filter(condition).exec(db).await?.rows_affected,
                ));
            };
            let transaction: DatabaseTransaction = db.begin().await?;
            let touched: u64 = update()
                .filter(condition.clone().add(scope.clone()))
                .exec(&transaction)
                .await?
                .rows_affected;
            if Self::reachable(&transaction, condition, scope).await? < touched {
                transaction.rollback().await?;
                return Ok(None);
            }
            transaction.commit().await?;
            Ok(Some(touched))
        })
    }
}

/// `true` when `identity` reads as a UUID: the lookup Python's
/// `_identity_value` builds.
pub(crate) fn identity_value(identity: &str) -> AdminValue {
    Uuid::parse_str(identity)
        .map_or_else(|_| AdminValue::Text(identity.to_owned()), AdminValue::Uuid)
}
