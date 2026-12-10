//! Contract tests: `make_admin_router` answers as Python's admin panel.
//!
//! `tests/fixtures/admin.json` is recorded by
//! `scripts/python_admin_fixtures.py` from a real FastAPI app with
//! `make_admin_router` over SQLite in memory. Each scenario is rebuilt here
//! with the same site, models, policy and throttles, the same seed rows,
//! one clock set to each step's recorded `now`, ids drawn as `UUID(int=n)`
//! and tokens as `t<n>x<nbytes>`; every step sends the recorded request
//! (cookies included) and compares the status, the headers the panel sets,
//! the `Set-Cookie` headers and the raw body byte for byte (the static
//! files by SHA-256), and each scenario ends comparing every row.
//!
//! `tests/fixtures/admin_export.json` (`scripts/python_admin_export_fixtures.py`)
//! is one more scenario of the same shape, over its own tables: the CSV
//! and JSON export.
//! `tests/fixtures/admin_scope.json` (`scripts/python_admin_scope_fixtures.py`)
//! drives the row scope: notes scoped to the signed-in e-mail and flags
//! scoped to the active rows.
#![cfg(all(feature = "admin", feature = "sqlite"))]

use std::fmt::Write as _;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::extract::Request;
use axum::response::Response;
use chrono::{DateTime, NaiveDate, SecondsFormat, Utc};
use sea_orm::{ColumnTrait, Condition, ConnectionTrait, DatabaseConnection, DbBackend, Schema};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use tempest_rust_sdk::admin::{
    ADMIN_EXPORT_MAX_ROWS, AdminAccessPolicy, AdminColumn, AdminCountStrategy, AdminModel,
    AdminModelOptions, AdminPermission, AdminRouterOptions, AdminRowScope, AdminSite,
    AdminSiteOptions, AdminTheme, AdminThrottle, AdminValue, ColumnKind, PageQuery,
    UserModelAuthBackend, make_admin_router,
};
use tempest_rust_sdk::db::{AsyncDatabaseManager, DatabaseOptions, Filters};
use tempest_rust_sdk::throttle::{
    AttemptThrottle, AttemptThrottleOptions, InMemoryThrottleBackend,
};
use tower::ServiceExt;
use uuid::Uuid;

const FIXTURES: &str = include_str!("fixtures/admin.json");
const EXPORT_FIXTURES: &str = include_str!("fixtures/admin_export.json");
const SCOPE_FIXTURES: &str = include_str!("fixtures/admin_scope.json");

/// The response headers the contract compares, besides `Set-Cookie`.
const HEADERS: [&str; 7] = [
    "content-type",
    "location",
    "retry-after",
    "cache-control",
    "pragma",
    "referrer-policy",
    "content-disposition",
];

/// The export steps of `export_prices`, where Rust differs from Python
/// (D11): the `Numeric` column is a float in Rust, not a `Decimal`. Each
/// pair is Python's text and Rust's.
const PRICE_STEPS: [(&str, &[(&str, &str)]); 2] = [
    (
        "export_prices_csv",
        &[("'-7.25", "-7.25"), ("12.50", "12.5")],
    ),
    (
        "export_prices_json",
        &[("\"-7.25\"", "-7.25"), ("\"12.50\"", "12.5")],
    ),
];

/// The step Python answers `500` and Rust `404 record not found` (D11):
/// an identity that is not a UUID, looked up in a UUID column.
const NOT_UUID_STEP: &str = "detail_not_uuid";

mod users {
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

mod products {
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

mod categories {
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

mod entries {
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

mod prices {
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

mod notes {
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

mod flags {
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

type User = users::Entity;

/// The models of the scope scenario, as `_build_scope_site` registers them.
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

/// `_own_notes` and `_active_flags`.
fn scope() -> AdminRowScope<users::Model> {
    Arc::new(
        |principal: &users::Model, admin: &AdminModel| match admin.get_slug().as_str() {
            "scoped_notes" => {
                Some(Condition::all().add(notes::Column::Owner.eq(principal.email.clone())))
            }
            "scoped_flags" => Some(Condition::all().add(flags::Column::IsActive.eq(true))),
            _ => None,
        },
    )
}

fn fixtures() -> Value {
    serde_json::from_str(FIXTURES).expect("fixture is valid JSON")
}

fn export_fixtures() -> Value {
    serde_json::from_str(EXPORT_FIXTURES).expect("fixture is valid JSON")
}

fn text(value: &Value) -> Option<String> {
    value.as_str().map(str::to_owned)
}

fn parse_now(value: &Value) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(value.as_str().expect("now"))
        .expect("rfc3339")
        .with_timezone(&Utc)
}

/// The site of a scenario, as `_site_arguments` builds it.
fn site_options(site: &Value) -> AdminSiteOptions {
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

fn strings(names: &[&str]) -> Vec<String> {
    names.iter().map(|name| (*name).to_owned()).collect()
}

/// The models of the export scenario, as `_build_export_site` registers them.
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

/// The registered models of a scenario.
fn scenario_models(scenario: &Value) -> Vec<AdminModel> {
    if scenario["name"] == "export" {
        return export_models();
    }
    if scenario["name"] == "scope" {
        return scope_models();
    }
    models(&text(&scenario["locale"]).expect("locale")).into()
}

/// The three registered models, as `_build_site` registers them.
fn models(locale: &str) -> [AdminModel; 3] {
    let readonly: Vec<String> = if locale == "pt-BR" {
        strings(&["quantity"])
    } else {
        Vec::new()
    };
    [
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

/// `_deny_policy`: hide `categories`, refuse deleting a product.
fn deny_policy() -> AdminAccessPolicy<users::Model> {
    Arc::new(
        |_principal: &users::Model, admin: &AdminModel, action: AdminPermission| {
            let slug: String = admin.get_slug();
            slug != "categories" && !(slug == "products" && action == AdminPermission::Delete)
        },
    )
}

/// `_hide_users`: hide `admin_users`, allow everything else.
fn hide_users() -> AdminAccessPolicy<users::Model> {
    Arc::new(
        |_principal: &users::Model, admin: &AdminModel, _: AdminPermission| {
            admin.get_slug() != "admin_users"
        },
    )
}

/// A recorded column value as the panel stores it.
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

/// A stored value as `_json_value` writes it.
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

async fn seed(db: &DatabaseConnection, site: &AdminSite, rows: &Value) {
    for (table, records) in rows.as_object().expect("seed tables") {
        let admin: &AdminModel = site.get(table).expect("registered table");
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

async fn stored_rows(db: &DatabaseConnection, site: &AdminSite, expected: &Value) -> Value {
    let mut tables: Map<String, Value> = Map::new();
    for (table, recorded) in expected.as_object().expect("tables") {
        let admin: &AdminModel = site.get(table).expect("registered table");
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

fn canonical_cookie(header: &str) -> String {
    header
        .split("; ")
        .map(|part| {
            if part.to_ascii_lowercase().starts_with("expires=") {
                "expires=<now>"
            } else {
                part
            }
        })
        .collect::<Vec<&str>>()
        .join("; ")
}

fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .fold(String::new(), |mut hex, byte| {
            let _ = write!(hex, "{byte:02x}");
            hex
        })
}

/// One rebuilt scenario: the app, its database and its clock.
struct Scenario {
    app: Router,
    db: DatabaseConnection,
    site: AdminSite,
    clock: Arc<Mutex<DateTime<Utc>>>,
}

fn throttle(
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

async fn build(scenario: &Value) -> Scenario {
    let manager = AsyncDatabaseManager::new("sqlite::memory:", DatabaseOptions::default());
    manager.connect().await.expect("connects");
    let db: DatabaseConnection = manager.connection().expect("connected");
    let schema: Schema = Schema::new(DbBackend::Sqlite);
    for statement in [
        schema.create_table_from_entity(User::default()),
        schema.create_table_from_entity(products::Entity),
        schema.create_table_from_entity(categories::Entity),
        schema.create_table_from_entity(entries::Entity),
        schema.create_table_from_entity(prices::Entity),
        schema.create_table_from_entity(notes::Entity),
        schema.create_table_from_entity(flags::Entity),
    ] {
        db.execute(&statement).await.expect("creates");
    }
    let title: String = text(&scenario["site"]["title"]).expect("title");
    let mut site: AdminSite = AdminSite::new(title, site_options(&scenario["site"])).expect("site");
    for admin in scenario_models(scenario) {
        site.register(admin).expect("registers");
    }
    seed(&db, &site, &scenario["seed"]).await;
    let clock: Arc<Mutex<DateTime<Utc>>> =
        Arc::new(Mutex::new(parse_now(&json!("2026-01-01T12:00:00+00:00"))));
    let tokens: Arc<AtomicUsize> = Arc::new(AtomicUsize::new(0));
    let ids: Arc<AtomicU64> = Arc::new(AtomicU64::new(0));
    let mut options = AdminRouterOptions::new(
        db.clone(),
        UserModelAuthBackend::<User>::new("Contract"),
        fixtures()["secret_key"].as_str().expect("secret"),
    );
    options.cookie_secure = scenario["cookie_secure"].as_bool().expect("cookie_secure");
    if scenario["policy"].as_bool().expect("policy") {
        options.access_policy = Some(
            if scenario["name"] == "export" || scenario["name"] == "scope" {
                hide_users()
            } else {
                deny_policy()
            },
        );
    }
    if scenario["name"] == "scope" {
        options.row_scope = Some(scope());
    }
    if let Some(cap) = scenario["export_max_rows"].as_u64() {
        options.export_max_rows = cap;
    }
    options.login_throttle = AdminThrottle::Custom(throttle(&clock, 3, 900));
    options.login_ip_throttle = if scenario["ip_throttle"].as_bool().expect("ip_throttle") {
        AdminThrottle::Custom(throttle(&clock, 2, 900))
    } else {
        AdminThrottle::Disabled
    };
    options.mfa_throttle = Some(throttle(&clock, 2, 600));
    let now: Arc<Mutex<DateTime<Utc>>> = Arc::clone(&clock);
    options.clock = Arc::new(move || *now.lock().unwrap_or_else(PoisonError::into_inner));
    options.token_factory = Arc::new(move |nbytes: usize| {
        let n: usize = tokens.fetch_add(1, Ordering::SeqCst) + 1;
        format!("t{n}x{nbytes}")
    });
    options.uuid_factory =
        Arc::new(move || Uuid::from_u128(u128::from(ids.fetch_add(1, Ordering::SeqCst) + 1)));
    let app: Router = make_admin_router(site.clone(), options).expect("router");
    Scenario {
        app,
        db,
        site,
        clock,
    }
}

fn request(recorded: &Value) -> Request {
    let mut builder = Request::builder()
        .method(recorded["method"].as_str().expect("method"))
        .uri(recorded["path"].as_str().expect("path"))
        .header("host", "testserver");
    if let Some(cookie) = recorded["cookie"].as_str() {
        builder = builder.header("cookie", cookie);
    }
    let body: Body = match recorded["body"].as_str() {
        Some(content) => {
            builder = builder.header("content-type", "application/x-www-form-urlencoded");
            Body::from(content.to_owned())
        }
        None => Body::empty(),
    };
    builder.body(body).expect("request")
}

/// Status, compared headers, `Set-Cookie` and body of a response.
struct Answer {
    status: u16,
    headers: Map<String, Value>,
    set_cookie: Vec<String>,
    body: Vec<u8>,
}

async fn send(app: &Router, recorded: &Value) -> Answer {
    let response: Response = app
        .clone()
        .oneshot(request(recorded))
        .await
        .expect("responds");
    let status: u16 = response.status().as_u16();
    let headers: Map<String, Value> = HEADERS
        .iter()
        .filter_map(|name| {
            let value = response.headers().get(*name)?;
            Some((
                (*name).to_owned(),
                Value::from(value.to_str().expect("ascii")),
            ))
        })
        .collect();
    let set_cookie: Vec<String> = response
        .headers()
        .get_all("set-cookie")
        .iter()
        .map(|value| canonical_cookie(value.to_str().expect("ascii")))
        .collect();
    let body: Vec<u8> = to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("body")
        .to_vec();
    Answer {
        status,
        headers,
        set_cookie,
        body,
    }
}

async fn run(scenario: &Value) {
    let name: &str = scenario["name"].as_str().expect("name");
    let built: Scenario = build(scenario).await;
    for step in scenario["steps"].as_array().expect("steps") {
        let label: String = format!("{name}/{}", step["name"].as_str().expect("step"));
        *built.clock.lock().unwrap_or_else(PoisonError::into_inner) = parse_now(&step["now"]);
        let answer: Answer = send(&built.app, &step["request"]).await;
        if step["name"] == NOT_UUID_STEP {
            assert_eq!(answer.status, 404, "{label}: D11 deviation");
            assert_eq!(answer.body, br#"{"detail":"record not found"}"#, "{label}");
            continue;
        }
        let text: String = String::from_utf8_lossy(&answer.body).into_owned();
        let deviations: &[(&str, &str)] = PRICE_STEPS
            .iter()
            .find(|(name, _)| step["name"] == *name)
            .map_or(&[], |(_, pairs)| pairs);
        if !deviations.is_empty() {
            let expected: String = rust_price_export(step, deviations);
            assert_eq!(text, expected, "{label}: D11 deviation");
            assert_eq!(
                u64::from(answer.status),
                step["status"].as_u64().expect("status")
            );
            assert_eq!(
                Value::Object(answer.headers),
                step["headers"],
                "{label}: headers"
            );
            continue;
        }
        assert_eq!(
            u64::from(answer.status),
            step["status"].as_u64().expect("status"),
            "{label}: {text}"
        );
        assert_eq!(
            Value::Object(answer.headers),
            step["headers"],
            "{label}: headers"
        );
        let cookies: Vec<String> = step["set_cookie"]
            .as_array()
            .expect("set_cookie")
            .iter()
            .map(|cookie| cookie.as_str().expect("cookie").to_owned())
            .collect();
        assert_eq!(answer.set_cookie, cookies, "{label}: set-cookie");
        if let Some(expected) = step["body"].as_str() {
            assert_eq!(text, expected, "{label}: body");
        } else {
            assert_eq!(
                Some(sha256_hex(&answer.body).as_str()),
                step["sha256"].as_str(),
                "{label}: sha256"
            );
        }
        assert_eq!(
            answer.body.len() as u64,
            step["length"].as_u64().expect("length"),
            "{label}: length"
        );
    }
    let rows: Value = stored_rows(&built.db, &built.site, &scenario["rows"]).await;
    assert_eq!(rows, scenario["rows"], "{name}: rows");
}

/// Python's body of a `PRICE_STEPS` step with each Python text swapped for
/// Rust's; every Python text must be in the recorded body.
fn rust_price_export(step: &Value, deviations: &[(&str, &str)]) -> String {
    let mut body: String = step["body"].as_str().expect("body").to_owned();
    for (python, rust) in deviations {
        assert!(body.contains(python), "{python} in {body}");
        body = body.replacen(python, rust, 1);
    }
    body
}

#[tokio::test]
async fn english_scenario_matches_python() {
    run(&fixtures()["scenarios"][0]).await;
}

#[tokio::test]
async fn portuguese_scenario_with_policy_matches_python() {
    run(&fixtures()["scenarios"][1]).await;
}

#[tokio::test]
async fn ip_throttle_scenario_matches_python() {
    run(&fixtures()["scenarios"][2]).await;
}

#[tokio::test]
async fn export_scenario_matches_python() {
    run(&export_fixtures()["scenarios"][0]).await;
}

#[tokio::test]
async fn scope_scenario_matches_python() {
    let fixture: Value = serde_json::from_str(SCOPE_FIXTURES).expect("fixture is valid JSON");
    run(&fixture["scenarios"][0]).await;
}

#[tokio::test]
async fn python_exports_a_decimal_as_text_and_leaves_semicolons_bare() {
    let fixture: Value = export_fixtures();
    let steps: &Vec<Value> = fixture["scenarios"][0]["steps"].as_array().expect("steps");
    let body = |name: &str| -> String {
        steps
            .iter()
            .find(|step| step["name"] == name)
            .and_then(|step| text(&step["body"]))
            .expect("recorded")
    };
    let csv: String = body("export_prices_csv");
    assert!(csv.contains("\r\nFee;=1+1,12.50,"), "{csv}");
    assert!(csv.contains("\r\nRefund,'-7.25,"), "{csv}");
    assert!(body("export_prices_json").contains(r#""amount": "12.50""#));
}

#[tokio::test]
async fn export_max_rows_zero_is_refused() {
    let manager = AsyncDatabaseManager::new("sqlite::memory:", DatabaseOptions::default());
    manager.connect().await.expect("connects");
    let mut options = AdminRouterOptions::new(
        manager.connection().expect("connected"),
        UserModelAuthBackend::<User>::new("Contract"),
        fixtures()["secret_key"].as_str().expect("secret"),
    );
    assert_eq!(options.export_max_rows, ADMIN_EXPORT_MAX_ROWS);
    assert_eq!(ADMIN_EXPORT_MAX_ROWS, 5000);
    options.export_max_rows = 0;
    let site: AdminSite =
        AdminSite::new("Admin", site_options(&json!({"locale": "en"}))).expect("site");
    let error = make_admin_router(site, options).expect_err("refused");
    assert_eq!(
        error.to_string(),
        "make_admin_router `export_max_rows` must be >= 1"
    );
}

#[tokio::test]
async fn every_recorded_scenario_is_replayed() {
    let names: Vec<String> = fixtures()["scenarios"]
        .as_array()
        .expect("scenarios")
        .iter()
        .map(|scenario| text(&scenario["name"]).expect("name"))
        .collect();
    assert_eq!(names, ["en", "pt_br_policy", "ip_throttle"]);
}

#[tokio::test]
async fn python_answers_500_for_an_identity_that_is_not_a_uuid() {
    let fixture: Value = fixtures();
    let step: &Value = fixture["scenarios"][0]["steps"]
        .as_array()
        .expect("steps")
        .iter()
        .find(|step| step["name"] == NOT_UUID_STEP)
        .expect("recorded");
    assert_eq!(step["status"], 500);
    assert_eq!(step["body"], "Internal Server Error");
}
