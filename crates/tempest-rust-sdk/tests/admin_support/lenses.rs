//! The `lenses` scenario: the tickets admin with three lenses, as
//! `scripts/python_admin_lenses_fixtures.py` declares them.

use serde_json::json;
use tempest_rust_sdk::admin::{AdminLens, AdminModel, AdminModelOptions};

use super::models::users;
use super::strings;

pub mod ln_tickets {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "LnTicket")]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "ln_tickets")]
    pub struct Model {
        #[sea_orm(column_type = "String(StringLen::N(80))")]
        pub title: String,
        #[sea_orm(column_type = "String(StringLen::N(20))")]
        pub status: String,
        #[sea_orm(default_value = 0)]
        pub priority: i32,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

pub fn lenses_models() -> Vec<AdminModel> {
    vec![
        AdminModel::new::<users::Entity>(AdminModelOptions {
            list_display: Some(strings(&["email", "name"])),
            ..AdminModelOptions::default()
        })
        .expect("users"),
        AdminModel::new::<ln_tickets::Entity>(AdminModelOptions {
            list_display: Some(strings(&["title", "status", "priority"])),
            list_filter: strings(&["status"]),
            search_fields: strings(&["title"]),
            ordering: Some("title".to_owned()),
            lenses: vec![
                AdminLens::new("Open now")
                    .with_filter("status", json!("open"))
                    .with_order_by("-priority"),
                AdminLens::new("Urgent")
                    .with_filter("priority__gte", json!(3))
                    .with_label("Urgent!"),
                AdminLens::new("Closed / archived").with_filter("status", json!("closed")),
            ],
            ..AdminModelOptions::default()
        })
        .expect("ln_tickets"),
    ]
}
