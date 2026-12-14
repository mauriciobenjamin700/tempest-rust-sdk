//! The `audit` scenario: items reading their timeline from `au_audit` and
//! a model without one, as `scripts/python_admin_audit_fixtures.py`
//! declares them.

use tempest_rust_sdk::admin::{AdminAuditLog, AdminModel, AdminModelOptions};

use super::strings;

pub mod au_items {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "AuItem", audit_redact = ["secret"])]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "au_items")]
    pub struct Model {
        #[sea_orm(column_type = "String(StringLen::N(80))")]
        pub title: String,
        #[sea_orm(column_type = "String(StringLen::N(20))")]
        pub status: String,
        #[sea_orm(default_value = 0)]
        pub price: i32,
        #[sea_orm(default_value = false)]
        pub featured: bool,
        #[sea_orm(column_type = "String(StringLen::N(80))", nullable)]
        pub secret: Option<String>,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

pub mod au_plain {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "AuPlain")]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "au_plain")]
    pub struct Model {
        #[sea_orm(column_type = "String(StringLen::N(80))")]
        pub label: String,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

pub mod au_audit {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "AuAudit", audit_log)]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "au_audit")]
    pub struct Model {}

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

pub fn audit_models() -> Vec<AdminModel> {
    vec![
        AdminModel::new::<au_items::Entity>(AdminModelOptions {
            list_display: Some(strings(&["title", "status"])),
            exclude_fields: strings(&["secret"]),
            choices: vec![(
                "status".to_owned(),
                vec![
                    ("draft".to_owned(), "Draft".to_owned()),
                    ("live".to_owned(), "Live".to_owned()),
                ],
            )],
            audit_model: Some(AdminAuditLog::new::<au_audit::Entity>()),
            ..AdminModelOptions::default()
        })
        .expect("au_items"),
        AdminModel::new::<au_plain::Entity>(AdminModelOptions {
            list_display: Some(strings(&["label"])),
            ..AdminModelOptions::default()
        })
        .expect("au_plain"),
    ]
}

pub fn audit_extra_models() -> Vec<AdminModel> {
    vec![AdminModel::new::<au_audit::Entity>(AdminModelOptions::default()).expect("au_audit")]
}
