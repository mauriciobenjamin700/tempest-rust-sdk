//! Contract tests: `make_auth_router` over `UserAuthService` answers the
//! account flow as the Python SDK does.
//!
//! `tests/fixtures/auth_flows.json` is recorded by
//! `scripts/python_auth_flows_fixtures.py` from a real FastAPI app with
//! `make_auth_router` on SQLite in memory. Each scenario is rebuilt here
//! with the same settings, the same pinned clock, ids and tokens, and the
//! same requests; every step compares the status, the `Set-Cookie` and
//! `Retry-After` headers, the raw body and the e-mails sent (recipient,
//! subject, plain body and rendered HTML), and each scenario ends comparing
//! the rows of the three account tables.
#![cfg(all(
    feature = "auth",
    feature = "api",
    feature = "sqlite",
    feature = "settings",
    feature = "email"
))]

use std::collections::HashSet;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::extract::Request;
use axum::http::Method;
use axum::response::Response;
use chrono::{DateTime, Utc};
use sea_orm::{ConnectionTrait, DatabaseConnection, DbBackend, EntityTrait, QueryOrder, Schema};
use serde_json::{Map, Value, json};
use tempest_rust_sdk::api::{ExceptionHandlerOptions, register_exception_handlers};
use tempest_rust_sdk::auth::PasswordUtils;
use tempest_rust_sdk::auth::hash_opaque_token;
use tempest_rust_sdk::auth::router::{AuthRouterOptions, LoginThrottleOption, make_auth_router};
use tempest_rust_sdk::auth::service::{
    AuthMailer, UserAuthService, UserAuthServiceOptions, user_email,
};
use tempest_rust_sdk::core::BoxFuture;
use tempest_rust_sdk::db::{
    AsyncDatabaseManager, DatabaseOptions, user_refresh_token_model, user_token_model,
};
use tempest_rust_sdk::email::EmailTemplates;
use tempest_rust_sdk::exceptions::{AppError, EmailDeliveryException};
use tempest_rust_sdk::settings::{AuthSettings, BaseAppSettings, JwtSettings, SettingsSources};
use tempest_rust_sdk::throttle::{
    AttemptThrottle, AttemptThrottleOptions, InMemoryThrottleBackend,
};
use tower::ServiceExt;

const FIXTURES: &str = include_str!("fixtures/auth_flows.json");

mod contract_user {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "ContractUser", user)]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "users")]
    pub struct Model {
        pub name: Option<String>,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

type User = contract_user::Entity;

/// Records every send and renders with the bundled templates.
struct FakeMailer {
    enabled: bool,
    sent: Arc<Mutex<Vec<Value>>>,
    templates: EmailTemplates,
}

impl AuthMailer for FakeMailer {
    fn enabled(&self) -> bool {
        self.enabled
    }

    fn send<'a>(
        &'a self,
        to: &'a str,
        subject: &'a str,
        body: &'a str,
        html: &'a str,
    ) -> BoxFuture<'a, Result<(), AppError>> {
        Box::pin(async move {
            if to == "unreachable@example.com" {
                return Err(EmailDeliveryException.into());
            }
            self.sent
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(json!({"to": to, "subject": subject, "body": body, "html": html}));
            Ok(())
        })
    }

    fn render_template(
        &self,
        template_name: &str,
        context: &Value,
        locale: Option<&str>,
    ) -> Result<String, AppError> {
        self.templates
            .render(template_name, context, locale)
            .map_err(|_| AppError::default())
    }
}

fn env_value(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}

fn settings_sources(values: &Map<String, Value>) -> SettingsSources {
    SettingsSources::new().with_envs(
        values
            .iter()
            .map(|(key, value)| (key.clone(), env_value(value)))
            .collect::<Vec<(String, String)>>(),
    )
}

fn canonical_datetime(value: Option<DateTime<Utc>>) -> Value {
    value.map_or(Value::Null, |instant| {
        Value::from(instant.naive_utc().format("%Y-%m-%dT%H:%M:%S").to_string())
    })
}

fn bcrypt_marker(hash: &str) -> Value {
    if hash.starts_with("$2") {
        Value::from("<bcrypt>")
    } else {
        Value::from(hash)
    }
}

fn canonical_body(text: &str) -> String {
    let mut text: String = text.to_owned();
    for field in ["created_at", "updated_at"] {
        let marker: String = format!("\"{field}\":\"");
        if let Some(start) = text.find(&marker) {
            let value_start: usize = start + marker.len();
            let end: usize = value_start + text[value_start..].find('"').expect("closing quote");
            text.replace_range(value_start..end, "<ts>");
        }
    }
    text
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

async fn database() -> DatabaseConnection {
    let manager: AsyncDatabaseManager =
        AsyncDatabaseManager::new("sqlite::memory:", DatabaseOptions::default());
    manager.connect().await.expect("connects");
    let connection: DatabaseConnection = manager.connection().expect("connected").clone();
    let schema: Schema = Schema::new(DbBackend::Sqlite);
    for statement in [
        schema.create_table_from_entity(User::default()),
        schema.create_table_from_entity(user_token_model::Entity),
        schema.create_table_from_entity(user_refresh_token_model::Entity),
    ] {
        connection.execute(&statement).await.expect("creates");
    }
    connection
}

async fn rows(db: &DatabaseConnection) -> Value {
    let users: Vec<Value> = User::find()
        .order_by_asc(contract_user::Column::Id)
        .all(db)
        .await
        .expect("users")
        .into_iter()
        .map(|user| {
            json!({
                "id": user.id.to_string(),
                "email": user.email,
                "name": user.name,
                "is_active": user.is_active,
                "is_admin": user.is_admin,
                "hashed_password": bcrypt_marker(&user.hashed_password),
                "last_login_at": canonical_datetime(user.last_login_at),
                "email_verified_at": canonical_datetime(user.email_verified_at),
                "created_at": "<ts>",
                "updated_at": "<ts>",
            })
        })
        .collect();
    let tokens: Vec<Value> = user_token_model::Entity::find()
        .order_by_asc(user_token_model::Column::Id)
        .all(db)
        .await
        .expect("tokens")
        .into_iter()
        .map(|token| {
            json!({
                "id": token.id.to_string(),
                "user_id": token.user_id.to_string(),
                "token_hash": token.token_hash,
                "purpose": token.purpose,
                "expires_at": canonical_datetime(Some(token.expires_at)),
                "used_at": canonical_datetime(token.used_at),
                "payload": token.payload,
                "created_at": "<ts>",
                "updated_at": "<ts>",
            })
        })
        .collect();
    let refresh: Vec<Value> = user_refresh_token_model::Entity::find()
        .order_by_asc(user_refresh_token_model::Column::Id)
        .all(db)
        .await
        .expect("refresh tokens")
        .into_iter()
        .map(|token| {
            json!({
                "id": token.id.to_string(),
                "user_id": token.user_id.to_string(),
                "token_hash": token.token_hash,
                "family_id": token.family_id.to_string(),
                "expires_at": canonical_datetime(Some(token.expires_at)),
                "used_at": canonical_datetime(token.used_at),
                "revoked_at": canonical_datetime(token.revoked_at),
                "amr": token.amr,
                "created_at": "<ts>",
                "updated_at": "<ts>",
            })
        })
        .collect();
    json!({"users": users, "user_tokens": tokens, "user_refresh_tokens": refresh})
}

struct Scenario {
    app: Router,
    db: DatabaseConnection,
    sent: Arc<Mutex<Vec<Value>>>,
    blocked: Arc<Mutex<HashSet<String>>>,
}

async fn build(scenario: &Value, root: &Value) -> Scenario {
    let fixed_now: DateTime<Utc> =
        DateTime::parse_from_rfc3339(root["fixed_now"].as_str().expect("now"))
            .expect("rfc3339")
            .with_timezone(&Utc);
    let auth_settings: AuthSettings = AuthSettings::load_from(settings_sources(
        scenario["settings"].as_object().expect("settings"),
    ))
    .expect("auth settings");
    let jwt_settings: JwtSettings =
        JwtSettings::load_from(settings_sources(root["jwt"].as_object().expect("jwt")))
            .expect("jwt settings");
    let sent: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let mailer: Option<Arc<dyn AuthMailer>> = match scenario["mailer"].as_str() {
        Some("fake" | "disabled") => Some(Arc::new(FakeMailer {
            enabled: scenario["mailer"] == "fake",
            sent: Arc::clone(&sent),
            templates: EmailTemplates::new(None),
        })),
        _ => None,
    };
    let ids: Arc<AtomicU64> = Arc::new(AtomicU64::new(0));
    let tokens: Arc<AtomicU64> = Arc::new(AtomicU64::new(0));
    let blocked: Arc<Mutex<HashSet<String>>> = Arc::new(Mutex::new(HashSet::new()));
    let refused: Arc<Mutex<HashSet<String>>> = Arc::clone(&blocked);
    let db: DatabaseConnection = database().await;
    let service: UserAuthService<User> = UserAuthService::new(
        auth_settings,
        jwt_settings,
        UserAuthServiceOptions {
            email: mailer,
            passwords: PasswordUtils::new(4, true),
            db: Some(db.clone()),
            refresh_tokens: scenario["refresh_tokens"] == true,
            refuses_email_link: Some(Arc::new(move |user: &contract_user::Model| {
                refused
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .contains(&user_email::<User>(user))
            })),
            environment: scenario["environment"].as_str().map(str::to_owned),
            clock: Arc::new(move || fixed_now),
            uuid_factory: Arc::new(move || {
                uuid::Uuid::from_u128(u128::from(ids.fetch_add(1, Ordering::SeqCst) + 1))
            }),
            token_factory: Arc::new(move |_nbytes: usize| {
                let plain: String = format!("token-{}", tokens.fetch_add(1, Ordering::SeqCst) + 1);
                let digest: String = hash_opaque_token(&plain);
                (plain, digest)
            }),
            ..UserAuthServiceOptions::default()
        },
    )
    .expect("service");
    let throttle = |max_attempts: i64, window_seconds: u64| {
        Arc::new(
            AttemptThrottle::new(
                Arc::new(InMemoryThrottleBackend::with_clock(Arc::new(|| 1000.0))),
                max_attempts,
                window_seconds,
                AttemptThrottleOptions::default(),
            )
            .expect("throttle"),
        )
    };
    let router: Router = make_auth_router(
        service,
        db.clone(),
        AuthRouterOptions {
            login_throttle: LoginThrottleOption::Custom(throttle(5, 900)),
            signup_throttle: scenario["signup_throttle"]
                .as_i64()
                .map(|max_attempts| throttle(max_attempts, 60)),
            ..AuthRouterOptions::default()
        },
    );
    Scenario {
        app: register_exception_handlers(router, ExceptionHandlerOptions::default()),
        db,
        sent,
        blocked,
    }
}

async fn send(app: &Router, request: &Value) -> Response {
    let method: Method = request["method"]
        .as_str()
        .expect("method")
        .parse()
        .expect("method");
    let mut builder = Request::builder()
        .method(method)
        .uri(request["path"].as_str().expect("path"));
    if let Some(bearer) = request.get("bearer").and_then(Value::as_str) {
        builder = builder.header("authorization", format!("Bearer {bearer}"));
    }
    if let Some(cookie) = request.get("cookie").and_then(Value::as_str) {
        builder = builder.header("cookie", cookie);
    }
    let body: Body = match request.get("json") {
        Some(json) => {
            builder = builder.header("content-type", "application/json");
            Body::from(serde_json::to_vec(json).expect("json"))
        }
        None => Body::empty(),
    };
    app.clone()
        .oneshot(builder.body(body).expect("request"))
        .await
        .expect("infallible")
}

async fn emails_after(sent: &Arc<Mutex<Vec<Value>>>, before: usize, expected: usize) -> Vec<Value> {
    for _ in 0..200 {
        if sent.lock().unwrap_or_else(PoisonError::into_inner).len() >= before + expected {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    sent.lock().unwrap_or_else(PoisonError::into_inner)[before..].to_vec()
}

#[tokio::test]
async fn every_scenario_answers_as_python() {
    let root: Value = serde_json::from_str(FIXTURES).expect("fixture is valid JSON");
    let mut failures: Vec<String> = Vec::new();
    for scenario in root["scenarios"].as_array().expect("scenarios") {
        let name: &str = scenario["name"].as_str().expect("name");
        let built: Scenario = build(scenario, &root).await;
        for (index, step) in scenario["steps"]
            .as_array()
            .expect("steps")
            .iter()
            .enumerate()
        {
            for email in step["block"].as_array().expect("block") {
                built
                    .blocked
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .insert(email.as_str().expect("email").to_owned());
            }
            let before: usize = built
                .sent
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .len();
            let response: Response = send(&built.app, &step["request"]).await;
            let status: u16 = response.status().as_u16();
            let set_cookie: Vec<Value> = response
                .headers()
                .get_all("set-cookie")
                .iter()
                .map(|value| Value::from(canonical_cookie(value.to_str().expect("ascii"))))
                .collect();
            let retry_after: Value = response
                .headers()
                .get("retry-after")
                .map_or(Value::Null, |value| {
                    Value::from(value.to_str().expect("ascii"))
                });
            let bytes = to_bytes(response.into_body(), usize::MAX)
                .await
                .expect("body");
            let body: String = canonical_body(std::str::from_utf8(&bytes).expect("utf-8"));
            let expected_emails: &Vec<Value> = step["emails"].as_array().expect("emails");
            let emails: Vec<Value> = emails_after(&built.sent, before, expected_emails.len()).await;
            let label: String = format!(
                "{name} #{index} {} {}",
                step["request"]["method"], step["request"]["path"]
            );
            if status != step["status"] {
                failures.push(format!("{label}: status {status} != {}", step["status"]));
            }
            if body != step["body"].as_str().expect("body") {
                failures.push(format!(
                    "{label}: body\n  rust:   {body}\n  python: {}",
                    step["body"]
                ));
            }
            if Value::from(set_cookie.clone()) != step["set_cookie"] {
                failures.push(format!(
                    "{label}: set-cookie\n  rust:   {set_cookie:?}\n  python: {}",
                    step["set_cookie"]
                ));
            }
            if retry_after != step["retry_after"] {
                failures.push(format!(
                    "{label}: retry-after {retry_after} != {}",
                    step["retry_after"]
                ));
            }
            if &emails != expected_emails {
                failures.push(format!(
                    "{label}: emails\n  rust:   {}\n  python: {}",
                    Value::from(emails),
                    Value::from(expected_emails.clone())
                ));
            }
        }
        let actual: Value = rows(&built.db).await;
        if actual != scenario["rows"] {
            failures.push(format!(
                "{name}: rows\n  rust:   {actual}\n  python: {}",
                scenario["rows"]
            ));
        }
    }
    assert!(
        failures.is_empty(),
        "{} mismatches:\n{}",
        failures.len(),
        failures.join("\n")
    );
}

/// Deviation (D11): Python's router loader runs `UUID(sub)` on a validly
/// signed token and answers `500` for a subject that is not a UUID; the
/// Rust loader declines it, as `current_user_dependency` does: `401`.
#[tokio::test]
async fn a_subject_that_is_not_a_uuid_is_declined() {
    let root: Value = serde_json::from_str(FIXTURES).expect("fixture is valid JSON");
    let scenario: &Value = &root["scenarios"][1];
    let built: Scenario = build(scenario, &root).await;
    let jwt_settings: JwtSettings =
        JwtSettings::load_from(settings_sources(root["jwt"].as_object().expect("jwt")))
            .expect("jwt settings");
    let tokens = tempest_rust_sdk::auth::JwtUtils::new(
        jwt_settings.jwt_secret.get_secret_value(),
        jwt_settings.jwt_options().expect("hmac"),
    );
    let mut claims: Map<String, Value> = Map::new();
    claims.insert("sub".to_owned(), Value::from("not-a-uuid"));
    claims.insert("typ".to_owned(), Value::from("access"));
    let token: String = tokens.encode(&claims, None);
    let response: Response = send(
        &built.app,
        &json!({"method": "GET", "path": "/auth/me", "bearer": token}),
    )
    .await;
    assert_eq!(response.status().as_u16(), 401);
}

/// Deviation (D11): a `null` in `signup(fields)` leaves the column to its
/// database default; Python's `setattr(user, key, None)` writes `NULL`.
/// Without a server default both end as `NULL`, and neither refuses it.
#[tokio::test]
async fn a_null_signup_field_is_accepted() {
    use tempest_rust_sdk::auth::service::AuthSession;

    let root: Value = serde_json::from_str(FIXTURES).expect("fixture is valid JSON");
    let db: DatabaseConnection = database().await;
    let service: UserAuthService<User> = UserAuthService::new(
        AuthSettings::load_from(SettingsSources::new()).expect("auth settings"),
        JwtSettings::load_from(settings_sources(root["jwt"].as_object().expect("jwt")))
            .expect("jwt settings"),
        UserAuthServiceOptions {
            passwords: PasswordUtils::new(4, true),
            ..UserAuthServiceOptions::default()
        },
    )
    .expect("service");
    let mut session: AuthSession = AuthSession::new(db.clone());
    let fields: Map<String, Value> = json!({"name": null}).as_object().expect("object").clone();
    let user: contract_user::Model = service
        .admin_create_user(
            &mut session,
            "Zoe@Example.com",
            "Str0ng-pass!",
            None,
            &fields,
            false,
        )
        .await
        .expect("created");
    session.commit().await.expect("commits");
    assert_eq!(user.email, "zoe@example.com");
    assert_eq!(user.name, None);
    assert!(user.is_active);
}
