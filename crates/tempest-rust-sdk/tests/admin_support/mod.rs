//! Models, sites, policies, row scopes and seeding helpers shared by
//! `tests/admin_contract.rs`.

use std::sync::Arc;

use chrono::{DateTime, NaiveDate, SecondsFormat, Utc};
use sea_orm::{ColumnTrait, Condition, ConnectionTrait, DatabaseConnection, DbBackend, Schema};
use serde_json::{Map, Value};
use tempest_rust_sdk::admin::{
    AdminAccessPolicy, AdminColumn, AdminCountStrategy, AdminInline, AdminModel, AdminModelOptions,
    AdminPermission, AdminRowScope, AdminSite, AdminSiteOptions, AdminTheme, AdminValue,
    ColumnKind, PageQuery,
};
use tempest_rust_sdk::db::Filters;

pub mod users {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "ContractUser", user, mfa)]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "admin_users")]
    pub struct Model {
        #[sea_orm(column_type = "String(StringLen::N(80))", nullable)]
        pub name: Option<String>,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

pub mod products {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "ContractProduct")]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "products")]
    pub struct Model {
        #[sea_orm(column_type = "String(StringLen::N(120))")]
        pub name: String,
        #[sea_orm(column_type = "String(StringLen::N(32))", unique)]
        pub sku: String,
        #[sea_orm(column_type = "Text", nullable)]
        pub description: Option<String>,
        #[sea_orm(default_value = 0.0)]
        pub price: f64,
        #[sea_orm(default_value = 0)]
        pub quantity: i32,
        #[sea_orm(default_value = true)]
        pub in_stock: bool,
        pub released_on: Option<Date>,
        pub attributes: Option<Json>,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

pub mod categories {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "ContractCategory")]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "categories")]
    pub struct Model {
        #[sea_orm(column_type = "String(StringLen::N(60))")]
        pub title: String,
        pub position: Option<i32>,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

pub mod entries {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "ContractEntry")]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "export_entries")]
    pub struct Model {
        #[sea_orm(column_type = "String(StringLen::N(200))")]
        pub label: String,
        #[sea_orm(column_type = "Text", nullable)]
        pub note: Option<String>,
        pub reference: Option<Uuid>,
        #[sea_orm(default_value = false)]
        pub flag: bool,
        pub happened_at: Option<DateTimeUtc>,
        pub score: Option<f64>,
        pub rank: Option<i32>,
        pub meta: Option<Json>,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

pub mod prices {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "ContractPrice")]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "export_prices")]
    pub struct Model {
        #[sea_orm(column_type = "String(StringLen::N(60))")]
        pub label: String,
        #[sea_orm(column_type = "Decimal(Some((10, 2)))", nullable)]
        pub amount: Option<f64>,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

pub mod notes {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "ScopedNote")]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "scoped_notes")]
    pub struct Model {
        #[sea_orm(column_type = "String(StringLen::N(120))")]
        pub title: String,
        #[sea_orm(column_type = "String(StringLen::N(120))")]
        pub owner: String,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

pub mod flags {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "ScopedFlag")]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "scoped_flags")]
    pub struct Model {
        #[sea_orm(column_type = "String(StringLen::N(60))")]
        pub label: String,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

pub mod fk_teams {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "FkTeam")]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "fk_teams")]
    pub struct Model {
        #[sea_orm(column_type = "String(StringLen::N(80))")]
        pub name: String,
        #[sea_orm(column_type = "String(StringLen::N(120))")]
        pub owner: String,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

pub mod fk_customers {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "FkCustomer")]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "fk_customers")]
    pub struct Model {
        #[sea_orm(column_type = "String(StringLen::N(120))")]
        pub name: String,
        #[sea_orm(column_type = "String(StringLen::N(120))")]
        pub email: String,
        #[sea_orm(column_type = "String(StringLen::N(120))")]
        pub owner: String,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

pub mod fk_tags {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "FkTag")]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "fk_tags")]
    pub struct Model {
        #[sea_orm(column_type = "String(StringLen::N(40))", nullable)]
        pub code: Option<String>,
        #[sea_orm(column_type = "String(StringLen::N(80))", nullable)]
        pub label: Option<String>,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

pub mod fk_vaults {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "FkVault")]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "fk_vaults")]
    pub struct Model {
        #[sea_orm(column_type = "String(StringLen::N(80))")]
        pub name: String,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

pub mod fk_externals {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "FkExternal")]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "fk_externals")]
    pub struct Model {
        #[sea_orm(column_type = "String(StringLen::N(80))")]
        pub name: String,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

pub mod fk_work_items {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "FkWorkItem")]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "fk_work_items")]
    pub struct Model {
        #[sea_orm(column_type = "String(StringLen::N(120))")]
        pub title: String,
        pub team_id: Uuid,
        pub customer_id: Option<Uuid>,
        pub tag_id: Option<Uuid>,
        pub vault_id: Option<Uuid>,
        pub denied_id: Option<Uuid>,
        pub external_id: Option<Uuid>,
        pub unmanaged_ac_id: Option<Uuid>,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {
        #[sea_orm(
            belongs_to = "super::fk_teams::Entity",
            from = "Column::TeamId",
            to = "super::fk_teams::Column::Id"
        )]
        Team,
        #[sea_orm(
            belongs_to = "super::fk_customers::Entity",
            from = "Column::CustomerId",
            to = "super::fk_customers::Column::Id"
        )]
        Customer,
        #[sea_orm(
            belongs_to = "super::fk_tags::Entity",
            from = "Column::TagId",
            to = "super::fk_tags::Column::Id"
        )]
        Tag,
        #[sea_orm(
            belongs_to = "super::fk_vaults::Entity",
            from = "Column::VaultId",
            to = "super::fk_vaults::Column::Id"
        )]
        Vault,
        #[sea_orm(
            belongs_to = "super::fk_vaults::Entity",
            from = "Column::DeniedId",
            to = "super::fk_vaults::Column::Id"
        )]
        Denied,
        #[sea_orm(
            belongs_to = "super::fk_externals::Entity",
            from = "Column::ExternalId",
            to = "super::fk_externals::Column::Id"
        )]
        External,
        #[sea_orm(
            belongs_to = "super::fk_externals::Entity",
            from = "Column::UnmanagedAcId",
            to = "super::fk_externals::Column::Id"
        )]
        UnmanagedAc,
    }
}

pub mod inline_authors {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "InlineAuthor")]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "inline_authors")]
    pub struct Model {
        #[sea_orm(column_type = "String(StringLen::N(80))")]
        pub name: String,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

pub mod inline_tasks {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "InlineTask")]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "inline_tasks")]
    pub struct Model {
        #[sea_orm(column_type = "String(StringLen::N(120))")]
        pub title: String,
        pub owner_id: Uuid,
        pub reviewer_id: Option<Uuid>,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {
        #[sea_orm(
            belongs_to = "super::inline_authors::Entity",
            from = "Column::OwnerId",
            to = "super::inline_authors::Column::Id"
        )]
        Owner,
        #[sea_orm(
            belongs_to = "super::inline_authors::Entity",
            from = "Column::ReviewerId",
            to = "super::inline_authors::Column::Id"
        )]
        Reviewer,
    }
}

pub mod inline_notes {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "InlineNote")]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "inline_notes")]
    pub struct Model {
        #[sea_orm(column_type = "String(StringLen::N(200))")]
        pub body: String,
        #[sea_orm(column_type = "String(StringLen::N(120))")]
        pub hashed_password: String,
        pub owner_id: Uuid,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {
        #[sea_orm(
            belongs_to = "super::inline_authors::Entity",
            from = "Column::OwnerId",
            to = "super::inline_authors::Column::Id"
        )]
        Owner,
    }
}

pub mod inline_vaults {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "InlineVault")]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "inline_vaults")]
    pub struct Model {
        #[sea_orm(column_type = "String(StringLen::N(80))")]
        pub secret: String,
        pub owner_id: Uuid,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {
        #[sea_orm(
            belongs_to = "super::inline_authors::Entity",
            from = "Column::OwnerId",
            to = "super::inline_authors::Column::Id"
        )]
        Owner,
    }
}

pub mod fs_authors {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "FsAuthor")]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "fs_authors")]
    pub struct Model {
        #[sea_orm(column_type = "String(StringLen::N(80))")]
        pub name: String,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

pub mod fs_labels {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "FsLabel")]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "fs_labels")]
    pub struct Model {
        #[sea_orm(column_type = "String(StringLen::N(80))")]
        pub text: String,
        pub author_id: Uuid,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {
        #[sea_orm(
            belongs_to = "super::fs_authors::Entity",
            from = "Column::AuthorId",
            to = "super::fs_authors::Column::Id"
        )]
        Author,
    }
}

pub mod fs_notes {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "FsNote")]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "fs_notes")]
    pub struct Model {
        #[sea_orm(column_type = "String(StringLen::N(120))")]
        pub body: String,
        pub author_id: Uuid,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {
        #[sea_orm(
            belongs_to = "super::fs_authors::Entity",
            from = "Column::AuthorId",
            to = "super::fs_authors::Column::Id"
        )]
        Author,
    }
}

pub mod fs_tasks {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "FsTask")]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "fs_tasks")]
    pub struct Model {
        #[sea_orm(column_type = "String(StringLen::N(120))")]
        pub title: String,
        #[sea_orm(default_value = 0)]
        pub points: i32,
        pub author_id: Uuid,
        pub reviewer_id: Option<Uuid>,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {
        #[sea_orm(
            belongs_to = "super::fs_authors::Entity",
            from = "Column::AuthorId",
            to = "super::fs_authors::Column::Id"
        )]
        Author,
        #[sea_orm(
            belongs_to = "super::fs_authors::Entity",
            from = "Column::ReviewerId",
            to = "super::fs_authors::Column::Id"
        )]
        Reviewer,
    }
}

pub type User = users::Entity;

pub fn text(value: &Value) -> Option<String> {
    value.as_str().map(str::to_owned)
}

pub fn parse_now(value: &Value) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(value.as_str().expect("now"))
        .expect("rfc3339")
        .with_timezone(&Utc)
}

pub fn strings(names: &[&str]) -> Vec<String> {
    names.iter().map(|name| (*name).to_owned()).collect()
}

pub fn site_options(site: &Value) -> AdminSiteOptions {
    let mut theme: AdminTheme = AdminTheme::default();
    if let Some(recorded) = site["theme"].as_object() {
        if let Some(accent) = recorded.get("accent").and_then(text) {
            theme.accent = accent;
        }
        theme.dark_mode = recorded
            .get("dark_mode")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        theme.font_family = recorded.get("font_family").and_then(text);
        if let Some(footer) = recorded.get("footer_text").and_then(text) {
            theme.footer_text = footer;
        }
        theme.logo_url = recorded.get("logo_url").and_then(text);
    }
    AdminSiteOptions {
        brand: text(&site["brand"]),
        index_subtitle: text(&site["index_subtitle"]),
        site_url: text(&site["site_url"]),
        theme,
        locale: text(&site["locale"]).expect("locale"),
    }
}

pub async fn create_tables(db: &DatabaseConnection) {
    let schema: Schema = Schema::new(DbBackend::Sqlite);
    for statement in [
        schema.create_table_from_entity(User::default()),
        schema.create_table_from_entity(products::Entity),
        schema.create_table_from_entity(categories::Entity),
        schema.create_table_from_entity(entries::Entity),
        schema.create_table_from_entity(prices::Entity),
        schema.create_table_from_entity(notes::Entity),
        schema.create_table_from_entity(flags::Entity),
        schema.create_table_from_entity(fk_teams::Entity),
        schema.create_table_from_entity(fk_customers::Entity),
        schema.create_table_from_entity(fk_tags::Entity),
        schema.create_table_from_entity(fk_vaults::Entity),
        schema.create_table_from_entity(fk_externals::Entity),
        schema.create_table_from_entity(fk_work_items::Entity),
        schema.create_table_from_entity(inline_authors::Entity),
        schema.create_table_from_entity(inline_tasks::Entity),
        schema.create_table_from_entity(inline_notes::Entity),
        schema.create_table_from_entity(inline_vaults::Entity),
        schema.create_table_from_entity(fs_authors::Entity),
        schema.create_table_from_entity(fs_labels::Entity),
        schema.create_table_from_entity(fs_notes::Entity),
        schema.create_table_from_entity(fs_tasks::Entity),
    ] {
        db.execute(&statement).await.expect("creates");
    }
}

fn default_models(locale: &str) -> Vec<AdminModel> {
    let readonly: Vec<String> = if locale == "pt-BR" {
        strings(&["quantity"])
    } else {
        Vec::new()
    };
    vec![
        AdminModel::new::<products::Entity>(AdminModelOptions {
            search_fields: strings(&["name", "sku"]),
            list_filter: strings(&["in_stock", "sku"]),
            readonly_fields: readonly,
            ordering: Some("name".to_owned()),
            page_size: 2,
            ..AdminModelOptions::default()
        })
        .expect("products"),
        AdminModel::new::<User>(AdminModelOptions {
            list_display: Some(strings(&["email", "name", "is_admin", "last_login_at"])),
            search_fields: strings(&["email", "name"]),
            can_create: false,
            can_delete: false,
            can_toggle_active: false,
            ..AdminModelOptions::default()
        })
        .expect("users"),
        AdminModel::new::<categories::Entity>(AdminModelOptions {
            verbose_name: Some("Kind".to_owned()),
            readonly_fields: strings(&["position"]),
            ordering: Some("-title".to_owned()),
            count_strategy: AdminCountStrategy::None,
            can_delete: false,
            page_size: 1,
            ..AdminModelOptions::default()
        })
        .expect("categories"),
    ]
}

fn export_models() -> Vec<AdminModel> {
    vec![
        AdminModel::new::<User>(AdminModelOptions {
            list_display: Some(strings(&["email", "name"])),
            ..AdminModelOptions::default()
        })
        .expect("users"),
        AdminModel::new::<entries::Entity>(AdminModelOptions {
            list_display: Some(strings(&[
                "label",
                "note",
                "reference",
                "flag",
                "happened_at",
                "score",
                "rank",
                "meta",
                "created_at",
                "id",
            ])),
            search_fields: strings(&["label", "note"]),
            list_filter: strings(&["flag"]),
            ..AdminModelOptions::default()
        })
        .expect("entries"),
        AdminModel::new::<prices::Entity>(AdminModelOptions::default()).expect("prices"),
    ]
}

fn scope_models() -> Vec<AdminModel> {
    vec![
        AdminModel::new::<User>(AdminModelOptions {
            list_display: Some(strings(&["email", "name"])),
            ..AdminModelOptions::default()
        })
        .expect("users"),
        AdminModel::new::<notes::Entity>(AdminModelOptions {
            list_display: Some(strings(&["title", "owner", "is_active"])),
            search_fields: strings(&["title"]),
            ..AdminModelOptions::default()
        })
        .expect("notes"),
        AdminModel::new::<flags::Entity>(AdminModelOptions {
            list_display: Some(strings(&["label", "is_active"])),
            ..AdminModelOptions::default()
        })
        .expect("flags"),
    ]
}

fn fk_models() -> Vec<AdminModel> {
    vec![
        AdminModel::new::<User>(AdminModelOptions {
            list_display: Some(strings(&["email", "name"])),
            ..AdminModelOptions::default()
        })
        .expect("users"),
        AdminModel::new::<fk_teams::Entity>(AdminModelOptions {
            list_display: Some(strings(&["name", "owner"])),
            search_fields: strings(&["name"]),
            ..AdminModelOptions::default()
        })
        .expect("fk_teams"),
        AdminModel::new::<fk_customers::Entity>(AdminModelOptions {
            list_display: Some(strings(&["name", "email"])),
            search_fields: strings(&["name", "email"]),
            ..AdminModelOptions::default()
        })
        .expect("fk_customers"),
        AdminModel::new::<fk_tags::Entity>(AdminModelOptions {
            list_display: Some(strings(&["code", "label"])),
            search_fields: strings(&["code"]),
            ..AdminModelOptions::default()
        })
        .expect("fk_tags"),
        AdminModel::new::<fk_vaults::Entity>(AdminModelOptions {
            list_display: Some(strings(&["name"])),
            search_fields: strings(&["name"]),
            ..AdminModelOptions::default()
        })
        .expect("fk_vaults"),
        AdminModel::new::<fk_work_items::Entity>(AdminModelOptions {
            list_display: Some(strings(&["title", "team_id", "customer_id", "tag_id"])),
            list_filter: strings(&["team_id", "tag_id", "vault_id"]),
            autocomplete_fields: strings(&["customer_id", "denied_id", "unmanaged_ac_id"]),
            ..AdminModelOptions::default()
        })
        .expect("fk_work_items"),
    ]
}

fn inline_models() -> Vec<AdminModel> {
    let inlines: Vec<AdminInline> = vec![
        AdminInline::new::<inline_tasks::Entity>("owner_id").expect("owner_id"),
        AdminInline::new::<inline_tasks::Entity>("reviewer_id")
            .expect("reviewer_id")
            .with_list_display(["title", "is_active"])
            .with_label("Reviews"),
        AdminInline::new::<inline_notes::Entity>("owner_id").expect("notes"),
        AdminInline::new::<inline_vaults::Entity>("owner_id").expect("vaults"),
    ];
    vec![
        AdminModel::new::<User>(AdminModelOptions {
            list_display: Some(strings(&["email", "name"])),
            ..AdminModelOptions::default()
        })
        .expect("users"),
        AdminModel::new::<inline_authors::Entity>(AdminModelOptions {
            list_display: Some(strings(&["name"])),
            inlines,
            ..AdminModelOptions::default()
        })
        .expect("inline_authors"),
        AdminModel::new::<inline_tasks::Entity>(AdminModelOptions {
            list_display: Some(strings(&["title", "owner_id", "is_active"])),
            ..AdminModelOptions::default()
        })
        .expect("inline_tasks"),
        AdminModel::new::<inline_vaults::Entity>(AdminModelOptions {
            list_display: Some(strings(&["secret"])),
            ..AdminModelOptions::default()
        })
        .expect("inline_vaults"),
    ]
}

fn formset_models() -> Vec<AdminModel> {
    let inlines: Vec<AdminInline> = vec![
        AdminInline::new::<fs_tasks::Entity>("author_id")
            .expect("tasks")
            .with_editable(true)
            .with_can_delete(true),
        AdminInline::new::<fs_labels::Entity>("author_id")
            .expect("labels")
            .with_editable(true)
            .with_can_delete(true)
            .with_label("Labels"),
        AdminInline::new::<fs_notes::Entity>("author_id").expect("notes"),
    ];
    vec![
        AdminModel::new::<User>(AdminModelOptions {
            list_display: Some(strings(&["email", "name"])),
            ..AdminModelOptions::default()
        })
        .expect("users"),
        AdminModel::new::<fs_authors::Entity>(AdminModelOptions {
            list_display: Some(strings(&["name"])),
            inlines,
            ..AdminModelOptions::default()
        })
        .expect("fs_authors"),
        AdminModel::new::<fs_tasks::Entity>(AdminModelOptions {
            list_display: Some(strings(&["title", "points"])),
            search_fields: strings(&["title"]),
            autocomplete_fields: strings(&["reviewer_id"]),
            ..AdminModelOptions::default()
        })
        .expect("fs_tasks"),
        AdminModel::new::<fs_labels::Entity>(AdminModelOptions {
            list_display: Some(strings(&["text"])),
            can_delete: false,
            ..AdminModelOptions::default()
        })
        .expect("fs_labels"),
        AdminModel::new::<fs_notes::Entity>(AdminModelOptions {
            list_display: Some(strings(&["body"])),
            ..AdminModelOptions::default()
        })
        .expect("fs_notes"),
    ]
}

pub fn scenario_models(scenario: &Value) -> Vec<AdminModel> {
    match scenario["name"].as_str() {
        Some("export") => export_models(),
        Some("scope") => scope_models(),
        Some("fk") => fk_models(),
        Some("inline") => inline_models(),
        Some("formset") => formset_models(),
        _ => default_models(&text(&scenario["locale"]).expect("locale")),
    }
}

/// Unregistered tables a scenario seeds and compares at the end.
pub fn extra_models(scenario: &Value) -> Vec<AdminModel> {
    if scenario["name"] == "fk" {
        return vec![
            AdminModel::new::<fk_externals::Entity>(AdminModelOptions::default())
                .expect("fk_externals"),
        ];
    }
    if scenario["name"] == "inline" {
        return vec![
            AdminModel::new::<inline_notes::Entity>(AdminModelOptions::default())
                .expect("inline_notes"),
        ];
    }
    Vec::new()
}

pub fn scenario_policy(scenario: &Value) -> Option<AdminAccessPolicy<users::Model>> {
    if !scenario["policy"].as_bool().expect("policy") {
        return None;
    }
    Some(match scenario["name"].as_str() {
        Some("export" | "scope") => Arc::new(
            |_principal: &users::Model, admin: &AdminModel, _: AdminPermission| {
                admin.get_slug() != "admin_users"
            },
        ),
        Some("fk") => Arc::new(
            |_principal: &users::Model, admin: &AdminModel, _: AdminPermission| {
                !matches!(admin.get_slug().as_str(), "admin_users" | "fk_vaults")
            },
        ),
        Some("inline") => Arc::new(
            |_principal: &users::Model, admin: &AdminModel, _: AdminPermission| {
                !matches!(admin.get_slug().as_str(), "admin_users" | "inline_vaults")
            },
        ),
        Some("formset") => Arc::new(
            |_principal: &users::Model, admin: &AdminModel, action: AdminPermission| {
                let slug: String = admin.get_slug();
                slug != "admin_users" && !(slug == "fs_labels" && action == AdminPermission::Create)
            },
        ),
        _ => Arc::new(
            |_principal: &users::Model, admin: &AdminModel, action: AdminPermission| {
                let slug: String = admin.get_slug();
                slug != "categories" && !(slug == "products" && action == AdminPermission::Delete)
            },
        ),
    })
}

pub fn scenario_scope(scenario: &Value) -> Option<AdminRowScope<users::Model>> {
    match scenario["name"].as_str() {
        Some("scope") => Some(Arc::new(
            |principal: &users::Model, admin: &AdminModel| match admin.get_slug().as_str() {
                "scoped_notes" => {
                    Some(Condition::all().add(notes::Column::Owner.eq(principal.email.clone())))
                }
                "scoped_flags" => Some(Condition::all().add(flags::Column::IsActive.eq(true))),
                _ => None,
            },
        )),
        Some("fk") => Some(Arc::new(
            |principal: &users::Model, admin: &AdminModel| match admin.get_slug().as_str() {
                "fk_teams" => {
                    Some(Condition::all().add(fk_teams::Column::Owner.eq(principal.email.clone())))
                }
                "fk_customers" => Some(
                    Condition::all().add(fk_customers::Column::Owner.eq(principal.email.clone())),
                ),
                _ => None,
            },
        )),
        Some("inline") => Some(Arc::new(|_principal: &users::Model, admin: &AdminModel| {
            (admin.get_slug() == "inline_tasks")
                .then(|| Condition::all().add(inline_tasks::Column::Title.ne("Hidden")))
        })),
        Some("formset") => Some(Arc::new(|_principal: &users::Model, admin: &AdminModel| {
            (admin.get_slug() == "fs_tasks")
                .then(|| Condition::all().add(fs_tasks::Column::Title.ne("Hidden")))
        })),
        _ => None,
    }
}

fn seed_value(column: &AdminColumn, value: &Value) -> AdminValue {
    if value.is_null() {
        return AdminValue::None;
    }
    let raw: &str = value.as_str().unwrap_or_default();
    match column.kind {
        ColumnKind::Bool => AdminValue::Bool(value.as_bool().expect("bool")),
        ColumnKind::Int => AdminValue::Int(value.as_i64().expect("int")),
        ColumnKind::Float => AdminValue::Float(value.as_f64().expect("float")),
        ColumnKind::Uuid => AdminValue::Uuid(raw.parse().expect("uuid")),
        ColumnKind::DateTime => AdminValue::DateTime(parse_now(value)),
        ColumnKind::Date => AdminValue::Date(raw.parse::<NaiveDate>().expect("date")),
        ColumnKind::Json => AdminValue::Json(value.clone()),
        _ => AdminValue::Text(raw.to_owned()),
    }
}

fn json_value(value: &AdminValue) -> Value {
    match value {
        AdminValue::None => Value::Null,
        AdminValue::Bool(flag) => Value::from(*flag),
        AdminValue::Int(number) => Value::from(*number),
        AdminValue::Float(number) => Value::from(*number),
        AdminValue::Text(text) => Value::from(text.clone()),
        AdminValue::Uuid(id) => Value::from(id.to_string()),
        AdminValue::DateTime(instant) => {
            Value::from(instant.to_rfc3339_opts(SecondsFormat::AutoSi, false))
        }
        AdminValue::Date(day) => Value::from(day.to_string()),
        AdminValue::Time(time) => Value::from(time.to_string()),
        AdminValue::Json(document) => document.clone(),
    }
}

fn resolve_table<'a>(site: &'a AdminSite, extra: &'a [AdminModel], table: &str) -> &'a AdminModel {
    site.get(table)
        .or_else(|| extra.iter().find(|admin| admin.get_slug() == table))
        .expect("known scenario table")
}

pub async fn seed(db: &DatabaseConnection, site: &AdminSite, extra: &[AdminModel], rows: &Value) {
    for (table, records) in rows.as_object().expect("seed tables") {
        let admin: &AdminModel = resolve_table(site, extra, table);
        for record in records.as_array().expect("rows") {
            let mut record: Map<String, Value> = record.as_object().expect("row").clone();
            if !record.contains_key("updated_at") {
                let created: Value = record["created_at"].clone();
                record.insert("updated_at".to_owned(), created);
            }
            let values: Vec<(String, AdminValue)> = record
                .iter()
                .map(|(name, value)| {
                    let column: &AdminColumn = admin.column(name).expect("seeded column");
                    (name.clone(), seed_value(column, value))
                })
                .collect();
            admin
                .entity()
                .insert(db, values, None)
                .await
                .expect("seeds");
        }
    }
}

pub async fn stored_rows(
    db: &DatabaseConnection,
    site: &AdminSite,
    extra: &[AdminModel],
    expected: &Value,
) -> Value {
    let mut tables: Map<String, Value> = Map::new();
    for (table, recorded) in expected.as_object().expect("tables") {
        let admin: &AdminModel = resolve_table(site, extra, table);
        let names: Vec<String> = recorded
            .as_array()
            .and_then(|rows| rows.first())
            .and_then(Value::as_object)
            .map(|row| row.keys().cloned().collect())
            .unwrap_or_default();
        let rows = admin
            .entity()
            .page(
                db,
                PageQuery {
                    filters: Filters::new(),
                    condition: None,
                    order: Some(("id".to_owned(), true)),
                    offset: 0,
                    limit: 1000,
                },
            )
            .await
            .expect("reads the rows");
        let rows: Vec<Value> = rows
            .iter()
            .map(|row| {
                Value::Object(
                    names
                        .iter()
                        .map(|name| {
                            (
                                name.clone(),
                                json_value(row.get(name).unwrap_or(&AdminValue::None)),
                            )
                        })
                        .collect(),
                )
            })
            .collect();
        tables.insert(table.clone(), Value::from(rows));
    }
    Value::Object(tables)
}
