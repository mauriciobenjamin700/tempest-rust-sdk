//! The `passwords` scenario: the users admin taking `hashed_password` as
//! a password field and devices with a nullable `pin`, as
//! `scripts/python_admin_passwords_fixtures.py` declares them.

use tempest_rust_sdk::admin::{AdminModel, AdminModelOptions};
use tempest_rust_sdk::auth::PasswordPolicy;

use super::models::users;
use super::strings;

pub mod pw_devices {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "PwDevice")]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "pw_devices")]
    pub struct Model {
        #[sea_orm(column_type = "String(StringLen::N(80))")]
        pub label: String,
        #[sea_orm(column_type = "String(StringLen::N(100))", nullable)]
        pub pin: Option<String>,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

pub fn passwords_models() -> Vec<AdminModel> {
    vec![
        AdminModel::new::<users::Entity>(AdminModelOptions {
            list_display: Some(strings(&["email", "name", "hashed_password"])),
            password_fields: strings(&["hashed_password"]),
            password_policy: Some(PasswordPolicy {
                min_length: 10,
                ..PasswordPolicy::default()
            }),
            ..AdminModelOptions::default()
        })
        .expect("users"),
        AdminModel::new::<pw_devices::Entity>(AdminModelOptions {
            list_display: Some(strings(&["label", "pin"])),
            password_fields: strings(&["pin"]),
            ..AdminModelOptions::default()
        })
        .expect("pw_devices"),
    ]
}
