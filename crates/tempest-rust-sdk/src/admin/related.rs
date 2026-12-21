//! A list column counting the child rows that point at each row: Python's
//! `tempest_fastapi_sdk.admin.RelatedCount`.

use std::sync::Arc;

use sea_orm::{ActiveModelBehavior, ActiveModelTrait, IntoActiveModel};

use super::config::{AdminConfigError, AdminModel, AdminModelOptions};
use super::entity::{AdminEntity, AdminForeignKey, EntityAdapter};
use crate::db::TempestModel;

/// A list-view column counting the child rows that point at each row:
/// Python's `RelatedCount`.
///
/// Declared on the **parent** admin with the child's foreign-key column
/// (`AdminRelatedCount::new::<order::Entity>("user_id")` on the users
/// admin). The list renders one extra column holding, per row, how many
/// child rows reference it. The counts of a page come from **one**
/// `SELECT fk, COUNT(*) ... WHERE fk IN (<page ids>) GROUP BY fk`, never
/// one query per row, and that query carries the child admin's
/// `row_scope`, so the number covers only the children the principal
/// reaches.
///
/// When the child has its own registered [`AdminModel`] and the principal
/// may `View` it, the count links to the child's list filtered by the
/// parent (`?filter_<fk>=<id>`), which the child's list honours even
/// when `<fk>` is not in its `list_filter`. A child the principal may not
/// `View` drops the column altogether. A child with no registered admin is
/// judged through a throwaway `AdminModel` of it, like an
/// [`AdminInline`](super::AdminInline), and renders the count without a
/// link.
///
/// ```
/// # mod owner {
/// #     use sea_orm::entity::prelude::*;
/// #     #[tempest_rust_sdk::db::model(name = "Owner")]
/// #     #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
/// #     #[sea_orm(table_name = "owners")]
/// #     pub struct Model { pub name: String }
/// #     #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
/// #     pub enum Relation {}
/// # }
/// # mod task {
/// #     use sea_orm::entity::prelude::*;
/// #     #[tempest_rust_sdk::db::model(name = "Task")]
/// #     #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
/// #     #[sea_orm(table_name = "tasks")]
/// #     pub struct Model { pub title: String, pub owner_id: Uuid }
/// #     #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
/// #     pub enum Relation {
/// #         #[sea_orm(
/// #             belongs_to = "super::owner::Entity",
/// #             from = "Column::OwnerId",
/// #             to = "super::owner::Column::Id"
/// #         )]
/// #         Owner,
/// #     }
/// # }
/// use tempest_rust_sdk::admin::{AdminModel, AdminModelOptions, AdminRelatedCount};
///
/// # fn main() {
/// let tasks = AdminRelatedCount::new::<task::Entity>("owner_id")
///     .expect("owner_id references owners")
///     .with_label("Tasks");
/// assert_eq!(tasks.key(), "tasks.owner_id");
/// let owners = AdminModel::new::<owner::Entity>(AdminModelOptions {
///     related_counts: vec![tasks],
///     ..AdminModelOptions::default()
/// })
/// .expect("valid options");
/// assert_eq!(owners.options.related_counts.len(), 1);
/// # }
/// ```
#[derive(Debug, Clone)]
pub struct AdminRelatedCount {
    child: AdminModel,
    fk_field: String,
    target: AdminForeignKey,
    /// Column heading; `None` is the child's plural name.
    pub label: Option<String>,
}

impl AdminRelatedCount {
    /// The children of `E` that point at the parent through `fk_field`.
    ///
    /// # Errors
    ///
    /// [`AdminConfigError`] when `E` has no column `fk_field`, or the
    /// column carries no foreign key.
    pub fn new<E>(fk_field: impl Into<String>) -> Result<Self, AdminConfigError>
    where
        E: TempestModel + 'static,
        E::Model: IntoActiveModel<E::ActiveModel> + Send + Sync,
        E::ActiveModel: ActiveModelTrait<Entity = E> + ActiveModelBehavior + Send,
    {
        Self::from_entity(Arc::new(EntityAdapter::<E>::new()), fk_field)
    }

    /// The children of any [`AdminEntity`].
    ///
    /// # Errors
    ///
    /// As [`new`](Self::new).
    pub fn from_entity(
        entity: Arc<dyn AdminEntity>,
        fk_field: impl Into<String>,
    ) -> Result<Self, AdminConfigError> {
        let fk_field: String = fk_field.into();
        let target: AdminForeignKey = entity
            .columns()
            .iter()
            .find(|column| column.name == fk_field)
            .and_then(|column| column.foreign_key.clone())
            .ok_or_else(|| {
                AdminConfigError(format!(
                    "RelatedCount column {}.{fk_field} has no ForeignKey",
                    entity.model_name()
                ))
            })?;
        let child: AdminModel = AdminModel::from_entity(
            entity,
            AdminModelOptions {
                can_create: false,
                ..AdminModelOptions::default()
            },
        )?;
        Ok(Self {
            child,
            fk_field,
            target,
            label: None,
        })
    }

    /// The same count under the heading `label`.
    #[must_use]
    pub fn with_label(mut self, label: impl Into<String>) -> Self {
        self.label = Some(label.into());
        self
    }

    /// The child column that references the parent.
    #[must_use]
    pub fn fk_field(&self) -> &str {
        &self.fk_field
    }

    /// The parent table and column the foreign key references.
    #[must_use]
    pub const fn target(&self) -> &AdminForeignKey {
        &self.target
    }

    /// The child's table name, the slug its admin is registered under.
    #[must_use]
    pub fn get_slug(&self) -> String {
        self.child.get_slug()
    }

    /// The identifier of this count among the parent's counts:
    /// `<child table>.<fk column>`.
    #[must_use]
    pub fn key(&self) -> String {
        format!("{}.{}", self.get_slug(), self.fk_field)
    }

    /// The child's Python class name, for the configuration errors.
    pub(crate) fn model_name(&self) -> &'static str {
        self.child.entity().model_name()
    }

    /// The throwaway `AdminModel(child, can_create=False)` a child with
    /// no registered admin is judged through.
    pub(crate) fn unregistered_admin(&self) -> &AdminModel {
        &self.child
    }
}
