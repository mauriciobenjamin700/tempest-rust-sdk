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
//! `tests/fixtures/admin_fk.json` (`scripts/python_admin_fk_fixtures.py`)
//! drives foreign-key widgets, autocomplete search, FK list filters and
//! target `row_scope` checks.
//! `tests/fixtures/admin_inline.json` (`scripts/python_admin_inline_fixtures.py`)
//! drives the read-only inlines of a detail page.
//! `tests/fixtures/admin_formset.json` (`scripts/python_admin_formset_fixtures.py`)
//! drives the editable inline formset.
//! `tests/fixtures/admin_m2m.json` (`scripts/python_admin_m2m_fixtures.py`)
//! drives the many-to-many multi-selects, their scope and the detail links.
//! `tests/fixtures/admin_dates.json` (`scripts/python_admin_dates_fixtures.py`)
//! drives the date-range list filters and their shortcuts.
//! `tests/fixtures/admin_timezone.json`
//! (`scripts/python_admin_timezone_fixtures.py`) drives `display_timezone`.
//! `tests/fixtures/admin_actions.json` (`scripts/python_admin_actions_fixtures.py`)
//! drives the custom actions, their policy, nonce and secrets page.
//! `tests/fixtures/admin_artifact.json`
//! (`scripts/python_admin_artifact_fixtures.py`) drives
//! `make_activate_artifact_action`. `tests/fixtures/admin_payout.json`
//! (`scripts/python_admin_payout_fixtures.py`) drives the manual payout
//! actions. `tests/fixtures/admin_choices.json`
//! (`scripts/python_admin_choices_fixtures.py`) drives `choices`, and
//! `tests/fixtures/admin_locks.json`
//! (`scripts/python_admin_locks_fixtures.py`) `readonly_fields_for` and
//! `validate_edit`. `tests/fixtures/admin_duplicate.json`
//! (`scripts/python_admin_duplicate_fixtures.py`) drives `can_duplicate`,
//! and `tests/fixtures/admin_related.json`
//! (`scripts/python_admin_related_fixtures.py`) `related_counts`, and
//! `tests/fixtures/admin_lenses.json`
//! (`scripts/python_admin_lenses_fixtures.py`) `lenses`, and
//! `tests/fixtures/admin_bulk_edit.json`
//! (`scripts/python_admin_bulk_edit_fixtures.py`) `bulk_edit_fields`, and
//! `tests/fixtures/admin_passwords.json`
//! (`scripts/python_admin_passwords_fixtures.py`) `password_fields`, and
//! `tests/fixtures/admin_impersonate.json`
//! (`scripts/python_admin_impersonate_fixtures.py`) `impersonate`, and
//! `tests/fixtures/admin_actors.json`
//! (`scripts/python_admin_actors_fixtures.py`) the `created_by` /
//! `updated_by` stamps, and `tests/fixtures/admin_audit.json`
//! (`scripts/python_admin_audit_fixtures.py`) the `audit_model` timeline,
//! and `tests/fixtures/admin_audit_writes.json`
//! (`scripts/python_admin_audit_writes_fixtures.py`) the entries the admin
//! writes. `tests/fixtures/admin_action_schema.json`
//! (`scripts/python_admin_action_schema_fixtures.py`) drives a custom
//! action with an input form, and `tests/fixtures/admin_create_handler.json`
//! (`scripts/python_admin_create_handler_fixtures.py`) the `create_handler`,
//! and `tests/fixtures/admin_import.json`
//! (`scripts/python_admin_import_fixtures.py`) the CSV import, and
//! `tests/fixtures/admin_upload.json`
//! (`scripts/python_admin_upload_fixtures.py`) the upload fields,
//! `admin_metrics.json` (`python_admin_metrics_fixtures.py`) the metrics,
//! `tests/fixtures/admin_import_xlsx.json`
//! (`scripts/python_admin_import_xlsx_fixtures.py`) the `.xlsx` import,
//! whose uploads are recorded as `body_base64`,
//! `tests/fixtures/admin_sql_shell.json`
//! (`scripts/python_admin_sql_shell_fixtures.py`) the SQL console, and
//! `tests/fixtures/admin_tasks_logs.json`
//! (`scripts/python_admin_tasks_logs_fixtures.py`) the task panel and the
//! logs page, and `tests/fixtures/admin_storage.json`
//! (`scripts/python_admin_storage_fixtures.py`) the storage browser, and
//! `tests/fixtures/admin_location_map.json`
//! (`scripts/python_admin_location_map_fixtures.py`) the location maps.
#![cfg(all(feature = "admin", feature = "sqlite", feature = "spreadsheet"))]

mod admin_support;
mod xlsx_dump;

use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::extract::Request;
use axum::response::Response;
use chrono::{DateTime, Utc};
use sea_orm::DatabaseConnection;
use serde_json::{Map, Value, json};
use tempest_rust_sdk::admin::{
    ADMIN_EXPORT_MAX_ROWS, ADMIN_IMPERSONATION_TTL, AdminAction, AdminAuditLog, AdminInline,
    AdminModel, AdminModelOptions, AdminRelatedCount, AdminRouterOptions, AdminSite,
    AdminSiteOptions, AdminThrottle, UserModelAuthBackend, make_admin_router,
    make_jwt_impersonation_handler,
};
use tempest_rust_sdk::auth::{JwtOptions, JwtUtils};
use tempest_rust_sdk::db::{AsyncDatabaseManager, DatabaseOptions};
use tower::ServiceExt;
use uuid::Uuid;

use admin_support::masks::{
    canonical_cookie, empty_text_as_blank, sha256_hex, without_credential, without_payload,
    without_sql_error,
};
use admin_support::{
    User, action_policy, audit_writes_handlers, create_tables, extra_models, fk_work_items,
    impersonate_handlers, inline_tasks, parse_now, scenario_models, scenario_policy,
    scenario_scope, scenario_site_options, scenario_surface_policy, seed, site_options,
    sql_shell_options, stored_rows, strings, text, throttle,
};

const FIXTURES: &str = include_str!("fixtures/admin.json");
const EXPORT_FIXTURES: &str = include_str!("fixtures/admin_export.json");
const SCOPE_FIXTURES: &str = include_str!("fixtures/admin_scope.json");
const FK_FIXTURES: &str = include_str!("fixtures/admin_fk.json");
const INLINE_FIXTURES: &str = include_str!("fixtures/admin_inline.json");
const FORMSET_FIXTURES: &str = include_str!("fixtures/admin_formset.json");
const M2M_FIXTURES: &str = include_str!("fixtures/admin_m2m.json");
const DATES_FIXTURES: &str = include_str!("fixtures/admin_dates.json");
const TIMEZONE_FIXTURES: &str = include_str!("fixtures/admin_timezone.json");
const ACTIONS_FIXTURES: &str = include_str!("fixtures/admin_actions.json");
const ARTIFACT_FIXTURES: &str = include_str!("fixtures/admin_artifact.json");
const PAYOUT_FIXTURES: &str = include_str!("fixtures/admin_payout.json");
const MANUAL_PAYOUT_PRESET_FIXTURES: &str =
    include_str!("fixtures/admin_manual_payout_preset.json");
const CHOICES_FIXTURES: &str = include_str!("fixtures/admin_choices.json");
const LOCKS_FIXTURES: &str = include_str!("fixtures/admin_locks.json");
const DUPLICATE_FIXTURES: &str = include_str!("fixtures/admin_duplicate.json");
const RELATED_FIXTURES: &str = include_str!("fixtures/admin_related.json");
const LENSES_FIXTURES: &str = include_str!("fixtures/admin_lenses.json");
const BULK_EDIT_FIXTURES: &str = include_str!("fixtures/admin_bulk_edit.json");
const PASSWORDS_FIXTURES: &str = include_str!("fixtures/admin_passwords.json");
const IMPERSONATE_FIXTURES: &str = include_str!("fixtures/admin_impersonate.json");
const ACTORS_FIXTURES: &str = include_str!("fixtures/admin_actors.json");
const AUDIT_FIXTURES: &str = include_str!("fixtures/admin_audit.json");
const AUDIT_WRITES_FIXTURES: &str = include_str!("fixtures/admin_audit_writes.json");
const ACTION_SCHEMA_FIXTURES: &str = include_str!("fixtures/admin_action_schema.json");
const CREATE_HANDLER_FIXTURES: &str = include_str!("fixtures/admin_create_handler.json");
const IMPORT_FIXTURES: &str = include_str!("fixtures/admin_import.json");
const UPLOAD_FIXTURES: &str = include_str!("fixtures/admin_upload.json");
const METRICS_FIXTURES: &str = include_str!("fixtures/admin_metrics.json");
const IMPORT_XLSX_FIXTURES: &str = include_str!("fixtures/admin_import_xlsx.json");
const SQL_SHELL_FIXTURES: &str = include_str!("fixtures/admin_sql_shell.json");
const TASKS_LOGS_FIXTURES: &str = include_str!("fixtures/admin_tasks_logs.json");
const STORAGE_FIXTURES: &str = include_str!("fixtures/admin_storage.json");
#[cfg(feature = "geo")]
const LOCATION_MAP_FIXTURES: &str = include_str!("fixtures/admin_location_map.json");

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
    ("export_prices_csv", &[("12.50", "12.5")]),
    (
        "export_prices_json",
        &[("\"-7.25\"", "-7.25"), ("\"12.50\"", "12.5")],
    ),
];

/// An identity that is not a UUID, looked up in a UUID column.
const NOT_UUID_STEP: &str = "detail_not_uuid";

fn fixtures() -> Value {
    serde_json::from_str(FIXTURES).expect("fixture is valid JSON")
}

fn export_fixtures() -> Value {
    serde_json::from_str(EXPORT_FIXTURES).expect("fixture is valid JSON")
}

/// One rebuilt scenario: the app, its database and its clock.
struct Scenario {
    app: Router,
    db: DatabaseConnection,
    site: AdminSite,
    extra: Vec<AdminModel>,
    clock: Arc<Mutex<DateTime<Utc>>>,
}

async fn build(scenario: &Value) -> Scenario {
    let manager = AsyncDatabaseManager::new("sqlite::memory:", DatabaseOptions::default());
    manager.connect().await.expect("connects");
    let db: DatabaseConnection = manager.connection().expect("connected");
    Box::pin(create_tables(&db)).await;
    let title: String = text(&scenario["site"]["title"]).expect("title");
    let mut site: AdminSite = AdminSite::new(title, scenario_site_options(scenario)).expect("site");
    for admin in scenario_models(scenario) {
        site.register(admin).expect("registers");
    }
    let extra: Vec<AdminModel> = extra_models(scenario);
    seed(&db, &site, &extra, &scenario["seed"]).await;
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
    options.access_policy = scenario_policy(scenario);
    options.row_scope = scenario_scope(scenario);
    if scenario["name"] == "actions" {
        options.action_policy = Some(action_policy());
    }
    if scenario["name"] == "impersonate" {
        options.impersonate = impersonate_handlers();
    }
    options.surface_policy = scenario_surface_policy(scenario);
    if scenario["name"] == "audit_writes" {
        options.impersonate = audit_writes_handlers();
    }
    sql_shell_options(scenario, &mut options).await;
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
    #[cfg(feature = "tasks")]
    admin_support::tasks_logs_options(scenario, &mut options, &clock);
    #[cfg(feature = "storage")]
    admin_support::storage_options(scenario, &mut options).await;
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
        extra,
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
    let body: Body = match admin_support::recorded_body(recorded) {
        Some(content) => {
            let kind: &str = recorded["content_type"]
                .as_str()
                .unwrap_or("application/x-www-form-urlencoded");
            builder = builder.header("content-type", kind);
            Body::from(content)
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
    Box::pin(replay(scenario)).await;
}

async fn replay(scenario: &Value) {
    let name: &str = scenario["name"].as_str().expect("name");
    let built: Scenario = Box::pin(build(scenario)).await;
    for step in scenario["steps"].as_array().expect("steps") {
        let label: String = format!("{name}/{}", step["name"].as_str().expect("step"));
        *built.clock.lock().unwrap_or_else(PoisonError::into_inner) = parse_now(&step["now"]);
        let answer: Answer = send(&built.app, &step["request"]).await;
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
        if step["credential_varies"].as_bool().unwrap_or(false) {
            let ours: Vec<String> = answer
                .set_cookie
                .iter()
                .map(|c| without_credential(c))
                .collect();
            let theirs: Vec<String> = cookies.iter().map(|c| without_credential(c)).collect();
            assert_eq!(ours, theirs, "{label}: set-cookie without cfp");
        } else {
            assert_eq!(answer.set_cookie, cookies, "{label}: set-cookie");
        }
        if let Some(workbook) = step.get("xlsx") {
            let workbook: &Value = &empty_text_as_blank(workbook.clone());
            let ours: Value = xlsx_dump::without_default_font(xlsx_dump::dump(&answer.body), false);
            for (ours, theirs) in ours[0]["cells"]
                .as_array()
                .expect("cells")
                .iter()
                .zip(workbook[0]["cells"].as_array().expect("cells"))
            {
                assert_eq!(ours, theirs, "{label}: xlsx cell");
            }
            assert_eq!(&ours, workbook, "{label}: xlsx");
            continue;
        }
        let mask: Option<fn(&str) -> String> = if step["payload_varies"].as_bool() == Some(true) {
            Some(without_payload)
        } else if step["error_varies"].as_bool() == Some(true) {
            Some(without_sql_error)
        } else {
            None
        };
        if let Some(mask) = mask {
            let expected: &str = step["body"].as_str().expect("body");
            assert_eq!(mask(&text), mask(expected), "{label}: masked body");
            continue;
        }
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
    let rows: Value = stored_rows(&built.db, &built.site, &built.extra, &scenario["rows"]).await;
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
async fn fk_scenario_matches_python() {
    let fixture: Value = serde_json::from_str(FK_FIXTURES).expect("fixture is valid JSON");
    run(&fixture["scenarios"][0]).await;
}

#[tokio::test]
async fn inline_scenario_matches_python() {
    let fixture: Value = serde_json::from_str(INLINE_FIXTURES).expect("fixture is valid JSON");
    run(&fixture["scenarios"][0]).await;
}

#[tokio::test]
async fn formset_scenario_matches_python() {
    let fixture: Value = serde_json::from_str(FORMSET_FIXTURES).expect("fixture is valid JSON");
    run(&fixture["scenarios"][0]).await;
}

#[tokio::test]
async fn m2m_scenario_matches_python() {
    let fixture: Value = serde_json::from_str(M2M_FIXTURES).expect("fixture is valid JSON");
    run(&fixture["scenarios"][0]).await;
}

#[tokio::test]
async fn dates_scenario_matches_python() {
    let fixture: Value = serde_json::from_str(DATES_FIXTURES).expect("fixture is valid JSON");
    run(&fixture["scenarios"][0]).await;
}

#[tokio::test]
async fn timezone_scenario_matches_python() {
    let fixture: Value = serde_json::from_str(TIMEZONE_FIXTURES).expect("fixture is valid JSON");
    run(&fixture["scenarios"][0]).await;
}

#[tokio::test]
async fn actions_scenario_matches_python() {
    let fixture: Value = serde_json::from_str(ACTIONS_FIXTURES).expect("fixture is valid JSON");
    run(&fixture["scenarios"][0]).await;
}

#[tokio::test]
async fn artifact_action_scenario_matches_python() {
    let fixture: Value = serde_json::from_str(ARTIFACT_FIXTURES).expect("fixture is valid JSON");
    run(&fixture["scenarios"][0]).await;
}

#[tokio::test]
async fn payout_actions_scenario_matches_python() {
    let fixture: Value = serde_json::from_str(PAYOUT_FIXTURES).expect("fixture is valid JSON");
    run(&fixture["scenarios"][0]).await;
}

#[tokio::test]
async fn manual_payout_preset_scenario_matches_python() {
    let fixture: Value =
        serde_json::from_str(MANUAL_PAYOUT_PRESET_FIXTURES).expect("fixture is valid JSON");
    run(&fixture["scenarios"][0]).await;
}

#[tokio::test]
async fn choices_scenario_matches_python() {
    let fixture: Value = serde_json::from_str(CHOICES_FIXTURES).expect("fixture is valid JSON");
    run(&fixture["scenarios"][0]).await;
}

#[tokio::test]
async fn locks_scenario_matches_python() {
    let fixture: Value = serde_json::from_str(LOCKS_FIXTURES).expect("fixture is valid JSON");
    run(&fixture["scenarios"][0]).await;
}

#[tokio::test]
async fn duplicate_scenario_matches_python() {
    let fixture: Value = serde_json::from_str(DUPLICATE_FIXTURES).expect("fixture is valid JSON");
    run(&fixture["scenarios"][0]).await;
}

#[tokio::test]
async fn related_scenario_matches_python() {
    let fixture: Value = serde_json::from_str(RELATED_FIXTURES).expect("fixture is valid JSON");
    run(&fixture["scenarios"][0]).await;
}

#[tokio::test]
async fn lenses_scenario_matches_python() {
    let fixture: Value = serde_json::from_str(LENSES_FIXTURES).expect("fixture is valid JSON");
    run(&fixture["scenarios"][0]).await;
}

#[tokio::test]
async fn bulk_edit_scenario_matches_python() {
    let fixture: Value = serde_json::from_str(BULK_EDIT_FIXTURES).expect("fixture is valid JSON");
    run(&fixture["scenarios"][0]).await;
}

#[tokio::test]
async fn passwords_scenario_matches_python() {
    let fixture: Value = serde_json::from_str(PASSWORDS_FIXTURES).expect("fixture is valid JSON");
    run(&fixture["scenarios"][0]).await;
}

#[tokio::test]
async fn audit_scenario_matches_python() {
    let fixture: Value = serde_json::from_str(AUDIT_FIXTURES).expect("fixture is valid JSON");
    run(&fixture["scenarios"][0]).await;
}

#[tokio::test]
async fn audit_writes_scenario_matches_python() {
    let fixture: Value =
        serde_json::from_str(AUDIT_WRITES_FIXTURES).expect("fixture is valid JSON");
    run(&fixture["scenarios"][0]).await;
}

#[tokio::test]
async fn action_schema_scenario_matches_python() {
    let fixture: Value =
        serde_json::from_str(ACTION_SCHEMA_FIXTURES).expect("fixture is valid JSON");
    run(&fixture["scenarios"][0]).await;
}

#[tokio::test]
async fn create_handler_scenario_matches_python() {
    let fixture: Value =
        serde_json::from_str(CREATE_HANDLER_FIXTURES).expect("fixture is valid JSON");
    run(&fixture["scenarios"][0]).await;
}

#[cfg(feature = "tasks")]
#[tokio::test]
async fn tasks_logs_scenarios_match_python() {
    let fixture: Value = serde_json::from_str(TASKS_LOGS_FIXTURES).expect("fixture is valid JSON");
    run(&fixture["scenarios"][0]).await;
    run(&fixture["scenarios"][1]).await;
}

#[cfg(feature = "storage")]
#[tokio::test]
async fn storage_scenarios_match_python() {
    let fixture: Value = serde_json::from_str(STORAGE_FIXTURES).expect("fixture is valid JSON");
    for scenario in fixture["scenarios"].as_array().expect("scenarios") {
        run(scenario).await;
    }
}

#[tokio::test]
async fn import_scenario_matches_python() {
    let fixture: Value = serde_json::from_str(IMPORT_FIXTURES).expect("fixture is valid JSON");
    run(&fixture["scenarios"][0]).await;
}

#[tokio::test]
async fn upload_scenario_matches_python() {
    let fixture: Value = serde_json::from_str(UPLOAD_FIXTURES).expect("fixture is valid JSON");
    run(&fixture["scenarios"][0]).await;
}

#[tokio::test]
async fn metrics_scenarios_match_python() {
    let fixture: Value = serde_json::from_str(METRICS_FIXTURES).expect("fixture is valid JSON");
    for scenario in fixture["scenarios"].as_array().expect("scenarios") {
        run(scenario).await;
    }
}

#[cfg(feature = "geo")]
#[tokio::test]
async fn location_map_scenarios_match_python() {
    let fixture: Value =
        serde_json::from_str(LOCATION_MAP_FIXTURES).expect("fixture is valid JSON");
    for scenario in fixture["scenarios"].as_array().expect("scenarios") {
        run(scenario).await;
    }
}

#[tokio::test]
async fn import_xlsx_scenario_matches_python() {
    let fixture: Value = serde_json::from_str(IMPORT_XLSX_FIXTURES).expect("fixture is valid JSON");
    run(&fixture["scenarios"][0]).await;
}

#[tokio::test]
async fn sql_shell_scenario_matches_python() {
    let fixture: Value = serde_json::from_str(SQL_SHELL_FIXTURES).expect("fixture is valid JSON");
    for scenario in fixture["scenarios"].as_array().expect("scenarios") {
        run(scenario).await;
    }
}

#[test]
fn create_handler_replaces_the_column_form() {
    let keys: AdminModel = admin_support::create_handler_keys();
    assert!(keys.creates());
    assert!(!keys.options.can_create);
}

#[test]
fn audited_model_hiding_an_unredacted_column_is_refused() {
    let error = AdminModel::new::<admin_support::au_items::Entity>(AdminModelOptions {
        exclude_fields: vec!["title".to_owned(), "secret".to_owned()],
        audit_model: Some(AdminAuditLog::new::<admin_support::au_audit::Entity>()),
        ..AdminModelOptions::default()
    })
    .expect_err("refused");
    assert_eq!(
        error.to_string(),
        "AdminModel `exclude_fields` hides title on a model audited into AuAudit, which would still store the value. List the columns in AuItem.__audit_redact__ so the audit records the change without it."
    );
}

#[tokio::test]
async fn actors_scenario_matches_python() {
    let fixture: Value = serde_json::from_str(ACTORS_FIXTURES).expect("fixture is valid JSON");
    run(&fixture["scenarios"][0]).await;
}

#[tokio::test]
async fn impersonate_scenario_matches_python() {
    let fixture: Value = serde_json::from_str(IMPERSONATE_FIXTURES).expect("fixture is valid JSON");
    run(&fixture["scenarios"][0]).await;
}

#[test]
fn password_field_on_an_unknown_column_is_refused() {
    let error = AdminModel::new::<admin_support::pw_devices::Entity>(AdminModelOptions {
        password_fields: vec!["secret".to_owned(), "pin".to_owned(), "code".to_owned()],
        ..AdminModelOptions::default()
    })
    .expect_err("refused");
    assert_eq!(
        error.to_string(),
        "AdminModel `password_fields` names columns PwDevice does not have: code, secret"
    );
    let bulk = AdminModel::new::<admin_support::pw_devices::Entity>(AdminModelOptions {
        password_fields: vec!["pin".to_owned()],
        bulk_edit_fields: vec!["pin".to_owned()],
        ..AdminModelOptions::default()
    })
    .expect_err("refused");
    assert!(
        bulk.to_string()
            .starts_with("AdminModel `bulk_edit_fields` names pin,")
    );
}

#[test]
fn bulk_edit_without_edit_or_on_a_locked_column_is_refused() {
    let no_edit = AdminModel::new::<admin_support::be_tags::Entity>(AdminModelOptions {
        can_edit: false,
        bulk_edit_fields: vec!["color".to_owned()],
        ..AdminModelOptions::default()
    })
    .expect_err("refused");
    assert_eq!(
        no_edit.to_string(),
        "AdminModel for BeTag: `bulk_edit_fields` needs can_edit=True"
    );
    let locked = AdminModel::new::<admin_support::be_tags::Entity>(AdminModelOptions {
        readonly_fields: vec!["color".to_owned()],
        bulk_edit_fields: vec!["label".to_owned(), "color".to_owned(), "nope".to_owned()],
        ..AdminModelOptions::default()
    })
    .expect_err("refused");
    assert_eq!(
        locked.to_string(),
        "AdminModel `bulk_edit_fields` names color, nope, which BeTag's edit form does not take as a plain column (not editable, an upload or a password field)"
    );
}

#[test]
fn lens_on_an_unknown_key_is_refused() {
    let error = AdminModel::new::<admin_support::ln_tickets::Entity>(AdminModelOptions {
        lenses: vec![
            tempest_rust_sdk::admin::AdminLens::new("Broken")
                .with_filter("start_in", Value::Null)
                .with_filter("statuz", Value::from("open"))
                .with_filter("priority__near", Value::from(1))
                .with_filter("priority__gte", Value::from(1)),
        ],
        ..AdminModelOptions::default()
    })
    .expect_err("refused");
    assert_eq!(
        error.to_string(),
        "AdminModel lens 'Broken' filters on keys LnTicket cannot resolve: priority__near, statuz"
    );
}

#[test]
fn related_count_on_the_wrong_table_or_twice_is_refused() {
    let tasks = || {
        AdminRelatedCount::new::<admin_support::rc_tasks::Entity>("owner_id")
            .expect("rc_tasks.owner_id")
    };
    let wrong = AdminModel::new::<admin_support::rc_tasks::Entity>(AdminModelOptions {
        related_counts: vec![tasks()],
        ..AdminModelOptions::default()
    })
    .expect_err("refused");
    assert_eq!(
        wrong.to_string(),
        "RelatedCount RcTask.owner_id references 'rc_owners', not 'rc_tasks' of RcTask"
    );
    let twice = AdminModel::new::<admin_support::rc_owners::Entity>(AdminModelOptions {
        related_counts: vec![tasks(), tasks()],
        ..AdminModelOptions::default()
    })
    .expect_err("refused");
    assert_eq!(
        twice.to_string(),
        "AdminModel `related_counts` names RcTask.owner_id twice"
    );
    let no_fk =
        AdminRelatedCount::new::<admin_support::rc_tasks::Entity>("title").expect_err("refused");
    assert_eq!(
        no_fk.to_string(),
        "RelatedCount column RcTask.title has no ForeignKey"
    );
}

#[test]
fn duplicate_without_create_is_refused() {
    let error = AdminModel::new::<admin_support::dp_items::Entity>(AdminModelOptions {
        can_duplicate: true,
        can_create: false,
        ..AdminModelOptions::default()
    })
    .expect_err("refused");
    assert_eq!(
        error.to_string(),
        "AdminModel for DpItem: `can_duplicate` opens the column create form, so it needs can_create=True and no create_handler."
    );
}

#[test]
fn choices_on_an_unknown_column_or_empty_are_refused() {
    let unknown = AdminModel::new::<admin_support::ch_tickets::Entity>(AdminModelOptions {
        choices: vec![("nope".to_owned(), vec![("a".to_owned(), "a".to_owned())])],
        ..AdminModelOptions::default()
    })
    .expect_err("refused");
    assert_eq!(
        unknown.to_string(),
        "AdminModel `choices` names 'nope', which is not a column of ChTicket"
    );
    let empty = AdminModel::new::<admin_support::ch_tickets::Entity>(AdminModelOptions {
        choices: vec![("status".to_owned(), Vec::new())],
        ..AdminModelOptions::default()
    })
    .expect_err("refused");
    assert_eq!(
        empty.to_string(),
        "AdminModel `choices` entries need at least one value"
    );
}

#[test]
fn a_duplicate_action_name_is_refused() {
    let action = || AdminAction::new("ship", "Ship", |_ctx| async move { Ok(None) });
    let error = AdminModel::new::<admin_support::act_orders::Entity>(AdminModelOptions {
        actions: vec![action(), action()],
        ..AdminModelOptions::default()
    })
    .expect_err("duplicate");
    assert_eq!(
        error.to_string(),
        "Duplicate admin action name 'ship' on ActOrder"
    );
}

#[test]
fn an_unknown_display_timezone_is_refused() {
    let error = AdminModel::new::<admin_support::tz_events::Entity>(AdminModelOptions {
        display_timezone: Some("Mars/Olympus".to_owned()),
        ..AdminModelOptions::default()
    })
    .expect_err("unknown zone");
    assert_eq!(
        error.to_string(),
        "AdminModel `display_timezone` 'Mars/Olympus' is not a zone this host's tz database knows"
    );
    let error = AdminSite::new(
        "Shop",
        AdminSiteOptions {
            display_timezone: Some("Mars/Olympus".to_owned()),
            ..AdminSiteOptions::default()
        },
    )
    .expect_err("unknown zone");
    assert_eq!(
        error.to_string(),
        "AdminSite `display_timezone` 'Mars/Olympus' is not a zone this host's tz database knows"
    );
}

#[test]
fn an_inline_on_a_missing_column_is_refused() {
    let error = AdminInline::new::<inline_tasks::Entity>("author_id").expect_err("refused");
    assert_eq!(
        error.to_string(),
        "Inline `fk_field` names a column InlineTask does not have: author_id"
    );
}

#[test]
fn exclude_fields_clashing_with_autocomplete_fields_is_refused() {
    let error = AdminModel::new::<fk_work_items::Entity>(AdminModelOptions {
        exclude_fields: strings(&["customer_id"]),
        autocomplete_fields: strings(&["customer_id"]),
        ..AdminModelOptions::default()
    })
    .expect_err("clash must be refused");
    assert_eq!(
        error.to_string(),
        "AdminModel `exclude_fields` hides customer_id, which `autocomplete_fields` on FkWorkItem also names. Drop it from one of the two."
    );
}

#[tokio::test]
async fn python_exports_a_decimal_as_text_and_neutralizes_semicolons() {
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
    assert!(csv.contains("\r\nFee;'=1+1,12.50,"), "{csv}");
    assert!(csv.contains("\r\nRefund,-7.25,"), "{csv}");
    assert!(body("export_prices_json").contains(r#""amount": "12.50""#));
}

#[tokio::test]
async fn impersonate_on_an_unknown_slug_or_a_bad_template_is_refused() {
    let manager = AsyncDatabaseManager::new("sqlite::memory:", DatabaseOptions::default());
    manager.connect().await.expect("connects");
    let mut options = AdminRouterOptions::new(
        manager.connection().expect("connected"),
        UserModelAuthBackend::<User>::new("Contract"),
        fixtures()["secret_key"].as_str().expect("secret"),
    );
    options.impersonate = impersonate_handlers();
    let site: AdminSite =
        AdminSite::new("Admin", site_options(&json!({"locale": "en"}))).expect("site");
    let error = make_admin_router(site, options).expect_err("refused");
    assert_eq!(
        error.to_string(),
        "make_admin_router `impersonate` names admins the site does not have: im_customers"
    );
    let jwt = Arc::new(JwtUtils::new(
        fixtures()["secret_key"].as_str().expect("secret"),
        JwtOptions::default(),
    ));
    let missing = make_jwt_impersonation_handler::<User>(
        Arc::clone(&jwt),
        "https://app.example.com/enter",
        ADMIN_IMPERSONATION_TTL,
    )
    .err()
    .expect("refused");
    assert_eq!(
        missing.to_string(),
        "make_jwt_impersonation_handler `redirect_url` must contain {token} where the token goes"
    );
    let ttl = make_jwt_impersonation_handler::<User>(
        jwt,
        "https://app.example.com/enter#token={token}",
        chrono::TimeDelta::zero(),
    )
    .err()
    .expect("refused");
    assert_eq!(
        ttl.to_string(),
        "make_jwt_impersonation_handler `ttl` must be positive"
    );
    assert_eq!(ADMIN_IMPERSONATION_TTL, chrono::TimeDelta::minutes(15));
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
async fn not_uuid_identity_answers_404_as_in_python() {
    let fixture: Value = fixtures();
    let step: &Value = fixture["scenarios"][0]["steps"]
        .as_array()
        .expect("steps")
        .iter()
        .find(|step| step["name"] == NOT_UUID_STEP)
        .expect("recorded");
    assert_eq!(step["status"], 404);
    assert_eq!(step["body"], r#"{"detail":"record not found"}"#);
}
