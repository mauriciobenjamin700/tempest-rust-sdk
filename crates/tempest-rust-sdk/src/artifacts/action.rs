//! The admin action that activates an artifact version: the port of
//! `tempest_fastapi_sdk.artifacts.actions`.

use sea_orm::sea_query::Expr;
use sea_orm::{ColumnTrait, QueryFilter};
use uuid::Uuid;

use super::model::ArtifactVersionMixin;
use crate::admin::{AdminAction, AdminActionResult, AdminValue};
use crate::db::TempestModel;
use crate::db::model::read_column;
use crate::exceptions::AppError;
use crate::python::repr_str;

/// The custom action that makes the one selected version current:
/// Python's `make_activate_artifact_action()`.
///
/// Named `activate_artifact` and labelled `Activate version`, as Python's
/// keyword defaults; set [`AdminAction::name`] and [`AdminAction::label`],
/// or call [`AdminAction::dangerous`], to change them. Selecting anything
/// but exactly one version answers a `warning` flash and writes nothing.
/// Otherwise every version of the same `name` loses `is_current`, the
/// selected one gains it, and both writes stamp `updated_at` with the
/// panel's clock.
///
/// ```
/// mod version {
///     use sea_orm::entity::prelude::*;
///
///     #[tempest_rust_sdk::db::model(name = "ModelVersion", artifact_version)]
///     #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
///     #[sea_orm(table_name = "model_versions")]
///     pub struct Model {}
///
///     #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
///     pub enum Relation {}
/// }
///
/// use tempest_rust_sdk::artifacts::make_activate_artifact_action;
///
/// let mut action = make_activate_artifact_action::<version::Entity>();
/// action.label = "Ativar versão".to_owned();
/// assert_eq!(action.name, "activate_artifact");
/// ```
#[must_use]
pub fn make_activate_artifact_action<E>() -> AdminAction
where
    E: ArtifactVersionMixin,
    E::Model: Send + Sync,
{
    AdminAction::new("activate_artifact", "Activate version", |ctx| async move {
        let ids: Vec<Uuid> = ctx
            .ids
            .iter()
            .filter_map(|id| match id {
                AdminValue::Uuid(id) => Some(*id),
                _ => None,
            })
            .collect();
        let rows: Vec<E::Model> = E::find()
            .filter(<E as TempestModel>::id_column().is_in(ids))
            .all(ctx.txn.as_ref())
            .await
            .map_err(AppError::from)?;
        let [target] = rows.as_slice() else {
            return Ok(Some(
                AdminActionResult::new("Select exactly one version to activate.")
                    .with_category("warning"),
            ));
        };
        let name: String = read_column::<E, String>(target, "name").unwrap_or_default();
        let version: String = read_column::<E, String>(target, "version").unwrap_or_default();
        let id: Option<Uuid> = read_column::<E, Uuid>(target, "id");
        E::update_many()
            .col_expr(E::is_current_column(), Expr::value(false))
            .col_expr(
                <E as TempestModel>::updated_at_column(),
                Expr::value(ctx.now),
            )
            .filter(E::name_column().eq(name.clone()))
            .exec(ctx.txn.as_ref())
            .await
            .map_err(AppError::from)?;
        E::update_many()
            .col_expr(E::is_current_column(), Expr::value(true))
            .col_expr(
                <E as TempestModel>::updated_at_column(),
                Expr::value(ctx.now),
            )
            .filter(<E as TempestModel>::id_column().eq(id))
            .exec(ctx.txn.as_ref())
            .await
            .map_err(AppError::from)?;
        Ok(Some(AdminActionResult::new(format!(
            "Activated version {} of {}.",
            repr_str(&version),
            repr_str(&name)
        ))))
    })
}
