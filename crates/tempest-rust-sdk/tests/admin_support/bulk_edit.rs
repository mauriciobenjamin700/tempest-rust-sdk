//! The `bulk_edit` scenario: items edited in bulk under a row scope, a
//! lock and a validator, tags with one bulk field and owners without, as
//! `scripts/python_admin_bulk_edit_fixtures.py` declares them.

use indexmap::IndexMap;
use sea_orm::{ColumnTrait, Condition};
use tempest_rust_sdk::admin::{
    AdminEditValidator, AdminModel, AdminModelOptions, AdminReadonlyFieldsFor, AdminValue,
};

use super::models::users;
use super::strings;

pub mod be_owners {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "BeOwner")]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "be_owners")]
    pub struct Model {
        #[sea_orm(column_type = "String(StringLen::N(80))")]
        pub name: String,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

pub mod be_items {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "BeItem")]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "be_items")]
    pub struct Model {
        #[sea_orm(column_type = "String(StringLen::N(80))")]
        pub title: String,
        #[sea_orm(column_type = "String(StringLen::N(20))")]
        pub status: String,
        #[sea_orm(default_value = 0)]
        pub priority: i32,
        #[sea_orm(column_type = "String(StringLen::N(20))", unique, nullable)]
        pub code: Option<String>,
        #[sea_orm(nullable)]
        pub owner_id: Option<Uuid>,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {
        #[sea_orm(
            belongs_to = "super::be_owners::Entity",
            from = "Column::OwnerId",
            to = "super::be_owners::Column::Id"
        )]
        Owner,
    }
}

pub mod be_tags {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "BeTag")]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "be_tags")]
    pub struct Model {
        #[sea_orm(column_type = "String(StringLen::N(80))")]
        pub label: String,
        #[sea_orm(column_type = "String(StringLen::N(20))")]
        pub color: String,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

pub fn bulk_edit_models() -> Vec<AdminModel> {
    vec![
        AdminModel::new::<users::Entity>(AdminModelOptions {
            list_display: Some(strings(&["email", "name"])),
            ..AdminModelOptions::default()
        })
        .expect("users"),
        AdminModel::new::<be_owners::Entity>(AdminModelOptions {
            list_display: Some(strings(&["name"])),
            ..AdminModelOptions::default()
        })
        .expect("be_owners"),
        AdminModel::new::<be_items::Entity>(AdminModelOptions {
            list_display: Some(strings(&["title", "status", "priority"])),
            ordering: Some("title".to_owned()),
            readonly_fields_for: Some(AdminReadonlyFieldsFor::new(|row| {
                if row.get("status") == Some(&AdminValue::Text("closed".to_owned())) {
                    strings(&["priority"])
                } else {
                    Vec::new()
                }
            })),
            validate_edit: Some(AdminEditValidator::new(|_row, form| {
                let mut errors: IndexMap<String, String> = IndexMap::new();
                if form.get("status").map(String::as_str) == Some("void") {
                    errors.insert("status".to_owned(), "Void is not a status.".to_owned());
                }
                errors
            })),
            bulk_edit_fields: strings(&["status", "priority", "code", "owner_id"]),
            ..AdminModelOptions::default()
        })
        .expect("be_items"),
        AdminModel::new::<be_tags::Entity>(AdminModelOptions {
            list_display: Some(strings(&["label", "color"])),
            bulk_edit_fields: strings(&["color"]),
            ..AdminModelOptions::default()
        })
        .expect("be_tags"),
    ]
}

pub fn bulk_edit_scope(admin: &AdminModel) -> Option<Condition> {
    (admin.get_slug() == "be_items")
        .then(|| Condition::all().add(be_items::Column::Status.ne("hidden")))
}
