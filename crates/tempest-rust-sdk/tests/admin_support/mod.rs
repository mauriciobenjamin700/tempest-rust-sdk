//! Models, sites, policies, row scopes and seeding helpers shared by
//! `tests/admin_contract.rs`.

use std::sync::{Arc, Mutex, PoisonError};

use chrono::{DateTime, NaiveDate, SecondsFormat, Utc};
use sea_orm::sea_query::{Alias, Order, Query, TableCreateStatement};
use sea_orm::{ColumnTrait, Condition, ConnectionTrait, DatabaseConnection, DbBackend, Schema};
use serde_json::{Map, Value};
use tempest_rust_sdk::admin::{
    AdminAccessPolicy, AdminColumn, AdminCountStrategy, AdminInline, AdminManyToMany, AdminModel,
    AdminModelOptions, AdminPermission, AdminRowScope, AdminSite, AdminSiteOptions, AdminTheme,
    AdminValue, ColumnKind, PageQuery,
};
use tempest_rust_sdk::db::Filters;
use tempest_rust_sdk::throttle::{
    AttemptThrottle, AttemptThrottleOptions, InMemoryThrottleBackend,
};
use uuid::Uuid;

mod action_schema;
mod actions;
mod actors;
mod audit;
mod audit_writes;
mod bulk_edit;
mod choices;
mod create_handler;
mod impersonate;
mod import;
mod lenses;
#[cfg(feature = "geo")]
mod location_map;
mod manual_payout_preset;
pub mod masks;
mod metrics;
mod models;
mod passwords;
mod related;
mod sql_shell;
#[cfg(feature = "storage")]
mod storage;
#[cfg(feature = "tasks")]
mod tasks_logs;
mod upload;

pub use action_schema::si_orders;
pub use actions::action_policy;
pub use create_handler::{ck_keys, ck_teams, create_handler_keys};
pub use import::{im_items, recorded_body};
pub use metrics::{scenario_site_options, scenario_surface_policy};
pub use sql_shell::sql_shell_options;
#[cfg(feature = "storage")]
pub use storage::storage_options;
#[cfg(feature = "tasks")]
pub use tasks_logs::tasks_logs_options;
pub use upload::up_docs;

pub use actors::{ac_lines, ac_notes};
pub use audit::{au_audit, au_items, au_plain};
pub use audit_writes::{audit_writes_handlers, aw_audit, aw_items};
pub use bulk_edit::{be_items, be_owners, be_tags};
pub use impersonate::{im_customers, im_plain, impersonate_handlers};
pub use lenses::ln_tickets;
pub use models::*;
pub use passwords::pw_devices;
pub use related::{rc_notes, rc_owners, rc_tasks};

/// The junction tables of the many-to-many scenario: `(table, source
/// column, target column)`.
pub const JUNCTIONS: [(&str, &str, &str); 3] = [
    ("m2m_post_labels", "post_id", "label_id"),
    ("m2m_post_tags", "post_id", "tag_id"),
    ("m2m_post_vaults", "post_id", "vault_id"),
];

fn junction(table: &str) -> Option<(&'static str, &'static str, &'static str)> {
    JUNCTIONS.into_iter().find(|(name, _, _)| *name == table)
}

fn uuid_of(value: &Value) -> Uuid {
    value.as_str().expect("uuid text").parse().expect("uuid")
}

async fn seed_links(db: &DatabaseConnection, table: &str, records: &Value) {
    let (_, source, target) = junction(table).expect("junction");
    for record in records.as_array().expect("rows") {
        let insert = Query::insert()
            .into_table(Alias::new(table))
            .columns([Alias::new(source), Alias::new(target)])
            .values_panic([
                uuid_of(&record[source]).into(),
                uuid_of(&record[target]).into(),
            ])
            .to_owned();
        db.execute(&insert).await.expect("seeds a link");
    }
}

async fn stored_links(db: &DatabaseConnection, table: &str) -> Value {
    let (_, source, target) = junction(table).expect("junction");
    let select = Query::select()
        .columns([Alias::new(source), Alias::new(target)])
        .from(Alias::new(table))
        .order_by(Alias::new(source), Order::Asc)
        .order_by(Alias::new(target), Order::Asc)
        .to_owned();
    let rows = db.query_all(&select).await.expect("reads the links");
    Value::from(
        rows.iter()
            .map(|row| {
                let mut link: Map<String, Value> = Map::new();
                for column in [source, target] {
                    let id: Uuid = row.try_get("", column).expect("uuid");
                    link.insert(column.to_owned(), Value::from(id.to_string()));
                }
                Value::Object(link)
            })
            .collect::<Vec<Value>>(),
    )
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
        display_timezone: text(&site["display_timezone"]),
        ..AdminSiteOptions::default()
    }
}

pub async fn create_tables(db: &DatabaseConnection) {
    let schema: Schema = Schema::new(DbBackend::Sqlite);
    #[cfg_attr(
        not(feature = "geo"),
        expect(unused_mut, reason = "only geo adds tables")
    )]
    let mut statements: Vec<TableCreateStatement> = vec![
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
        schema.create_table_from_entity(m2m_posts::Entity),
        schema.create_table_from_entity(m2m_tags::Entity),
        schema.create_table_from_entity(m2m_labels::Entity),
        schema.create_table_from_entity(m2m_vaults::Entity),
        schema.create_table_from_entity(date_events::Entity),
        schema.create_table_from_entity(tz_events::Entity),
        schema.create_table_from_entity(tz_slots::Entity),
        schema.create_table_from_entity(act_orders::Entity),
        schema.create_table_from_entity(aa_versions::Entity),
        schema.create_table_from_entity(ap_users::Entity),
        schema.create_table_from_entity(ap_entries::Entity),
        schema.create_table_from_entity(ap_payouts::Entity),
        schema.create_table_from_entity(manual_payout_preset::mpp_users::Entity),
        schema.create_table_from_entity(manual_payout_preset::mpp_entries::Entity),
        schema.create_table_from_entity(manual_payout_preset::mpp_payouts::Entity),
        schema.create_table_from_entity(manual_payout_preset::mpp_audit::Entity),
        schema.create_table_from_entity(ch_tickets::Entity),
        schema.create_table_from_entity(lk_items::Entity),
        schema.create_table_from_entity(dp_items::Entity),
        schema.create_table_from_entity(dp_plain::Entity),
        schema.create_table_from_entity(rc_owners::Entity),
        schema.create_table_from_entity(rc_tasks::Entity),
        schema.create_table_from_entity(rc_notes::Entity),
        schema.create_table_from_entity(ln_tickets::Entity),
        schema.create_table_from_entity(be_owners::Entity),
        schema.create_table_from_entity(be_items::Entity),
        schema.create_table_from_entity(be_tags::Entity),
        schema.create_table_from_entity(pw_devices::Entity),
        schema.create_table_from_entity(im_customers::Entity),
        schema.create_table_from_entity(im_plain::Entity),
        schema.create_table_from_entity(ac_notes::Entity),
        schema.create_table_from_entity(ac_lines::Entity),
        schema.create_table_from_entity(au_items::Entity),
        schema.create_table_from_entity(au_plain::Entity),
        schema.create_table_from_entity(au_audit::Entity),
        schema.create_table_from_entity(aw_items::Entity),
        schema.create_table_from_entity(aw_audit::Entity),
        schema.create_table_from_entity(si_orders::Entity),
        schema.create_table_from_entity(ck_teams::Entity),
        schema.create_table_from_entity(ck_keys::Entity),
        schema.create_table_from_entity(im_items::Entity),
        schema.create_table_from_entity(up_docs::Entity),
    ];
    #[cfg(feature = "geo")]
    statements.extend(location_map::location_tables(&schema));
    for statement in &statements {
        db.execute(statement).await.expect("creates");
    }
    for (table, source, target) in JUNCTIONS {
        db.execute_unprepared(&format!(
            "CREATE TABLE {table} ({source} BLOB NOT NULL, {target} BLOB NOT NULL, PRIMARY KEY ({source}, {target}))"
        ))
        .await
        .expect("creates the junction");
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

fn date_models() -> Vec<AdminModel> {
    vec![
        AdminModel::new::<User>(AdminModelOptions {
            list_display: Some(strings(&["email", "name"])),
            ..AdminModelOptions::default()
        })
        .expect("users"),
        AdminModel::new::<date_events::Entity>(AdminModelOptions {
            list_display: Some(strings(&["name", "happened_on", "created_at"])),
            list_filter: strings(&["created_at", "happened_on", "is_active"]),
            search_fields: strings(&["name"]),
            page_size: 2,
            ..AdminModelOptions::default()
        })
        .expect("date_events"),
    ]
}

fn timezone_models() -> Vec<AdminModel> {
    vec![
        AdminModel::new::<User>(AdminModelOptions {
            list_display: Some(strings(&["email", "name"])),
            ..AdminModelOptions::default()
        })
        .expect("users"),
        AdminModel::new::<tz_events::Entity>(AdminModelOptions {
            list_display: Some(strings(&["name", "starts_at", "created_at"])),
            list_filter: strings(&["created_at"]),
            ordering: Some("created_at".to_owned()),
            ..AdminModelOptions::default()
        })
        .expect("tz_events"),
        AdminModel::new::<tz_slots::Entity>(AdminModelOptions {
            list_display: Some(strings(&["label", "opens_at"])),
            list_filter: strings(&["opens_at"]),
            display_timezone: Some("Pacific/Kiritimati".to_owned()),
            ..AdminModelOptions::default()
        })
        .expect("tz_slots"),
    ]
}

fn m2m_models() -> Vec<AdminModel> {
    let m2m_fields: Vec<AdminManyToMany> = vec![
        AdminManyToMany::new::<m2m_tags::Entity>("tags", "m2m_post_tags", "post_id", "tag_id")
            .expect("tags"),
        AdminManyToMany::new::<m2m_labels::Entity>(
            "labels",
            "m2m_post_labels",
            "post_id",
            "label_id",
        )
        .expect("labels"),
        AdminManyToMany::new::<m2m_vaults::Entity>(
            "vaults",
            "m2m_post_vaults",
            "post_id",
            "vault_id",
        )
        .expect("vaults"),
    ];
    vec![
        AdminModel::new::<User>(AdminModelOptions {
            list_display: Some(strings(&["email", "name"])),
            ..AdminModelOptions::default()
        })
        .expect("users"),
        AdminModel::new::<m2m_posts::Entity>(AdminModelOptions {
            list_display: Some(strings(&["title"])),
            m2m_fields,
            ..AdminModelOptions::default()
        })
        .expect("m2m_posts"),
        AdminModel::new::<m2m_tags::Entity>(AdminModelOptions {
            list_display: Some(strings(&["name"])),
            ..AdminModelOptions::default()
        })
        .expect("m2m_tags"),
        AdminModel::new::<m2m_vaults::Entity>(AdminModelOptions {
            list_display: Some(strings(&["name"])),
            ..AdminModelOptions::default()
        })
        .expect("m2m_vaults"),
    ]
}

pub fn scenario_models(scenario: &Value) -> Vec<AdminModel> {
    match scenario["name"].as_str() {
        Some("export") => export_models(),
        Some("scope") => scope_models(),
        Some("fk") => fk_models(),
        Some("inline") => inline_models(),
        Some("formset") => formset_models(),
        Some("m2m") => m2m_models(),
        Some("dates") => date_models(),
        Some("timezone") => timezone_models(),
        Some("actions") => actions::action_models(),
        Some("artifact") => actions::artifact_models(),
        Some("payout") => actions::payout_models(),
        Some("manual_payout_preset") => manual_payout_preset::manual_payout_preset_models(),
        Some("choices") => choices::choices_models(),
        Some("locks") => choices::locks_models(),
        Some("duplicate") => choices::duplicate_models(),
        Some("related") => related::related_models(),
        Some("lenses") => lenses::lenses_models(),
        Some("bulk_edit") => bulk_edit::bulk_edit_models(),
        Some("passwords") => passwords::passwords_models(),
        Some("impersonate") => impersonate::impersonate_models(),
        Some("actors") => actors::actors_models(),
        Some("audit") => audit::audit_models(),
        Some("audit_writes") => audit_writes::audit_writes_models(),
        Some("action_schema") => action_schema::action_schema_models(),
        Some("create_handler") => create_handler::create_handler_models(),
        Some("import" | "import_xlsx") => import::import_models(),
        Some("upload") => upload::upload_models(),
        Some("metrics" | "metrics_policy" | "metrics_surface") => metrics::metrics_models(),
        #[cfg(feature = "geo")]
        Some("location_map" | "location_map_denied") => location_map::location_map_models(),
        Some(
            "sql_shell" | "sql_shell_default" | "tasks_logs" | "tasks_logs_denied" | "storage"
            | "storage_read_only" | "storage_denied",
        ) => Vec::new(),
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
    if scenario["name"] == "m2m" {
        return vec![
            AdminModel::new::<m2m_labels::Entity>(AdminModelOptions::default())
                .expect("m2m_labels"),
        ];
    }
    if scenario["name"] == "payout" {
        return actions::payout_extra_models();
    }
    if scenario["name"] == "manual_payout_preset" {
        return manual_payout_preset::manual_payout_preset_extra_models();
    }
    if scenario["name"] == "related" {
        return related::related_extra_models();
    }
    if scenario["name"] == "audit_writes" {
        return audit_writes::audit_writes_extra_models();
    }
    #[cfg(feature = "geo")]
    if matches!(
        scenario["name"].as_str(),
        Some("location_map" | "location_map_denied")
    ) {
        return location_map::location_map_extra_models();
    }
    if scenario["name"] == "audit" {
        let mut extra: Vec<AdminModel> = audit::audit_extra_models();
        extra.push(AdminModel::new::<users::Entity>(AdminModelOptions::default()).expect("users"));
        return extra;
    }
    if [
        "impersonate",
        "action_schema",
        "create_handler",
        "import",
        "upload",
        "import_xlsx",
        "sql_shell",
        "sql_shell_default",
        "tasks_logs",
        "tasks_logs_denied",
        "storage",
        "storage_read_only",
        "storage_denied",
    ]
    .contains(&scenario["name"].as_str().unwrap_or_default())
    {
        return vec![
            AdminModel::new::<users::Entity>(AdminModelOptions::default()).expect("users"),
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
        Some("m2m") => Arc::new(
            |_principal: &users::Model, admin: &AdminModel, _: AdminPermission| {
                !matches!(admin.get_slug().as_str(), "admin_users" | "m2m_vaults")
            },
        ),
        Some(
            "dates"
            | "timezone"
            | "actions"
            | "artifact"
            | "payout"
            | "manual_payout_preset"
            | "choices"
            | "locks"
            | "duplicate"
            | "related"
            | "lenses"
            | "bulk_edit"
            | "impersonate"
            | "audit"
            | "audit_writes"
            | "action_schema"
            | "create_handler"
            | "import"
            | "import_xlsx"
            | "upload"
            | "metrics_policy"
            | "metrics_surface"
            | "sql_shell"
            | "sql_shell_default",
        ) => Arc::new(
            |_principal: &users::Model, admin: &AdminModel, _: AdminPermission| {
                admin.get_slug() != "admin_users"
            },
        ),
        Some("location_map_denied") => Arc::new(
            |_principal: &users::Model, admin: &AdminModel, _: AdminPermission| {
                admin.get_slug() != "lm_customers"
            },
        ),
        Some("tasks_logs_denied" | "storage_denied") => {
            Arc::new(|_principal: &users::Model, _admin: &AdminModel, _: AdminPermission| true)
        }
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
        Some("create_handler") => Some(create_handler::create_handler_scope()),
        Some("import" | "import_xlsx") => Some(import::import_scope()),
        Some("actions") => Some(Arc::new(|principal: &users::Model, admin: &AdminModel| {
            (admin.get_slug() == "act_orders").then(|| {
                Condition::all().add(act_orders::Column::Owner.eq(principal.email.clone()))
            })
        })),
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
        Some("m2m") => Some(Arc::new(|principal: &users::Model, admin: &AdminModel| {
            (admin.get_slug() == "m2m_tags")
                .then(|| Condition::all().add(m2m_tags::Column::Owner.eq(principal.email.clone())))
        })),
        Some("actors") => Some(actors::actors_scope()),
        Some("bulk_edit") => Some(Arc::new(|_principal: &users::Model, admin: &AdminModel| {
            bulk_edit::bulk_edit_scope(admin)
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
            let format: SecondsFormat = if instant.timestamp_subsec_micros() == 0 {
                SecondsFormat::Secs
            } else {
                SecondsFormat::Micros
            };
            Value::from(instant.to_rfc3339_opts(format, false))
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
        if junction(table).is_some() {
            continue;
        }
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
                .insert(db, values, Vec::new(), None)
                .await
                .expect("seeds");
        }
    }
    for (table, records) in rows.as_object().expect("seed tables") {
        if junction(table).is_some() {
            seed_links(db, table, records).await;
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
        if junction(table).is_some() {
            tables.insert(table.clone(), stored_links(db, table).await);
            continue;
        }
        let admin: &AdminModel = resolve_table(site, extra, table);
        let names: Vec<String> = recorded
            .as_array()
            .and_then(|rows| rows.first())
            .and_then(Value::as_object)
            .map(|row| row.keys().cloned().collect())
            .unwrap_or_default();
        let order_col: &str = if table == "mpp_entries" {
            "balance_after_cents"
        } else {
            "id"
        };
        let rows = admin
            .entity()
            .page(
                db,
                PageQuery {
                    filters: Filters::new(),
                    condition: None,
                    order: Some((order_col.to_owned(), true)),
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

/// An in-memory throttle on the scenario clock.
pub fn throttle(
    clock: &Arc<Mutex<DateTime<Utc>>>,
    max_attempts: i64,
    window_seconds: u64,
) -> AttemptThrottle {
    let clock: Arc<Mutex<DateTime<Utc>>> = Arc::clone(clock);
    let backend = InMemoryThrottleBackend::with_clock(Arc::new(move || {
        let now: DateTime<Utc> = *clock.lock().unwrap_or_else(PoisonError::into_inner);
        #[expect(clippy::cast_precision_loss, reason = "test timestamps fit a float")]
        let seconds: f64 = now.timestamp() as f64;
        seconds
    }));
    AttemptThrottle::new(
        Arc::new(backend),
        max_attempts,
        window_seconds,
        AttemptThrottleOptions::default(),
    )
    .expect("throttle")
}
