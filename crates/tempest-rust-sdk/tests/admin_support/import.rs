//! The `import` scenario: `im_items` imported from CSV under a row scope,
//! as `scripts/python_admin_import_fixtures.py` declares it.

use std::sync::Arc;

use sea_orm::{ColumnTrait, Condition};
use tempest_rust_sdk::admin::{AdminModel, AdminModelOptions, AdminRowScope};

use super::models::users;
use super::strings;

pub mod im_items {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "ImItem")]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "im_items")]
    pub struct Model {
        #[sea_orm(column_type = "String(StringLen::N(40))", unique)]
        pub title: String,
        pub qty: i64,
        #[sea_orm(column_type = "String(StringLen::N(120))")]
        pub owner: String,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

pub fn import_models() -> Vec<AdminModel> {
    vec![
        AdminModel::new::<im_items::Entity>(AdminModelOptions {
            list_display: Some(strings(&["title", "qty", "owner"])),
            can_import: true,
            ..AdminModelOptions::default()
        })
        .expect("im_items"),
    ]
}

pub fn import_scope() -> AdminRowScope<users::Model> {
    Arc::new(|principal: &users::Model, admin: &AdminModel| {
        (admin.get_slug() == "im_items")
            .then(|| Condition::all().add(im_items::Column::Owner.eq(principal.email.clone())))
    })
}
