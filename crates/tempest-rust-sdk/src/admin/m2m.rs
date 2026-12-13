//! Many-to-many relations edited on the create and edit forms: Python's
//! `AdminModel(m2m_fields=...)`.

use std::sync::Arc;

use sea_orm::{ActiveModelBehavior, ActiveModelTrait, IntoActiveModel};

use super::config::{AdminConfigError, AdminModel, AdminModelOptions};
use super::entity::{AdminEntity, EntityAdapter};
use super::value::AdminValue;
use crate::db::TempestModel;

/// A many-to-many relation through a junction table: Python's
/// `relationship(..., secondary=...)` named in `m2m_fields`.
///
/// `SeaORM` keeps no `secondary` metadata the panel could read from a
/// type-erased model, so the junction is named here: the table, the column
/// holding this model's `id` and the column holding the target's. The
/// junction needs no model of its own; the panel reads and replaces its
/// rows with plain `SELECT`, `DELETE` and `INSERT` on those two columns.
///
/// The form shows a multi-select of the target rows the principal reaches
/// through the target admin's `row_scope` (and only when it may `View` the
/// target: without it the field is left out and its links stay). Saving
/// replaces the whole set in the same transaction as the row; a link the
/// operator cannot see is kept, and an id outside the options is refused
/// with `form.error.fk_missing`. The detail page lists the linked rows
/// inside the scope, linking to the target admin when it is registered.
///
/// ```
/// # mod post {
/// #     use sea_orm::entity::prelude::*;
/// #     #[tempest_rust_sdk::db::model(name = "Post")]
/// #     #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
/// #     #[sea_orm(table_name = "posts")]
/// #     pub struct Model { pub title: String }
/// #     #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
/// #     pub enum Relation {}
/// # }
/// # mod tag {
/// #     use sea_orm::entity::prelude::*;
/// #     #[tempest_rust_sdk::db::model(name = "Tag")]
/// #     #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
/// #     #[sea_orm(table_name = "tags")]
/// #     pub struct Model { pub name: String }
/// #     #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
/// #     pub enum Relation {}
/// # }
/// use tempest_rust_sdk::admin::{AdminManyToMany, AdminModel, AdminModelOptions};
///
/// let tags = AdminManyToMany::new::<tag::Entity>("tags", "post_tags", "post_id", "tag_id")
///     .expect("valid relation");
/// assert_eq!(tags.get_slug(), "tags");
/// let posts = AdminModel::new::<post::Entity>(AdminModelOptions {
///     m2m_fields: vec![tags],
///     ..AdminModelOptions::default()
/// })
/// .expect("valid options");
/// assert_eq!(posts.options.m2m_fields[0].name(), "tags");
/// ```
#[derive(Debug, Clone)]
pub struct AdminManyToMany {
    name: String,
    target: AdminModel,
    junction: String,
    source_column: String,
    target_column: String,
}

impl AdminManyToMany {
    /// The relation `name` to the rows of `T`, through `junction`.
    ///
    /// # Errors
    ///
    /// [`AdminConfigError`] when a name is blank.
    pub fn new<T>(
        name: impl Into<String>,
        junction: impl Into<String>,
        source_column: impl Into<String>,
        target_column: impl Into<String>,
    ) -> Result<Self, AdminConfigError>
    where
        T: TempestModel + 'static,
        T::Model: IntoActiveModel<T::ActiveModel> + Send + Sync,
        T::ActiveModel: ActiveModelTrait<Entity = T> + ActiveModelBehavior + Send,
    {
        Self::from_entity(
            Arc::new(EntityAdapter::<T>::new()),
            name,
            junction,
            source_column,
            target_column,
        )
    }

    /// The relation to the rows of any [`AdminEntity`].
    ///
    /// # Errors
    ///
    /// As [`new`](Self::new).
    pub fn from_entity(
        target: Arc<dyn AdminEntity>,
        name: impl Into<String>,
        junction: impl Into<String>,
        source_column: impl Into<String>,
        target_column: impl Into<String>,
    ) -> Result<Self, AdminConfigError> {
        let (name, junction, source_column, target_column) = (
            name.into(),
            junction.into(),
            source_column.into(),
            target_column.into(),
        );
        if [&name, &junction, &source_column, &target_column]
            .iter()
            .any(|part| part.trim().is_empty())
        {
            return Err(AdminConfigError(format!(
                "AdminManyToMany to {} needs a name, a junction table and both of its columns",
                target.model_name()
            )));
        }
        let target: AdminModel = AdminModel::from_entity(
            target,
            AdminModelOptions {
                can_create: false,
                ..AdminModelOptions::default()
            },
        )?;
        Ok(Self {
            name,
            target,
            junction,
            source_column,
            target_column,
        })
    }

    /// The form field and the relation's name.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The target's table, the slug its admin is registered under.
    #[must_use]
    pub fn get_slug(&self) -> String {
        self.target.get_slug()
    }

    /// The junction table.
    #[must_use]
    pub fn junction(&self) -> &str {
        &self.junction
    }

    /// The junction column holding the source row's `id`.
    #[must_use]
    pub fn source_column(&self) -> &str {
        &self.source_column
    }

    /// The junction column holding the target row's `id`.
    #[must_use]
    pub fn target_column(&self) -> &str {
        &self.target_column
    }

    /// The throwaway `AdminModel(target, can_create=False)` an unregistered
    /// target is judged through.
    pub(crate) fn unregistered_admin(&self) -> &AdminModel {
        &self.target
    }

    /// The links to store: this relation's junction with `targets`.
    pub(crate) fn links(&self, targets: Vec<AdminValue>) -> AdminLinks {
        AdminLinks {
            junction: self.junction.clone(),
            source_column: self.source_column.clone(),
            target_column: self.target_column.clone(),
            targets,
        }
    }
}

/// The whole set of target ids one row links to through a junction, which
/// [`AdminEntity::insert`] and [`AdminEntity::update`] store in the same
/// transaction as the row.
#[derive(Debug, Clone, PartialEq)]
pub struct AdminLinks {
    /// The junction table.
    pub junction: String,
    /// The junction column holding the written row's `id`.
    pub source_column: String,
    /// The junction column holding each target's `id`.
    pub target_column: String,
    /// Every target id the row links to after the write.
    pub targets: Vec<AdminValue>,
}
