//! The `actors` scenario: notes and their inline lines carrying
//! `created_by` / `updated_by`, and the users admin under a scope that
//! hides Mia, as `scripts/python_admin_actors_fixtures.py` declares them.

use std::sync::Arc;

use sea_orm::{ColumnTrait, Condition};
use tempest_rust_sdk::admin::{AdminInline, AdminModel, AdminModelOptions, AdminRowScope};

use super::models::users;
use super::{User, strings};

pub mod ac_notes {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "AcNote")]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "ac_notes")]
    pub struct Model {
        #[sea_orm(column_type = "String(StringLen::N(80))")]
        pub title: String,
        #[sea_orm(column_type = "String(StringLen::N(20))", default_value = "open")]
        pub status: String,
        #[sea_orm(nullable)]
        pub created_by: Option<Uuid>,
        #[sea_orm(nullable)]
        pub updated_by: Option<Uuid>,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

pub mod ac_lines {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "AcLine")]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "ac_lines")]
    pub struct Model {
        #[sea_orm(column_type = "String(StringLen::N(80))")]
        pub text: String,
        pub note_id: Uuid,
        #[sea_orm(nullable)]
        pub created_by: Option<Uuid>,
        #[sea_orm(nullable)]
        pub updated_by: Option<Uuid>,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {
        #[sea_orm(
            belongs_to = "super::ac_notes::Entity",
            from = "Column::NoteId",
            to = "super::ac_notes::Column::Id"
        )]
        Note,
    }
}

pub fn actors_models() -> Vec<AdminModel> {
    vec![
        AdminModel::new::<User>(AdminModelOptions {
            list_display: Some(strings(&["email", "name"])),
            ..AdminModelOptions::default()
        })
        .expect("users"),
        AdminModel::new::<ac_notes::Entity>(AdminModelOptions {
            list_display: Some(strings(&["title", "status"])),
            bulk_edit_fields: strings(&["status"]),
            inlines: vec![
                AdminInline::new::<ac_lines::Entity>("note_id")
                    .expect("lines")
                    .with_editable(true),
            ],
            ..AdminModelOptions::default()
        })
        .expect("ac_notes"),
        AdminModel::new::<ac_lines::Entity>(AdminModelOptions {
            list_display: Some(strings(&["text"])),
            ..AdminModelOptions::default()
        })
        .expect("ac_lines"),
    ]
}

/// The recorder's `_users_but_mia`.
pub fn actors_scope() -> AdminRowScope<users::Model> {
    Arc::new(|_principal: &users::Model, admin: &AdminModel| {
        (admin.get_slug() == "admin_users")
            .then(|| Condition::all().add(users::Column::Email.ne("mia@example.com")))
    })
}
