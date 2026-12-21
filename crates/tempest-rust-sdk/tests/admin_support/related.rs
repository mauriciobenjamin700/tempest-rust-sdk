//! The `related` scenario: owners counting their registered tasks and
//! their unregistered notes, as `scripts/python_admin_related_fixtures.py`
//! declares them.

use tempest_rust_sdk::admin::{AdminModel, AdminModelOptions, AdminRelatedCount};

use super::models::users;
use super::strings;

pub mod rc_owners {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "RcOwner")]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "rc_owners")]
    pub struct Model {
        #[sea_orm(column_type = "String(StringLen::N(80))")]
        pub name: String,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

pub mod rc_tasks {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "RcTask")]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "rc_tasks")]
    pub struct Model {
        #[sea_orm(column_type = "String(StringLen::N(80))")]
        pub title: String,
        pub owner_id: Uuid,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {
        #[sea_orm(
            belongs_to = "super::rc_owners::Entity",
            from = "Column::OwnerId",
            to = "super::rc_owners::Column::Id"
        )]
        Owner,
    }
}

pub mod rc_notes {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "RcNote")]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "rc_notes")]
    pub struct Model {
        #[sea_orm(column_type = "String(StringLen::N(80))")]
        pub body: String,
        pub owner_id: Uuid,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {
        #[sea_orm(
            belongs_to = "super::rc_owners::Entity",
            from = "Column::OwnerId",
            to = "super::rc_owners::Column::Id"
        )]
        Owner,
    }
}

pub fn related_models() -> Vec<AdminModel> {
    vec![
        AdminModel::new::<users::Entity>(AdminModelOptions {
            list_display: Some(strings(&["email", "name"])),
            ..AdminModelOptions::default()
        })
        .expect("users"),
        AdminModel::new::<rc_owners::Entity>(AdminModelOptions {
            list_display: Some(strings(&["name"])),
            ordering: Some("name".to_owned()),
            related_counts: vec![
                AdminRelatedCount::new::<rc_tasks::Entity>("owner_id")
                    .expect("rc_tasks.owner_id")
                    .with_label("Tasks"),
                AdminRelatedCount::new::<rc_notes::Entity>("owner_id").expect("rc_notes.owner_id"),
            ],
            ..AdminModelOptions::default()
        })
        .expect("rc_owners"),
        AdminModel::new::<rc_tasks::Entity>(AdminModelOptions {
            list_display: Some(strings(&["title"])),
            ordering: Some("title".to_owned()),
            ..AdminModelOptions::default()
        })
        .expect("rc_tasks"),
    ]
}

pub fn related_extra_models() -> Vec<AdminModel> {
    vec![AdminModel::new::<rc_notes::Entity>(AdminModelOptions::default()).expect("rc_notes")]
}
