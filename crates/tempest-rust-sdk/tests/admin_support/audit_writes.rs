//! The `audit_writes` scenario: items written to `aw_audit` by a bulk
//! edit and an impersonation, as
//! `scripts/python_admin_audit_writes_fixtures.py` declares them.

use std::sync::Arc;

use tempest_rust_sdk::AppError;
use tempest_rust_sdk::admin::{
    AdminAuditLog, AdminImpersonateHandlers, AdminImpersonation, AdminModel, AdminModelOptions,
    AdminValue,
};

use super::models::users;
use super::strings;

pub mod aw_items {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "AwItem", audit_redact = ["secret"])]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "aw_items")]
    pub struct Model {
        #[sea_orm(column_type = "String(StringLen::N(80))")]
        pub title: String,
        #[sea_orm(column_type = "String(StringLen::N(20))")]
        pub status: String,
        #[sea_orm(column_type = "String(StringLen::N(80))", nullable)]
        pub secret: Option<String>,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

pub mod aw_audit {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "AwAudit", audit_log)]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "aw_audit")]
    pub struct Model {}

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

pub fn audit_writes_models() -> Vec<AdminModel> {
    vec![
        AdminModel::new::<aw_items::Entity>(AdminModelOptions {
            list_display: Some(strings(&["title", "status"])),
            bulk_edit_fields: strings(&["status"]),
            audit_model: Some(AdminAuditLog::new::<aw_audit::Entity>()),
            ..AdminModelOptions::default()
        })
        .expect("aw_items"),
    ]
}

pub fn audit_writes_extra_models() -> Vec<AdminModel> {
    vec![
        AdminModel::new::<aw_audit::Entity>(AdminModelOptions::default()).expect("aw_audit"),
        AdminModel::new::<users::Entity>(AdminModelOptions::default()).expect("users"),
    ]
}

/// The recorder's `_enter`.
pub fn audit_writes_handlers() -> AdminImpersonateHandlers<users::Model> {
    let mut handlers: AdminImpersonateHandlers<users::Model> = AdminImpersonateHandlers::new();
    handlers.insert(
        "aw_items".to_owned(),
        Arc::new(|request: AdminImpersonation<users::Model>| {
            let read = |name: &str| {
                request
                    .account
                    .get(name)
                    .map(AdminValue::python_str)
                    .unwrap_or_default()
            };
            let outcome: Result<String, AppError> = if read("title").starts_with("Blocked") {
                Err(AppError {
                    message: "Blocked rows cannot be entered.".to_owned(),
                    ..AppError::default()
                })
            } else {
                Ok(format!(
                    "https://app.example.com/as/{}?by={}",
                    read("id"),
                    request.operator_id
                ))
            };
            Box::pin(async move { outcome })
        }),
    );
    handlers
}
