//! Contract tests: the app-error router, service and alert answer what the
//! Python SDK answers.
//!
//! `tests/fixtures/app_errors.json` is recorded by
//! `scripts/python_app_errors_fixtures.py`: every request to
//! `make_app_error_router` on SQLite, in order, with its status and raw
//! body, then `truncate`, `app_error_alert` and the table's columns.
//! Generated ids become `<id:N>` and timestamps `<ts:SHAPE>` on both sides,
//! so the bodies are compared byte for byte.
#![cfg(all(feature = "sqlite", feature = "api"))]

use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;
use std::sync::Mutex;

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use fancy_regex::{Captures, Regex};
use sea_orm::sea_query::SqliteQueryBuilder;
use sea_orm::{
    ActiveModelTrait, ColumnTrait, ConnectionTrait, DatabaseConnection, DbBackend, IdenStatic,
    Iterable, Schema, Set,
};
use serde_json::Value;
use tempest_rust_sdk::ForbiddenException;
use tempest_rust_sdk::alerts::{
    AlertChannel, AlertNotifier, AlertNotifierOptions, AlertSchema, AppErrorAlertOptions,
    admin_recipients, app_error_alert, static_recipients,
};
use tempest_rust_sdk::api::{
    ExceptionHandlerOptions, register_exception_handlers, route_dependency,
};
use tempest_rust_sdk::app_errors::{
    AppErrorReportSchema, AppErrorResponseSchema, AppErrorRouterOptions, AppErrorService,
    AppErrorServiceOptions, AppErrorSeverityEnum, AppPlatformEnum, app_error_created_at_index,
    make_app_error_router, truncate,
};
use tempest_rust_sdk::core::{BoxError, BoxFuture};
use tempest_rust_sdk::db::{AsyncDatabaseManager, BaseRepository, DatabaseOptions};
use tower::ServiceExt;
use uuid::Uuid;

mod app_error {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "AppErrorModel", app_error)]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "ae_app_errors")]
    pub struct Model {}

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

mod user {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "UserModel", user)]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "ae_users")]
    pub struct Model {}

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

const FIXTURES: &str = include_str!("fixtures/app_errors.json");

/// The `ctx.error` of a body that is not JSON comes from `serde_json`, not
/// from Python's `json` module (D11); position, type and shape are the same.
const SERDE_REASON: &str = "expected ident";
const PYTHON_REASON: &str = "Expecting value";

const ANA: &str = "00000000-0000-4000-8000-0000000000a1";
const BIA: &str = "00000000-0000-4000-8000-0000000000b2";
const PREFIX: &str = "/api/app-errors";

fn fixtures() -> Value {
    serde_json::from_str(FIXTURES).expect("fixture is valid JSON")
}

/// The Python marker: generated ids numbered by first appearance,
/// timestamps reduced to their shape.
struct Marker {
    ids: HashMap<String, String>,
    uuid: Regex,
    timestamp: Regex,
    digit: Regex,
}

impl Marker {
    fn new() -> Self {
        Self {
            ids: HashMap::new(),
            uuid: Regex::new(r"[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}")
                .expect("regex"),
            timestamp: Regex::new(
                r"\d{4}-\d{2}-\d{2}[T ]\d{2}:\d{2}:\d{2}(?:\.\d+)?(?:Z|[+-]\d{2}:\d{2})?",
            )
            .expect("regex"),
            digit: Regex::new(r"\d").expect("regex"),
        }
    }

    fn mark(&mut self, text: &str) -> String {
        let known: [&str; 2] = [ANA, BIA];
        let ids: &mut HashMap<String, String> = &mut self.ids;
        let marked: String = self
            .uuid
            .replace_all(text, |captures: &Captures<'_, str>| {
                let value: &str = &captures[0];
                if known.contains(&value) {
                    return value.to_owned();
                }
                let next: String = format!("<id:{}>", ids.len() + 1);
                ids.entry(value.to_owned()).or_insert(next).clone()
            })
            .into_owned();
        let digit: &Regex = &self.digit;
        self.timestamp
            .replace_all(&marked, |captures: &Captures<'_, str>| {
                format!("<ts:{}>", digit.replace_all(&captures[0], "9"))
            })
            .into_owned()
    }
}

async fn database() -> (AsyncDatabaseManager, DatabaseConnection) {
    let manager =
        AsyncDatabaseManager::new("sqlite+aiosqlite:///:memory:", DatabaseOptions::default());
    manager.connect().await.expect("connects");
    let connection: DatabaseConnection = manager.connection().expect("connected");
    let schema = Schema::new(DbBackend::Sqlite);
    connection
        .execute(&schema.create_table_from_entity(app_error::Entity))
        .await
        .expect("app errors");
    connection
        .execute(&schema.create_table_from_entity(user::Entity))
        .await
        .expect("users");
    (manager, connection)
}

type Service = AppErrorService<'static, app_error::Entity>;

fn app(connection: &DatabaseConnection, gated: bool) -> Router {
    let connection: DatabaseConnection = connection.clone();
    let routes: Router = make_app_error_router::<app_error::Entity, ()>(
        Arc::new(move || AppErrorService::new(BaseRepository::owned(connection.clone()))),
        Some(Arc::new(|parts| {
            let user: Option<Uuid> = parts
                .headers
                .get("x-user")
                .and_then(|value| value.to_str().ok()?.parse().ok());
            Box::pin(async move { Ok(user) })
        })),
        gated.then(|| {
            route_dependency(|parts| {
                let admin: bool = parts
                    .headers
                    .get("x-admin")
                    .is_some_and(|value| value == "yes");
                async move {
                    if admin {
                        Ok(())
                    } else {
                        Err(ForbiddenException::default().into())
                    }
                }
            })
        }),
        &AppErrorRouterOptions::default(),
    );
    register_exception_handlers(routes, ExceptionHandlerOptions::default())
}

fn request(step: &Value) -> Request<Body> {
    let uri: String = format!("{PREFIX}{}", step["query"].as_str().unwrap_or_default());
    let mut builder = Request::builder()
        .method(step["method"].as_str().expect("method"))
        .uri(uri);
    if let Some(headers) = step["headers"].as_object() {
        for (name, value) in headers {
            builder = builder.header(name.as_str(), value.as_str().expect("header"));
        }
    }
    if let Some(user) = step["user"].as_str() {
        builder = builder.header("x-user", user);
    }
    let body: Body = if let Some(json) = step.get("json") {
        builder = builder.header("content-type", "application/json");
        Body::from(json.to_string())
    } else if let Some(raw) = step["raw"].as_str() {
        builder = builder.header("content-type", "application/json");
        Body::from(raw.to_owned())
    } else {
        Body::empty()
    };
    builder.body(body).expect("request")
}

async fn replay(app: &Router, steps: &[Value], marker: &mut Marker) {
    for step in steps {
        let response = app
            .clone()
            .oneshot(request(step))
            .await
            .expect("infallible");
        let status: StatusCode = response.status();
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("body");
        let mut body: String = marker.mark(std::str::from_utf8(&bytes).expect("utf-8"));
        if step.get("raw").is_some() {
            body = body.replace(SERDE_REASON, PYTHON_REASON);
        }
        let expected: u64 = step["status"].as_u64().expect("status");
        assert_eq!(u64::from(status.as_u16()), expected, "{step}");
        assert_eq!(body, step["body"].as_str().expect("body"), "{step}");
    }
}

#[tokio::test]
async fn the_router_answers_as_python() {
    let (_manager, connection) = database().await;
    let recorded: Value = fixtures();
    let mut marker: Marker = Marker::new();
    replay(
        &app(&connection, true),
        recorded["requests"].as_array().expect("requests"),
        &mut marker,
    )
    .await;
    replay(
        &app(&connection, false),
        recorded["ungated"].as_array().expect("ungated"),
        &mut marker,
    )
    .await;
}

#[test]
fn truncate_cuts_as_python() {
    for case in fixtures()["truncate"].as_array().expect("cases") {
        let limit: usize = usize::try_from(case["limit"].as_u64().expect("limit")).expect("fits");
        assert_eq!(
            truncate(case["value"].as_str(), limit).as_deref(),
            case["result"].as_str(),
            "{case}"
        );
    }
}

#[test]
fn the_alert_is_the_python_alert() {
    for case in fixtures()["alerts"].as_array().expect("cases") {
        let report: AppErrorResponseSchema =
            serde_json::from_value(case["report"].clone()).expect("report");
        let alert: AlertSchema = app_error_alert(&report, &AppErrorAlertOptions::default());
        let mut ours: Value = serde_json::to_value(&alert).expect("json");
        ours.as_object_mut().expect("object").remove("occurred_at");
        assert_eq!(ours, case["alert"], "{}", case["report"]);
    }
}

#[test]
fn the_table_has_the_python_columns_and_indexes() {
    let recorded: Value = fixtures();
    let mut expected: Vec<(String, bool)> = recorded["columns"]
        .as_array()
        .expect("columns")
        .iter()
        .map(|column| {
            (
                column["name"].as_str().expect("name").to_owned(),
                column["nullable"].as_bool().expect("nullable"),
            )
        })
        .collect();
    expected.sort();
    let mut ours: Vec<(String, bool)> = app_error::Column::iter()
        .map(|column| (column.as_str().to_owned(), column.def().is_null()))
        .collect();
    ours.sort();
    assert_eq!(ours, expected);
    let indexed: BTreeSet<String> = recorded["indexes"]
        .as_array()
        .expect("indexes")
        .iter()
        .map(|index| {
            index
                .as_str()
                .expect("index")
                .rsplit(':')
                .next()
                .expect("column")
                .to_owned()
        })
        .collect();
    let mut ours: BTreeSet<String> = Schema::new(DbBackend::Sqlite)
        .create_index_from_entity(app_error::Entity)
        .iter()
        .flat_map(|index| {
            index
                .get_index_spec()
                .get_column_names()
                .into_iter()
                .collect::<Vec<String>>()
        })
        .collect();
    ours.insert("created_at".to_owned());
    assert_eq!(ours, indexed);
    assert!(
        recorded["indexes"]
            .as_array()
            .expect("indexes")
            .contains(&Value::from("ix_ae_app_errors_created_at:created_at"))
    );
    assert_eq!(
        app_error_created_at_index::<app_error::Entity>().to_string(SqliteQueryBuilder),
        r#"CREATE INDEX "ix_ae_app_errors_created_at" ON "ae_app_errors" ("created_at")"#
    );
}

/// Records every alert it is asked to deliver.
#[derive(Default)]
struct Recorder(Mutex<Vec<(AlertSchema, Vec<String>)>>);

impl AlertChannel for Recorder {
    fn send<'a>(
        &'a self,
        alert: &'a AlertSchema,
        recipients: &'a [String],
    ) -> BoxFuture<'a, Result<(), BoxError>> {
        self.0
            .lock()
            .expect("lock")
            .push((alert.clone(), recipients.to_vec()));
        Box::pin(async { Ok(()) })
    }
}

fn report(code: &str, severity: AppErrorSeverityEnum) -> AppErrorReportSchema {
    AppErrorReportSchema {
        platform: AppPlatformEnum::Ios,
        os_version: None,
        app_version: Some("2.0".to_owned()),
        device_model: None,
        device_id: Some("dev-9".to_owned()),
        code: code.to_owned(),
        message: "boom".to_owned(),
        severity,
    }
}

#[tokio::test]
async fn only_reports_at_the_threshold_alert_and_never_with_the_user() {
    let (_manager, connection) = database().await;
    let channel: Arc<Recorder> = Arc::new(Recorder::default());
    let notifier: AlertNotifier = AlertNotifier::new(
        channel.clone(),
        static_recipients(&["ops@example.com"]),
        AlertNotifierOptions::default(),
    )
    .expect("notifier");
    let service: Service = AppErrorService::with_options(
        BaseRepository::owned(connection.clone()),
        AppErrorServiceOptions {
            notifier: Some(notifier.clone()),
            alert_min_severity: AppErrorSeverityEnum::Error,
        },
    );
    let ana: Uuid = ANA.parse().expect("uuid");
    service
        .report_error(report("QUIET", AppErrorSeverityEnum::Warning), Some(ana))
        .await
        .expect("stored");
    let loud: AppErrorResponseSchema = service
        .report_error(report("LOUD", AppErrorSeverityEnum::Fatal), Some(ana))
        .await
        .expect("stored");
    notifier.drain().await;
    let sent = channel.0.lock().expect("lock").clone();
    assert_eq!(sent.len(), 1);
    let (alert, recipients) = &sent[0];
    assert_eq!(recipients, &vec!["ops@example.com".to_owned()]);
    assert_eq!(alert.title, "App fatal on ios 2.0: LOUD");
    assert_eq!(alert.details["report_id"], loud.id.to_string());
    let text: String = serde_json::to_string(alert).expect("json");
    assert!(!text.contains(ANA) && !text.contains("dev-9"), "{text}");
}

#[tokio::test]
async fn admin_recipients_are_the_active_admins_then_the_extra_ones() {
    let (_manager, connection) = database().await;
    for (email, is_admin, is_active) in [
        ("zoe@example.com", true, true),
        ("ana@example.com", true, true),
        ("off@example.com", true, false),
        ("user@example.com", false, true),
    ] {
        user::ActiveModel {
            id: Set(Uuid::new_v4()),
            email: Set(email.to_owned()),
            hashed_password: Set("x".to_owned()),
            is_admin: Set(is_admin),
            is_active: Set(is_active),
            ..Default::default()
        }
        .insert(&connection)
        .await
        .expect("user");
    }
    let provider = admin_recipients::<user::Entity, &str>(
        connection.clone(),
        &[" oncall@example.com ", "ana@example.com", ""],
    );
    assert_eq!(
        provider().await.expect("recipients"),
        vec![
            "ana@example.com".to_owned(),
            "zoe@example.com".to_owned(),
            "oncall@example.com".to_owned(),
        ]
    );
}
