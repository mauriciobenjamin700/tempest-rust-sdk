//! Related child rows listed on a parent's detail page: Python's
//! `tempest_fastapi_sdk.admin.Inline`.

use std::sync::Arc;

use sea_orm::{ActiveModelBehavior, ActiveModelTrait, IntoActiveModel};

use super::config::{AdminConfigError, AdminModel, AdminModelOptions};
use super::entity::{AdminEntity, EntityAdapter};
use crate::db::TempestModel;

/// Rows an inline renders on the detail page: Python's `_INLINE_ROW_LIMIT`.
///
/// Ported from `tempest_fastapi_sdk.admin._router_records._INLINE_ROW_LIMIT`.
pub const ADMIN_INLINE_ROW_LIMIT: usize = 50;

/// A child model whose rows the parent's detail page lists: Python's
/// `Inline`, Django's `TabularInline` analog.
///
/// The detail page queries the children whose `fk_field` holds the
/// parent's `id`, inside the child's `row_scope`, and shows the first
/// [`ADMIN_INLINE_ROW_LIMIT`] as a table. When the child table has its own
/// registered [`AdminModel`], each row links to it, the columns default to
/// its `list_display` and an "Add" link pre-fills the parent key; without
/// one, the rows still render, read-only, judged through a throwaway
/// `AdminModel` of the child (so the access policy is asked about it and
/// `hashed_password` plus the secret columns stay hidden). A principal the
/// policy denies `View` on the child never sees the block.
///
/// An [`editable`](Self::editable) inline whose child admin is registered
/// with `can_edit`, for a principal with `Edit` on it, renders the rows as
/// an in-place formset instead: one row of inputs per child (the child's
/// editable columns minus the parent key and its `autocomplete_fields`),
/// a blank row to add one (`can_create` and `Create`) and a delete box per
/// row ([`can_delete`](Self::can_delete), the child admin's `can_delete`
/// and `Delete`).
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
/// #     pub enum Relation {}
/// # }
/// use tempest_rust_sdk::admin::{AdminInline, AdminModel, AdminModelOptions};
///
/// let tasks = AdminInline::new::<task::Entity>("owner_id")
///     .expect("tasks has owner_id")
///     .with_label("Tasks");
/// assert_eq!(tasks.get_slug(), "tasks");
/// assert_eq!(tasks.get_label(), "Tasks");
/// let owners = AdminModel::new::<owner::Entity>(AdminModelOptions {
///     inlines: vec![tasks],
///     ..AdminModelOptions::default()
/// })
/// .expect("valid options");
/// assert_eq!(owners.options.inlines.len(), 1);
/// ```
#[derive(Debug, Clone)]
pub struct AdminInline {
    child: AdminModel,
    fk_field: String,
    /// Columns to show; `None` falls back to the child admin's
    /// `list_display` (or every visible column).
    pub list_display: Option<Vec<String>>,
    /// Section heading; `None` is the child's model name.
    pub label: Option<String>,
    /// Render the rows as an in-place formset posting to
    /// `/m/{parent}/{identity}/inlines/{child}`: needs the child's own
    /// registered admin with `can_edit` and the principal's `Edit`.
    pub editable: bool,
    /// Add a per-row delete box to the formset, when the child admin has
    /// `can_delete` and the principal `Delete`.
    pub can_delete: bool,
}

impl AdminInline {
    /// The children of `E` that point at the parent through `fk_field`.
    ///
    /// # Errors
    ///
    /// [`AdminConfigError`] when `E` has no column `fk_field`.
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
        if !entity
            .columns()
            .iter()
            .any(|column| column.name == fk_field)
        {
            return Err(AdminConfigError(format!(
                "Inline `fk_field` names a column {} does not have: {fk_field}",
                entity.model_name()
            )));
        }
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
            list_display: None,
            label: None,
            editable: false,
            can_delete: false,
        })
    }

    /// The same inline showing `columns`.
    #[must_use]
    pub fn with_list_display<I, S>(mut self, columns: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.list_display = Some(columns.into_iter().map(Into::into).collect());
        self
    }

    /// The same inline under the heading `label`.
    #[must_use]
    pub fn with_label(mut self, label: impl Into<String>) -> Self {
        self.label = Some(label.into());
        self
    }

    /// The same inline as an editable formset.
    #[must_use]
    pub fn with_editable(mut self, editable: bool) -> Self {
        self.editable = editable;
        self
    }

    /// The same inline with (or without) the formset's delete box.
    #[must_use]
    pub fn with_can_delete(mut self, can_delete: bool) -> Self {
        self.can_delete = can_delete;
        self
    }

    /// The child column that references the parent.
    #[must_use]
    pub fn fk_field(&self) -> &str {
        &self.fk_field
    }

    /// The child's table name, the slug its admin is registered under.
    #[must_use]
    pub fn get_slug(&self) -> String {
        self.child.get_slug()
    }

    /// The section heading: the label, else the child's model name.
    #[must_use]
    pub fn get_label(&self) -> String {
        self.label
            .clone()
            .unwrap_or_else(|| self.child.entity().model_name().to_owned())
    }

    /// The throwaway `AdminModel(child, can_create=False)` a child with
    /// no registered admin is judged through.
    pub(crate) fn unregistered_admin(&self) -> &AdminModel {
        &self.child
    }
}
