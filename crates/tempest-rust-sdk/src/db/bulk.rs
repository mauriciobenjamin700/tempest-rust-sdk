//! The batch and set-based writes of [`BaseRepository`]: `update_many`,
//! `bulk_update`, `update_returning`, `bulk_create_values`, `bulk_upsert`
//! and `delete_batch`.

use sea_orm::sea_query::{OnConflict, SimpleExpr};
use sea_orm::{
    ActiveModelBehavior, ActiveModelTrait, ColumnTrait, Condition, ConnectionTrait,
    DatabaseTransaction, EntityTrait, IdenStatic, IntoActiveModel, Iterable, PrimaryKeyToColumn,
    QueryFilter, TransactionTrait,
};
use serde_json::{Map, Value as Json};

use crate::db::expressions::{F, Values, column_of, column_type};
use crate::db::filters::Filters;
use crate::db::model::{TempestModel, stamp, utc_now};
use crate::db::q::Where;
use crate::db::repository::BaseRepository;
use crate::db::signals::{RepositorySignalEnum, SignalInstance, emit};
use crate::db::values::{DatetimeText, python_json};
use crate::exceptions::AppError;

/// What `bulk_upsert` does with a row whose conflict columns already
/// exist: Python's `on_conflict`, `update_columns` and `set_`.
#[derive(Debug, Clone, PartialEq, Default)]
pub enum UpsertConflict {
    /// Overwrite every column except the conflict columns and the
    /// primary key with the incoming value (`on_conflict="update"`).
    #[default]
    UpdateAll,
    /// Overwrite only these columns with the incoming value
    /// (`update_columns=[...]`).
    Update(Vec<String>),
    /// Write these expressions; [`F::excluded`] is the incoming value
    /// (`set_=...`).
    Set(Values),
    /// Keep the existing row (`on_conflict="nothing"`).
    Nothing,
}

/// A programming error Python raises as `ValueError`: logged, and the
/// caller gets the `500` an unhandled `ValueError` answers.
fn misuse(message: &str) -> AppError {
    tracing::error!(message, "repository misuse");
    AppError::default()
}

impl<E, C> BaseRepository<'_, E, C>
where
    E: TempestModel,
    E::Model: IntoActiveModel<E::ActiveModel> + Send + Sync,
    E::ActiveModel: ActiveModelTrait<Entity = E> + ActiveModelBehavior + Send,
    C: ConnectionTrait + TransactionTrait<Transaction = DatabaseTransaction>,
{
    /// The conflict error of a batch insert.
    pub(crate) fn bulk_create_conflict(&self) -> AppError {
        self.conflict(
            self.options.bulk_create_conflict_exception,
            self.options.bulk_create_conflict_message.as_ref(),
            format!("Conflict creating {} batch", E::MODEL_NAME),
        )
    }

    /// The conflict error of a batch or set-based update.
    pub(crate) fn bulk_update_conflict(&self) -> AppError {
        self.conflict(
            self.options.bulk_update_conflict_exception,
            self.options.bulk_update_conflict_message.as_ref(),
            format!("Conflict updating {} batch", E::MODEL_NAME),
        )
    }

    /// Save the changes of every record in one transaction: all or none.
    ///
    /// Every `pre_save` runs before anything is written and every
    /// `post_save` after the commit, as in Python.
    ///
    /// # Errors
    ///
    /// A handler's error; the not-found error when a row is gone; the
    /// bulk update conflict error when a constraint is broken. Nothing is
    /// saved then.
    pub async fn update_many(
        &self,
        models: Vec<E::ActiveModel>,
    ) -> Result<Vec<E::Model>, AppError> {
        for model in &models {
            emit::<E>(
                RepositorySignalEnum::PreSave,
                SignalInstance::Unsaved(model.clone()),
            )
            .await?;
        }
        let probes: Vec<_> = models
            .iter()
            .map(|model| self.tenant_probe(model))
            .collect();
        for probe in probes {
            self.check_instance_write(probe).await?;
        }
        let transaction: DatabaseTransaction = self.connection.get().begin().await?;
        let mut stored: Vec<E::Model> = Vec::with_capacity(models.len());
        for model in models {
            match model.update(&transaction).await {
                Ok(row) => stored.push(row),
                Err(error) => {
                    transaction.rollback().await?;
                    return Err(match error {
                        sea_orm::DbErr::RecordNotUpdated => self.not_found(),
                        error => {
                            Self::write_error(error, "update_many", self.bulk_update_conflict())
                        }
                    });
                }
            }
        }
        transaction.commit().await?;
        for row in &stored {
            emit::<E>(
                RepositorySignalEnum::PostSave,
                SignalInstance::Stored(row.clone()),
            )
            .await?;
        }
        Ok(stored)
    }

    /// The `SET` of a set-based update: `values`, plus `updated_at` when
    /// the caller left it out, as SQLAlchemy's `onupdate`.
    fn update_set(values: &Values) -> Result<Vec<(E::Column, SimpleExpr)>, AppError> {
        let mut set: Vec<(E::Column, SimpleExpr)> = Vec::with_capacity(values.len() + 1);
        for (name, value) in values.iter() {
            let column: E::Column = column_of::<E>(name)?;
            set.push((column, value.resolve::<E>(name, &column_type::<E>(column))?));
        }
        let updated_at: E::Column = E::updated_at_column();
        if !values
            .iter()
            .any(|(name, _)| column_named_eq::<E>(name, updated_at))
        {
            set.push((
                updated_at,
                SimpleExpr::from(sea_orm::Value::from(utc_now())),
            ));
        }
        Ok(set)
    }

    /// Update every row matching `filters` with `values`, in one
    /// statement, and return how many changed.
    ///
    /// No signal fires and no row is loaded. [`F`] values are computed by
    /// the database: `F::new("stock") - 1` has no lost update.
    ///
    /// # Errors
    ///
    /// A `500` for empty `filters` (Python's `ValueError`: pass an
    /// explicit condition to touch every row) or an unknown column; the
    /// filter errors; the bulk update conflict error.
    pub async fn bulk_update(&self, filters: &Filters, values: &Values) -> Result<u64, AppError> {
        self.check_tenant_values(values)?;
        if filters.is_empty() {
            return Err(misuse(
                "bulk_update requires non-empty filters; pass an explicit truthy condition to update every row.",
            ));
        }
        let condition: Condition = self.condition(filters, None)?;
        let mut update = E::update_many().filter(condition);
        for (column, value) in Self::update_set(values)? {
            update = update.col_expr(column, value);
        }
        update
            .exec(self.connection.get())
            .await
            .map(|result| result.rows_affected)
            .map_err(|error| Self::write_error(error, "bulk_update", self.bulk_update_conflict()))
    }

    /// Update every row matching `filters` and `where_` with `values` and
    /// return the `returning` columns of each changed row.
    ///
    /// Each row is a JSON object in `returning`'s order; a timestamp is
    /// its `isoformat()` and a UUID its text, where Python hands back the
    /// objects.
    ///
    /// # Errors
    ///
    /// A `500` for an empty `returning`, for no filter and no `where_`, or
    /// for an unknown column; the filter errors; the bulk update conflict
    /// error.
    pub async fn update_returning(
        &self,
        filters: &Filters,
        values: &Values,
        returning: &[&str],
        where_: Option<&Where>,
    ) -> Result<Vec<Map<String, Json>>, AppError> {
        if returning.is_empty() {
            return Err(misuse("update_returning requires at least one column"));
        }
        if filters.is_empty() && where_.is_none() {
            return Err(misuse(
                "update_returning requires non-empty filters or a where clause; pass an explicit truthy condition to update every row.",
            ));
        }
        self.check_tenant_values(values)?;
        let columns: Vec<E::Column> = returning
            .iter()
            .map(|name| column_of::<E>(name))
            .collect::<Result<_, _>>()?;
        let condition: Condition = self.condition(filters, where_)?;
        let mut update = E::update_many().filter(condition);
        for (column, value) in Self::update_set(values)? {
            update = update.col_expr(column, value);
        }
        let rows: Vec<E::Model> = update
            .exec_with_returning(self.connection.get())
            .await
            .map_err(|error| {
                Self::write_error(error, "update_returning", self.bulk_update_conflict())
            })?;
        Ok(rows
            .into_iter()
            .map(|row| {
                let active: E::ActiveModel = row.into_active_model();
                returning
                    .iter()
                    .zip(&columns)
                    .map(|(name, column)| {
                        let value: sea_orm::Value = active
                            .get(*column)
                            .into_value()
                            .unwrap_or(sea_orm::Value::Bool(None));
                        (
                            (*name).to_owned(),
                            python_json(&value, DatetimeText::IsoFormat),
                        )
                    })
                    .collect()
            })
            .collect())
    }

    /// The active models of `rows`, with the defaults an insert fills.
    fn insert_rows(rows: &[Map<String, Json>]) -> Result<Vec<E::ActiveModel>, AppError> {
        rows.iter()
            .map(|row| {
                let mut active: E::ActiveModel = E::ActiveModel::default();
                for (name, value) in row {
                    let column: E::Column = column_of::<E>(name)?;
                    let bound: SimpleExpr =
                        F::Literal(value.clone()).resolve::<E>(name, &column_type::<E>(column))?;
                    let SimpleExpr::Value(bound) = bound else {
                        return Err(AppError::default());
                    };
                    if !narrowings(&bound)
                        .into_iter()
                        .any(|value| active.try_set(column, value).is_ok())
                    {
                        tracing::error!(column = name.as_str(), "value does not fit the column");
                        return Err(AppError::default());
                    }
                }
                Ok(stamp::<E, _>(active, true))
            })
            .collect()
    }

    /// Insert every row, given as column-to-value objects, in one
    /// statement, and return how many.
    ///
    /// No signal fires. Each row gets the defaults an insert fills (`id`,
    /// `is_active`, the timestamps), as SQLAlchemy's column defaults.
    ///
    /// # Errors
    ///
    /// A `500` for no rows or an unknown column; the bulk create conflict
    /// error, and then nothing is inserted.
    pub async fn bulk_create_values(&self, rows: &[Map<String, Json>]) -> Result<u64, AppError> {
        if rows.is_empty() {
            return Err(misuse("bulk_create_values requires at least one row."));
        }
        let transaction: DatabaseTransaction = self.connection.get().begin().await?;
        let mut count: u64 = 0;
        for group in Self::row_groups(Self::insert_rows(&self.tenant_rows(rows))?) {
            let size: u64 = u64::try_from(group.len()).unwrap_or(u64::MAX);
            match E::insert_many(group)
                .exec_without_returning(&transaction)
                .await
            {
                Ok(affected) => count += if affected == 0 { size } else { affected },
                Err(error) => {
                    transaction.rollback().await?;
                    return Err(Self::write_error(
                        error,
                        "bulk_create_values",
                        self.bulk_create_conflict(),
                    ));
                }
            }
        }
        transaction.commit().await?;
        Ok(count)
    }

    /// `actives` cut into runs of consecutive rows that set the same
    /// columns.
    ///
    /// One multi-row `INSERT` takes one column list; a column a row
    /// leaves out would be written `NULL` instead of getting its default,
    /// where SQLAlchemy fills each row's own defaults.
    fn row_groups(actives: Vec<E::ActiveModel>) -> Vec<Vec<E::ActiveModel>> {
        let mut groups: Vec<Vec<E::ActiveModel>> = Vec::new();
        let mut current: Vec<bool> = Vec::new();
        for active in actives {
            let mask: Vec<bool> = E::Column::iter()
                .map(|column| active.get(column).is_set())
                .collect();
            match groups.last_mut() {
                Some(group) if mask == current => group.push(active),
                _ => {
                    current = mask;
                    groups.push(vec![active]);
                }
            }
        }
        groups
    }

    /// The `ON CONFLICT` of an upsert on `conflict_columns`.
    fn on_conflict(
        &self,
        conflict_columns: &[&str],
        conflict: &UpsertConflict,
    ) -> Result<OnConflict, AppError> {
        let targets: Vec<E::Column> = conflict_columns
            .iter()
            .map(|name| column_of::<E>(name))
            .collect::<Result<_, _>>()?;
        let mut clause: OnConflict = OnConflict::columns(targets);
        match conflict {
            UpsertConflict::Nothing => {
                clause.do_nothing();
            }
            UpsertConflict::Set(values) => {
                if values.is_empty() {
                    return Err(misuse(
                        "bulk_upsert: no column to update on conflict; use on_conflict='nothing' to keep existing rows.",
                    ));
                }
                for (name, value) in values.iter() {
                    let column: E::Column = column_of::<E>(name)?;
                    clause.value(column, value.resolve::<E>(name, &column_type::<E>(column))?);
                }
            }
            UpsertConflict::UpdateAll | UpsertConflict::Update(_) => {
                let names: Vec<String> = if let UpsertConflict::Update(names) = conflict {
                    names.clone()
                } else {
                    let primary: Vec<&str> = E::PrimaryKey::iter()
                        .map(|key| key.into_column().as_str())
                        .collect();
                    E::Column::iter()
                        .filter(|column| !primary.contains(&column.as_str()))
                        .map(|column| column.as_str().to_owned())
                        .filter(|name| !conflict_columns.contains(&name.as_str()))
                        .collect()
                };
                if names.is_empty() {
                    return Err(misuse(
                        "bulk_upsert: no column to update on conflict; use on_conflict='nothing' to keep existing rows.",
                    ));
                }
                let columns: Vec<E::Column> = names
                    .iter()
                    .map(|name| column_of::<E>(name))
                    .collect::<Result<_, _>>()?;
                clause.update_columns(columns);
            }
        }
        if !matches!(conflict, UpsertConflict::Nothing)
            && let Some((column, tenant_id)) = self.tenant_column()
        {
            clause.action_and_where(sea_orm::sea_query::ExprTrait::eq(
                sea_orm::sea_query::Expr::col((E::default(), column)),
                tenant_id,
            ));
        }
        Ok(clause)
    }

    /// Insert every row, or resolve its conflict on `conflict_columns` as
    /// `conflict` says, in one statement, and return the rows written.
    ///
    /// With [`UpsertConflict::Nothing`], the rows kept as they were are not
    /// returned. No signal fires. Python's `returning="rows"`; the count
    /// and the ids are `len()` and the `id` of these rows
    /// (`returning="count"` / `"ids"`).
    ///
    /// # Errors
    ///
    /// A `500` for no rows, an unknown column or nothing to update (Python's
    /// `ValueError`); the bulk create conflict error.
    pub async fn bulk_upsert(
        &self,
        rows: &[Map<String, Json>],
        conflict_columns: &[&str],
        conflict: &UpsertConflict,
    ) -> Result<Vec<E::Model>, AppError> {
        if rows.is_empty() {
            return Err(misuse("bulk_upsert requires at least one row."));
        }
        let clause: OnConflict = self.on_conflict(conflict_columns, conflict)?;
        let transaction: DatabaseTransaction = self.connection.get().begin().await?;
        let mut written: Vec<E::Model> = Vec::with_capacity(rows.len());
        for group in Self::row_groups(Self::insert_rows(&self.tenant_rows(rows))?) {
            match E::insert_many(group)
                .on_conflict(clause.clone())
                .exec_with_returning(&transaction)
                .await
            {
                Ok(rows) => written.extend(rows),
                Err(error) => {
                    transaction.rollback().await?;
                    return Err(Self::write_error(
                        error,
                        "bulk_upsert",
                        self.bulk_create_conflict(),
                    ));
                }
            }
        }
        transaction.commit().await?;
        Ok(written)
    }

    /// Delete the records with these ids, in one statement, and return
    /// how many. No signal fires.
    ///
    /// # Errors
    ///
    /// A database error.
    pub async fn delete_batch<V>(&self, ids: impl IntoIterator<Item = V>) -> Result<u64, AppError>
    where
        V: Into<sea_orm::Value>,
    {
        Ok(E::delete_many()
            .filter(self.scoped(Condition::all().add(E::id_column().is_in(ids))))
            .exec(self.connection.get())
            .await?
            .rows_affected)
    }
}

/// Whether `name` names `column` of `E`.
fn column_named_eq<E: EntityTrait>(name: &str, column: E::Column) -> bool {
    crate::db::repository::column_named::<E>(name)
        .is_some_and(|named| named.as_str() == column.as_str())
}

/// `value` and the narrower integer and float types it also fits: the
/// field type of the model decides which one `try_set` takes.
fn narrowings(value: &sea_orm::Value) -> Vec<sea_orm::Value> {
    use sea_orm::Value as V;
    let mut values: Vec<V> = vec![value.clone()];
    match *value {
        V::BigInt(Some(number)) => {
            values.extend(i32::try_from(number).ok().map(|small| V::Int(Some(small))));
            values.extend(
                i16::try_from(number)
                    .ok()
                    .map(|small| V::SmallInt(Some(small))),
            );
            values.extend(
                i8::try_from(number)
                    .ok()
                    .map(|small| V::TinyInt(Some(small))),
            );
            values.extend(
                u32::try_from(number)
                    .ok()
                    .map(|small| V::Unsigned(Some(small))),
            );
            values.extend(
                u64::try_from(number)
                    .ok()
                    .map(|small| V::BigUnsigned(Some(small))),
            );
        }
        V::BigInt(None) => values.extend([
            V::Int(None),
            V::SmallInt(None),
            V::TinyInt(None),
            V::Unsigned(None),
            V::BigUnsigned(None),
        ]),
        #[expect(
            clippy::cast_possible_truncation,
            reason = "a REAL column of an f32 field stores what fits"
        )]
        V::Double(Some(number)) => values.push(V::Float(Some(number as f32))),
        V::Double(None) => values.push(V::Float(None)),
        _ => {}
    }
    values
}
