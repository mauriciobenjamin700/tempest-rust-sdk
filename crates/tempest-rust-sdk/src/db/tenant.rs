//! A repository scoped to one tenant: the port of
//! `tempest_fastapi_sdk.db.tenant.TenantScopedRepository`.
//!
//! In a shared-schema multi-tenant database every tenant's rows live in
//! the same table, told apart by a `tenant_id` column; one forgotten
//! `WHERE tenant_id = ?` leaks another tenant's data. A scoped repository
//! binds the tenant once and:
//!
//! - **reads** (`get`, `list`, `first`, `count`, `exists`, `paginate`,
//!   `cursor_paginate`, `search`, `full_text_search`, `changes_since`,
//!   `delete_many`, `bulk_update`, `update_returning`, `get_by_id`) `AND`
//!   `tenant_column = tenant_id` into the `WHERE`; a caller filter on the
//!   tenant column can only narrow it;
//! - **inserts** (`add`, `add_all`, `add_audited`, `save_with_outbox`,
//!   `bulk_create_values`, `bulk_upsert`) stamp the tenant over any value
//!   the caller set;
//! - **upserts** that update rewrite only a conflicting row of this tenant;
//! - **updates** (`update`, `update_many`, `update_audited`,
//!   `delete_audited`) answer the not-found error for a row of another
//!   tenant and a `500` for one moved to another tenant; `bulk_update` and
//!   `update_returning` refuse `values` that set another tenant;
//! - **deletes by id** (`delete`, `delete_batch`) match only this tenant's
//!   rows.
//!
//! A query built by hand on the connection is not scoped.

use sea_orm::sea_query::{Condition, Expr, ExprTrait};
use sea_orm::{
    ActiveModelBehavior, ActiveModelTrait, ActiveValue, ColumnTrait, ConnectionTrait,
    DatabaseConnection, DatabaseTransaction, IntoActiveModel, ModelTrait, QueryFilter, QuerySelect,
    TransactionTrait,
};
use serde_json::{Map, Value as Json};
use uuid::Uuid;

use crate::db::expressions::{F, Values};
use crate::db::model::TempestModel;
use crate::db::repository::{BaseRepository, RepositoryConfigError, column_named};
use crate::exceptions::AppError;

/// The tenant column the scope uses unless told otherwise.
pub const DEFAULT_TENANT_FIELD: &str = "tenant_id";

/// A [`BaseRepository`] built with [`BaseRepository::for_tenant`]: the
/// name Python gives the scoped repository. The scope is part of the
/// repository, not a separate type, so every method of `BaseRepository`
/// is scoped.
pub type TenantScopedRepository<'c, E, C = DatabaseConnection> = BaseRepository<'c, E, C>;

/// The tenant a repository is bound to, and the column that holds it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TenantScope {
    /// The tenant column name.
    pub field: String,
    /// The bound tenant.
    pub tenant_id: Uuid,
}

/// The tenant value and id of an instance about to be written.
#[derive(Debug)]
pub(crate) struct TenantProbe {
    tenant: ActiveValue<sea_orm::Value>,
    id: Option<sea_orm::Value>,
}

/// The `500` a tenant misuse answers, Python's `ValueError`.
fn moved(model: &str, field: &str, what: &str) -> AppError {
    tracing::error!(
        "{model}.{field} cannot be {what} another tenant through a TenantScopedRepository."
    );
    AppError::default()
}

impl<E, C> BaseRepository<'_, E, C>
where
    E: TempestModel,
    E::Model: IntoActiveModel<E::ActiveModel> + Send + Sync,
    E::ActiveModel: ActiveModelTrait<Entity = E> + ActiveModelBehavior + Send,
    C: ConnectionTrait + TransactionTrait<Transaction = DatabaseTransaction>,
{
    /// Scope this repository to `tenant_id` on the `tenant_id` column:
    /// Python's `TenantScopedRepository(session, model=..., tenant_id=...)`.
    ///
    /// # Errors
    ///
    /// [`RepositoryConfigError`] when `E` has no `tenant_id` column
    /// (Python's `AttributeError`).
    pub fn for_tenant(self, tenant_id: Uuid) -> Result<Self, RepositoryConfigError> {
        self.for_tenant_field(DEFAULT_TENANT_FIELD, tenant_id)
    }

    /// [`for_tenant`](Self::for_tenant) on another column: Python's
    /// `tenant_field`.
    ///
    /// # Errors
    ///
    /// [`RepositoryConfigError`] when `E` has no column `field`.
    pub fn for_tenant_field(
        mut self,
        field: &str,
        tenant_id: Uuid,
    ) -> Result<Self, RepositoryConfigError> {
        if column_named::<E>(field).is_none() {
            return Err(RepositoryConfigError(format!(
                "{} has no mapped column {}; TenantScopedRepository needs a tenant column to scope by.",
                E::MODEL_NAME,
                crate::python::repr_str(field)
            )));
        }
        self.tenant = Some(TenantScope {
            field: field.to_owned(),
            tenant_id,
        });
        Ok(self)
    }

    /// The scope, when this repository is bound to a tenant.
    #[must_use]
    pub const fn tenant(&self) -> Option<&TenantScope> {
        self.tenant.as_ref()
    }

    /// The tenant column and id, when scoped.
    pub(crate) fn tenant_column(&self) -> Option<(E::Column, Uuid)> {
        let scope: &TenantScope = self.tenant.as_ref()?;
        column_named::<E>(&scope.field).map(|column| (column, scope.tenant_id))
    }

    /// `condition AND tenant_column = tenant_id`, when scoped.
    pub(crate) fn scoped(&self, condition: Condition) -> Condition {
        match self.tenant_column() {
            Some((column, tenant_id)) => {
                condition.add(Expr::col((E::default(), column)).eq(tenant_id))
            }
            None => condition,
        }
    }

    /// Stamp the tenant onto an insert.
    pub(crate) fn stamp_tenant(&self, mut active: E::ActiveModel) -> E::ActiveModel {
        if let Some((column, tenant_id)) = self.tenant_column() {
            active.set(column, tenant_id.into());
        }
        active
    }

    /// Stamp the tenant onto every row mapping of a set-based insert.
    pub(crate) fn tenant_rows(&self, rows: &[Map<String, Json>]) -> Vec<Map<String, Json>> {
        let Some(scope) = self.tenant.as_ref() else {
            return rows.to_vec();
        };
        rows.iter()
            .map(|row| {
                let mut row: Map<String, Json> = row.clone();
                row.insert(scope.field.clone(), Json::from(scope.tenant_id.to_string()));
                row
            })
            .collect()
    }

    /// Refuse `values` that set the tenant column to another tenant.
    pub(crate) fn check_tenant_values(&self, values: &Values) -> Result<(), AppError> {
        let Some(scope) = self.tenant.as_ref() else {
            return Ok(());
        };
        for (name, value) in values.iter() {
            if *name != scope.field {
                continue;
            }
            let same: bool = matches!(
                value,
                F::Literal(Json::String(text)) if Uuid::parse_str(text).ok() == Some(scope.tenant_id)
            );
            if !same {
                return Err(moved(E::MODEL_NAME, &scope.field, "set to"));
            }
        }
        Ok(())
    }

    /// The tenant stored for the row with this id, if any.
    async fn stored_tenant(&self, id: sea_orm::Value) -> Result<Option<sea_orm::Value>, AppError> {
        let Some((column, _)) = self.tenant_column() else {
            return Ok(None);
        };
        let row: Option<E::Model> = E::find()
            .filter(E::id_column().eq(id))
            .limit(1)
            .one(self.connection.get())
            .await?;
        Ok(row.map(|row| row.get(column)))
    }

    /// What [`check_instance_write`](Self::check_instance_write) needs of
    /// an instance, read before any `await` so the future stays `Send`
    /// without `ActiveModel: Sync`.
    pub(crate) fn tenant_probe(&self, active: &E::ActiveModel) -> Option<TenantProbe> {
        let (column, _) = self.tenant_column()?;
        Some(TenantProbe {
            tenant: active.get(column),
            id: active.get(E::id_column()).into_value(),
        })
    }

    /// Refuse writing an instance of another tenant (the not-found error)
    /// or moving one to another tenant (a `500`): Python's
    /// `_check_instance_write`.
    pub(crate) async fn check_instance_write(
        &self,
        probe: Option<TenantProbe>,
    ) -> Result<(), AppError> {
        let (Some(probe), Some((_, tenant_id))) = (probe, self.tenant_column()) else {
            return Ok(());
        };
        let mine: sea_orm::Value = tenant_id.into();
        let (stored, added) = match probe.tenant {
            ActiveValue::Unchanged(value) => (Some(value), None),
            ActiveValue::Set(value) => (None, Some(value)),
            ActiveValue::NotSet => (None, None),
        };
        let stored: Option<sea_orm::Value> = match (stored, probe.id) {
            (Some(value), _) => Some(value),
            (None, Some(id)) => self.stored_tenant(id).await?,
            (None, None) => None,
        };
        if stored.is_some_and(|value| value != mine) {
            return Err(self.not_found());
        }
        if added.is_some_and(|value| value != mine) {
            let field: &str = self
                .tenant
                .as_ref()
                .map_or(DEFAULT_TENANT_FIELD, |scope| &scope.field);
            return Err(moved(E::MODEL_NAME, field, "moved to"));
        }
        Ok(())
    }

    /// Refuse deleting a loaded row of another tenant: the not-found error.
    pub(crate) fn check_model_tenant(&self, model: &E::Model) -> Result<(), AppError> {
        match self.tenant_column() {
            Some((column, tenant_id)) if model.get(column) != tenant_id.into() => {
                Err(self.not_found())
            }
            _ => Ok(()),
        }
    }
}
