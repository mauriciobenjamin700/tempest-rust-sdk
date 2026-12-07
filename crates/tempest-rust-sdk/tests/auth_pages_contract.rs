//! Contract tests: the server-side auth pages (`make_auth_pages_router`)
//! and the `AUTH_BACKEND_LINKS` pages of `make_auth_router` answer as the
//! Python SDK does, the HTML byte for byte.
//!
//! `tests/fixtures/auth_pages.json` is recorded by
//! `scripts/python_auth_pages_fixtures.py` from a real FastAPI app with
//! both routers on SQLite in memory. Every request is recorded already
//! resolved (tokens, the second-factor JWT, the TOTP code, the encoded form
//! body), so it is replayed here as is, on the same pinned clock, ids,
//! tokens, TOTP secrets, form CSRF tokens (`csrf-<nnnn>`) and session ids
//! (`session-<nnnn>`). Each step compares the status, `Location`,
//! `Retry-After`, `Set-Cookie` and the raw body; each scenario ends
//! comparing the e-mails sent and the user and token rows.
#![cfg(all(
    feature = "sessions",
    feature = "email",
    feature = "sqlite",
    feature = "mfa"
))]

use std::collections::HashSet;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::extract::Request;
use axum::http::{HeaderMap, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use chrono::{DateTime, TimeDelta, Utc};
use sea_orm::{ConnectionTrait, DatabaseConnection, DbBackend, EntityTrait, QueryOrder, Schema};
use serde_json::{Map, Value, json};
use tempest_rust_sdk::api::{ExceptionHandlerOptions, register_exception_handlers};
use tempest_rust_sdk::auth::pages::{AuthPagesOptions, make_auth_pages_router};
use tempest_rust_sdk::auth::router::{AuthRouterOptions, LoginThrottleOption, make_auth_router};
use tempest_rust_sdk::auth::service::{
    AuthMailer, UserAuthService, UserAuthServiceOptions, user_email,
};
use tempest_rust_sdk::auth::{PasswordUtils, hash_opaque_token};
use tempest_rust_sdk::core::BoxFuture;
use tempest_rust_sdk::db::{
    AsyncDatabaseManager, DatabaseOptions, user_recovery_code_model, user_refresh_token_model,
    user_token_model,
};
use tempest_rust_sdk::email::EmailTemplates;
use tempest_rust_sdk::exceptions::AppError;
use tempest_rust_sdk::sessions::{MemorySessionStore, SessionAuth};
use tempest_rust_sdk::settings::{
    AuthSettings, BaseAppSettings, JwtSettings, SessionSettings, SettingsSources,
};
use tempest_rust_sdk::throttle::{
    AttemptThrottle, AttemptThrottleOptions, InMemoryThrottleBackend,
};
use tower::ServiceExt;
use uuid::Uuid;

const FIXTURES: &str = include_str!("fixtures/auth_pages.json");

mod contract_user {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "MfaContractUser", user, mfa)]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "mfa_users")]
    pub struct Model {
        pub name: Option<String>,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

type User = contract_user::Entity;
type Shared<T> = Arc<Mutex<T>>;

fn lock<T>(shared: &Shared<T>) -> std::sync::MutexGuard<'_, T> {
    shared.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Records every send and renders with the bundled templates.
struct FakeMailer {
    sent: Shared<Vec<Value>>,
    templates: EmailTemplates,
}

impl AuthMailer for FakeMailer {
    fn enabled(&self) -> bool {
        true
    }

    fn send<'a>(
        &'a self,
        to: &'a str,
        subject: &'a str,
        _body: &'a str,
        _html: &'a str,
    ) -> BoxFuture<'a, Result<(), AppError>> {
        Box::pin(async move {
            lock(&self.sent).push(json!({"to": to, "subject": subject}));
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

fn sources(values: &Map<String, Value>) -> SettingsSources {
    SettingsSources::new().with_envs(
        values
            .iter()
            .map(|(key, value)| {
                let text: String = value
                    .as_str()
                    .map_or_else(|| value.to_string(), str::to_owned);
                (key.clone(), text)
            })
            .collect::<Vec<(String, String)>>(),
    )
}

fn canonical_datetime(value: Option<DateTime<Utc>>) -> Value {
    value.map_or(Value::Null, |instant| {
        Value::from(instant.naive_utc().format("%Y-%m-%dT%H:%M:%S").to_string())
    })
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

/// The TOTP enrollment answer without `provisioning_qr`, which Python
/// draws with `segno` and Rust leaves `null` (D21).
fn without_qr(body: &str) -> String {
    let marker: &str = "\"provisioning_qr\":";
    let Some(start) = body.find(marker) else {
        return body.to_owned();
    };
    let value_start: usize = start + marker.len();
    let rest: &str = &body[value_start..];
    let end: usize = if rest.starts_with("null") {
        4
    } else {
        1 + rest[1..].find('"').expect("closing quote") + 1
    };
    let mut stripped: String = body.to_owned();
    stripped.replace_range(value_start..value_start + end, "null");
    stripped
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
        schema.create_table_from_entity(user_recovery_code_model::Entity),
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
                "hashed_password": if user.hashed_password.starts_with("$2") { "<bcrypt>".to_owned() } else { user.hashed_password },
                "last_login_at": canonical_datetime(user.last_login_at),
                "email_verified_at": canonical_datetime(user.email_verified_at),
                "totp_enabled_at": canonical_datetime(user.totp_enabled_at),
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
                "purpose": token.purpose,
                "expires_at": canonical_datetime(Some(token.expires_at)),
                "used_at": canonical_datetime(token.used_at),
                "payload": token.payload,
            })
        })
        .collect();
    json!({"users": users, "user_tokens": tokens})
}

fn throttle(max_attempts: &Value) -> Arc<AttemptThrottle> {
    Arc::new(
        AttemptThrottle::new(
            Arc::new(InMemoryThrottleBackend::with_clock(Arc::new(|| 1000.0))),
            max_attempts.as_i64().expect("max attempts"),
            900,
            AttemptThrottleOptions::default(),
        )
        .expect("throttle"),
    )
}

/// `<prefix>-<nnnn>`, drawn in order.
fn sequence(prefix: &'static str) -> Arc<dyn Fn() -> String + Send + Sync> {
    let count: Arc<AtomicU64> = Arc::new(AtomicU64::new(0));
    Arc::new(move || format!("{prefix}-{:04}", count.fetch_add(1, Ordering::SeqCst) + 1))
}

struct Scenario {
    app: Router,
    now: Shared<DateTime<Utc>>,
    db: DatabaseConnection,
    sent: Shared<Vec<Value>>,
    blocked: Shared<HashSet<String>>,
}

/// `GET /whoami`: the session behind the cookie, as the recorder's route.
async fn whoami(session_auth: SessionAuth, headers: HeaderMap) -> Response {
    let name: String = session_auth.settings().session_cookie_name.clone();
    let cookie: Option<String> = headers
        .get_all("cookie")
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(';'))
        .find_map(|pair| {
            let (key, value) = pair.trim().split_once('=')?;
            (key == name).then(|| value.to_owned())
        });
    let found = match cookie {
        Some(cookie) => session_auth.resolve(&cookie).await.expect("store"),
        None => None,
    };
    match found {
        Some(session) => {
            axum::Json(json!({"user_id": session.user_id.to_string(), "amr": session.amr}))
                .into_response()
        }
        None => (
            StatusCode::UNAUTHORIZED,
            axum::Json(json!({"session": null})),
        )
            .into_response(),
    }
}

fn sessions(scenario: &Value, now: &Shared<DateTime<Utc>>) -> SessionAuth {
    let session_clock: Shared<DateTime<Utc>> = Arc::clone(now);
    let utc: Arc<dyn Fn() -> DateTime<Utc> + Send + Sync> = Arc::new(move || *lock(&session_clock));
    SessionAuth::from_credentials(
        "unused",
        "unused",
        Arc::new(MemorySessionStore::new().with_clock(Arc::clone(&utc))),
        SessionSettings::load_from(
            sources(scenario["session"].as_object().expect("session")).without_env_file(),
        )
        .expect("session settings"),
        None,
    )
    .expect("session auth")
    .with_clock(utc)
    .with_id_generator(sequence("session"))
}

async fn build(scenario: &Value, root: &Value) -> Scenario {
    let fixed_now: DateTime<Utc> =
        DateTime::parse_from_rfc3339(root["fixed_now"].as_str().expect("now"))
            .expect("rfc3339")
            .with_timezone(&Utc);
    let now: Shared<DateTime<Utc>> = Arc::new(Mutex::new(fixed_now));
    let sent: Shared<Vec<Value>> = Arc::new(Mutex::new(Vec::new()));
    let blocked: Shared<HashSet<String>> = Arc::new(Mutex::new(HashSet::new()));
    let secrets: Vec<String> = root["secrets"]
        .as_array()
        .expect("secrets")
        .iter()
        .map(|secret| secret.as_str().expect("secret").to_owned())
        .collect();
    let drawn: Arc<AtomicUsize> = Arc::new(AtomicUsize::new(0));
    let ids: Arc<AtomicU64> = Arc::new(AtomicU64::new(0));
    let tokens: Arc<AtomicU64> = Arc::new(AtomicU64::new(0));
    let db: DatabaseConnection = database().await;
    let clock: Shared<DateTime<Utc>> = Arc::clone(&now);
    let refused: Shared<HashSet<String>> = Arc::clone(&blocked);
    let mailer: Option<Arc<dyn AuthMailer>> = (scenario["mailer"] == true).then(|| {
        Arc::new(FakeMailer {
            sent: Arc::clone(&sent),
            templates: EmailTemplates::new(None),
        }) as Arc<dyn AuthMailer>
    });
    let service: UserAuthService<User> = UserAuthService::new(
        AuthSettings::load_from(sources(scenario["settings"].as_object().expect("settings")))
            .expect("auth settings"),
        JwtSettings::load_from(sources(root["jwt"].as_object().expect("jwt")))
            .expect("jwt settings"),
        UserAuthServiceOptions {
            email: mailer,
            passwords: PasswordUtils::new(4, true),
            db: Some(db.clone()),
            refuses_email_link: Some(Arc::new(move |user: &contract_user::Model| {
                lock(&refused).contains(&user_email::<User>(user))
            })),
            environment: Some("test".to_owned()),
            clock: Arc::new(move || *lock(&clock)),
            uuid_factory: Arc::new(move || {
                Uuid::from_u128(u128::from(ids.fetch_add(1, Ordering::SeqCst) + 1))
            }),
            token_factory: Arc::new(move |_nbytes: usize| {
                let plain: String = format!("token-{}", tokens.fetch_add(1, Ordering::SeqCst) + 1);
                let digest: String = hash_opaque_token(&plain);
                (plain, digest)
            }),
            totp_secret_factory: Arc::new(move || {
                secrets[drawn.fetch_add(1, Ordering::SeqCst)].clone()
            }),
            ..UserAuthServiceOptions::default()
        },
    )
    .expect("service");
    let session_auth: SessionAuth = sessions(scenario, &now);
    let throttles: &Value = &scenario["throttles"];
    let json_router: Router = make_auth_router(
        service.clone(),
        db.clone(),
        AuthRouterOptions {
            login_throttle: LoginThrottleOption::Disabled,
            ..AuthRouterOptions::default()
        },
    );
    let pages: Router = make_auth_pages_router(
        service,
        db.clone(),
        session_auth.clone(),
        AuthPagesOptions {
            allow_signup: scenario["allow_signup"].as_bool(),
            login_throttle: Some(throttle(&throttles["login"])),
            signup_throttle: Some(throttle(&throttles["signup"])),
            mfa_throttle: Some(throttle(&throttles["mfa"])),
            activation_throttle: Some(throttle(&throttles["activation"])),
            csrf_token_factory: Some(sequence("csrf")),
            ..AuthPagesOptions::default()
        },
    );
    let whoami_auth: SessionAuth = session_auth;
    let app: Router = json_router.merge(pages).route(
        "/whoami",
        get(move |headers: HeaderMap| whoami(whoami_auth.clone(), headers)),
    );
    Scenario {
        app: register_exception_handlers(app, ExceptionHandlerOptions::default()),
        now,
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
    if let Some(headers) = request.get("headers").and_then(Value::as_object) {
        for (name, value) in headers {
            builder = builder.header(name.as_str(), value.as_str().expect("header"));
        }
    }
    let body: Body = if let Some(json) = request.get("json") {
        builder = builder.header("content-type", "application/json");
        Body::from(serde_json::to_vec(json).expect("json"))
    } else if let Some(form) = request.get("body").and_then(Value::as_str) {
        builder = builder.header("content-type", "application/x-www-form-urlencoded");
        Body::from(form.to_owned())
    } else {
        Body::empty()
    };
    app.clone()
        .oneshot(builder.body(body).expect("request"))
        .await
        .expect("infallible")
}

fn header(response: &Response, name: &str) -> Value {
    response.headers().get(name).map_or(Value::Null, |value| {
        Value::from(value.to_str().expect("ascii"))
    })
}

/// What a step records: status, `Location`, `Retry-After`, `Set-Cookie`
/// and the raw body.
async fn answer(response: Response) -> Value {
    let status: u16 = response.status().as_u16();
    let location: Value = header(&response, "location");
    let retry_after: Value = header(&response, "retry-after");
    let set_cookie: Vec<Value> = response
        .headers()
        .get_all("set-cookie")
        .iter()
        .map(|value| Value::from(canonical_cookie(value.to_str().expect("ascii"))))
        .collect();
    let bytes = to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("body");
    let body: String = String::from_utf8(bytes.to_vec()).expect("utf-8");
    json!({
        "status": status,
        "location": location,
        "retry_after": retry_after,
        "set_cookie": set_cookie,
        "body": without_qr(&body),
    })
}

fn recorded(step: &Value) -> Value {
    json!({
        "status": step["status"],
        "location": step["location"],
        "retry_after": step["retry_after"],
        "set_cookie": step["set_cookie"],
        "body": without_qr(step["body"].as_str().expect("body")),
    })
}

/// Replay a scenario; every mismatch, by step.
async fn replay(scenario: &Value, root: &Value) -> Vec<String> {
    let built: Scenario = build(scenario, root).await;
    let name: &str = scenario["name"].as_str().expect("name");
    let mut failures: Vec<String> = Vec::new();
    for (index, step) in scenario["steps"]
        .as_array()
        .expect("steps")
        .iter()
        .enumerate()
    {
        for email in step["block"].as_array().expect("block") {
            lock(&built.blocked).insert(email.as_str().expect("email").to_owned());
        }
        *lock(&built.now) += TimeDelta::seconds(step["advance"].as_i64().expect("advance"));
        let got: Value = answer(send(&built.app, &step["request"]).await).await;
        let expected: Value = recorded(step);
        if got != expected {
            failures.push(format!(
                "{name} step {index} {}:\n  python: {expected}\n  rust:   {got}",
                step["request"]
            ));
        }
    }
    let emails: Value = Value::from(lock(&built.sent).clone());
    if emails != scenario["emails"] {
        failures.push(format!(
            "{name} emails:\n  python: {}\n  rust:   {emails}",
            scenario["emails"]
        ));
    }
    let got_rows: Value = rows(&built.db).await;
    if got_rows != scenario["rows"] {
        failures.push(format!(
            "{name} rows:\n  python: {}\n  rust:   {got_rows}",
            scenario["rows"]
        ));
    }
    failures
}

fn root() -> Value {
    serde_json::from_str(FIXTURES).expect("fixture")
}

fn scenario(name: &str) -> (Value, Value) {
    let root: Value = root();
    let found: Value = root["scenarios"]
        .as_array()
        .expect("scenarios")
        .iter()
        .find(|scenario| scenario["name"] == name)
        .expect("scenario")
        .clone();
    (found, root)
}

async fn assert_scenario(name: &str) {
    let (scenario, root) = scenario(name);
    let failures: Vec<String> = replay(&scenario, &root).await;
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[tokio::test]
async fn signup_login_and_second_factor_pages_match_python() {
    assert_scenario("pages_signup_login_mfa").await;
}

#[tokio::test]
async fn auto_activated_secure_pages_match_python() {
    assert_scenario("pages_auto_activate_secure_en_us").await;
}

#[tokio::test]
async fn backend_link_pages_match_python() {
    assert_scenario("backend_links").await;
}

#[tokio::test]
async fn every_scenario_of_the_fixture_is_replayed() {
    let names: Vec<String> = root()["scenarios"]
        .as_array()
        .expect("scenarios")
        .iter()
        .map(|scenario| scenario["name"].as_str().expect("name").to_owned())
        .collect();
    assert_eq!(
        names,
        [
            "pages_signup_login_mfa",
            "pages_auto_activate_secure_en_us",
            "backend_links"
        ]
    );
}
