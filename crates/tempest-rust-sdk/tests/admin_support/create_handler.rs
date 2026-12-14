//! The `create_handler` scenario: keys minted by a handler from a
//! `NewKeySchema`, both tables scoped by owner, as
//! `scripts/python_admin_create_handler_fixtures.py` declares them.

use std::sync::Arc;

use sea_orm::{ActiveModelTrait, ColumnTrait, Condition, EntityTrait, PaginatorTrait, Set};
use tempest_rust_sdk::Schema;
use tempest_rust_sdk::admin::{
    AdminActionResult, AdminCreateHandler, AdminModel, AdminModelOptions, AdminRowScope,
    AdminSecret,
};
use tempest_rust_sdk::exceptions::AppError;
use uuid::Uuid;

use super::models::users;
use super::strings;

pub mod ck_teams {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "CkTeam")]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "ck_teams")]
    pub struct Model {
        #[sea_orm(column_type = "String(StringLen::N(40))")]
        pub name: String,
        #[sea_orm(column_type = "String(StringLen::N(120))")]
        pub owner: String,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

pub mod ck_keys {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "CkKey")]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "ck_keys")]
    pub struct Model {
        #[sea_orm(column_type = "String(StringLen::N(40))")]
        pub name: String,
        #[sea_orm(column_type = "String(StringLen::N(120))")]
        pub owner: String,
        #[sea_orm(column_type = "String(StringLen::N(20))")]
        pub prefix: String,
        #[sea_orm(nullable)]
        pub team_id: Option<Uuid>,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {
        #[sea_orm(
            belongs_to = "super::ck_teams::Entity",
            from = "Column::TeamId",
            to = "super::ck_teams::Column::Id"
        )]
        Team,
    }
}

/// The recorder's `NewKeySchema`.
#[derive(Schema)]
pub struct NewKeySchema {
    #[schema(min_length = 2)]
    name: String,
    team_id: Option<Uuid>,
    #[schema(default = "ana@example.com")]
    owner: String,
    #[schema(default = true)]
    reveal: bool,
}

fn handler() -> AdminCreateHandler {
    AdminCreateHandler::new(|data: NewKeySchema, ctx| async move {
        if data.name == "boom" {
            return Err(AppError {
                message: "Key name taken.".to_owned(),
                ..AppError::default()
            });
        }
        let taken: u64 = ck_keys::Entity::find()
            .count(ctx.txn.as_ref())
            .await
            .map_err(AppError::from)?;
        let prefix: String = format!("pk{}", taken + 1);
        ck_keys::ActiveModel {
            id: Set((ctx.uuid_factory)()),
            is_active: Set(true),
            created_at: Set(ctx.now),
            updated_at: Set(ctx.now),
            name: Set(data.name.clone()),
            owner: Set(data.owner.clone()),
            prefix: Set(prefix.clone()),
            team_id: Set(data.team_id),
        }
        .insert(ctx.txn.as_ref())
        .await
        .map_err(AppError::from)?;
        let result = if data.reveal {
            AdminActionResult::new("Key created.").with_secrets(vec![AdminSecret {
                label: "Key".to_owned(),
                value: format!("sk-{prefix}"),
            }])
        } else {
            AdminActionResult::new(format!("Key {} created.", data.name))
        };
        Ok(Some(result))
    })
    .with_label("New key")
}

/// The keys admin alone, for the configuration test.
pub fn create_handler_keys() -> AdminModel {
    create_handler_models().remove(1)
}

pub fn create_handler_models() -> Vec<AdminModel> {
    vec![
        AdminModel::new::<ck_teams::Entity>(AdminModelOptions {
            list_display: Some(strings(&["name", "owner"])),
            ..AdminModelOptions::default()
        })
        .expect("ck_teams"),
        AdminModel::new::<ck_keys::Entity>(AdminModelOptions {
            list_display: Some(strings(&["name", "owner", "prefix"])),
            create_handler: Some(handler()),
            ..AdminModelOptions::default()
        })
        .expect("ck_keys"),
    ]
}

pub fn create_handler_scope() -> AdminRowScope<users::Model> {
    Arc::new(|principal: &users::Model, admin: &AdminModel| {
        let owner: String = principal.email.clone();
        match admin.get_slug().as_str() {
            "ck_teams" => Some(Condition::all().add(ck_teams::Column::Owner.eq(owner))),
            "ck_keys" => Some(Condition::all().add(ck_keys::Column::Owner.eq(owner))),
            _ => None,
        }
    })
}
