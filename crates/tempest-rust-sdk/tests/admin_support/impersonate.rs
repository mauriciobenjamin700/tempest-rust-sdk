//! The `impersonate` scenario: customers with a "log in as" handler and a
//! model without one, as `scripts/python_admin_impersonate_fixtures.py`
//! declares them.

use std::sync::Arc;

use tempest_rust_sdk::AppError;
use tempest_rust_sdk::admin::{
    AdminImpersonateHandlers, AdminImpersonation, AdminModel, AdminModelOptions, AdminValue,
};

use super::models::users;
use super::strings;

pub mod im_customers {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "ImCustomer")]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "im_customers")]
    pub struct Model {
        #[sea_orm(column_type = "String(StringLen::N(120))")]
        pub email: String,
        pub is_admin: bool,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

pub mod im_plain {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "ImPlain")]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "im_plain")]
    pub struct Model {
        #[sea_orm(column_type = "String(StringLen::N(80))")]
        pub label: String,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

pub fn impersonate_models() -> Vec<AdminModel> {
    vec![
        AdminModel::new::<im_customers::Entity>(AdminModelOptions {
            list_display: Some(strings(&["email", "is_admin"])),
            ..AdminModelOptions::default()
        })
        .expect("im_customers"),
        AdminModel::new::<im_plain::Entity>(AdminModelOptions {
            list_display: Some(strings(&["label"])),
            ..AdminModelOptions::default()
        })
        .expect("im_plain"),
    ]
}

/// The recorder's `_enter`: a URL naming the account and the operator,
/// refused for a `blocked` account.
pub fn impersonate_handlers() -> AdminImpersonateHandlers<users::Model> {
    let mut handlers: AdminImpersonateHandlers<users::Model> = AdminImpersonateHandlers::new();
    handlers.insert(
        "im_customers".to_owned(),
        Arc::new(|request: AdminImpersonation<users::Model>| {
            let email: String = request
                .account
                .get("email")
                .map(AdminValue::python_str)
                .unwrap_or_default();
            let id: String = request
                .account
                .get("id")
                .map(AdminValue::python_str)
                .unwrap_or_default();
            let outcome: Result<String, AppError> = if email.starts_with("blocked") {
                Err(AppError {
                    message: "This customer is locked.".to_owned(),
                    ..AppError::default()
                })
            } else {
                Ok(format!(
                    "https://app.example.com/as/{id}?by={}",
                    request.operator_id
                ))
            };
            Box::pin(async move { outcome })
        }),
    );
    handlers
}
