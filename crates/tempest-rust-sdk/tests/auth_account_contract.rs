//! Contract tests: the password and e-mail routes of `make_auth_router`
//! answer as the Python SDK does.
//!
//! `tests/fixtures/auth_account.json` is recorded by
//! `scripts/python_auth_account_fixtures.py` from a real FastAPI app with
//! `make_auth_router` on SQLite in memory. Each scenario is rebuilt here
//! with the same settings, the same pinned clock, ids and tokens, and the
//! same requests; every step compares the status, `Set-Cookie`, the raw
//! body, the e-mails sent (recipient, subject, plain body and rendered
//! HTML) and the revocations it triggered (session revokers and passkeys),
//! and each scenario ends comparing the rows of the three account tables.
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
use tempest_rust_sdk::auth::router::{
    AuthRouterOptions, LoginThrottleOption, MfaChallenge, make_auth_router,
};
use tempest_rust_sdk::auth::service::{
    AuthMailer, AuthSession, SecondFactor, SessionRevoker, UserAuthService, UserAuthServiceOptions,
    user_email,
};
use tempest_rust_sdk::core::BoxFuture;
use tempest_rust_sdk::db::{
    AsyncDatabaseManager, DatabaseOptions, user_refresh_token_model, user_token_model,
};
use tempest_rust_sdk::email::EmailTemplates;
use tempest_rust_sdk::exceptions::{AppError, EmailDeliveryException, TooManyRequestsException};
use tempest_rust_sdk::settings::{AuthSettings, BaseAppSettings, JwtSettings, SettingsSources};
use tempest_rust_sdk::throttle::{
    AttemptThrottle, AttemptThrottleOptions, InMemoryThrottleBackend,
};
use tower::ServiceExt;
use uuid::Uuid;

const FIXTURES: &str = include_str!("fixtures/auth_account.json");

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
type Shared<T> = Arc<Mutex<Vec<T>>>;

fn push<T>(shared: &Shared<T>, item: T) {
    shared
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .push(item);
}

fn length<T>(shared: &Shared<T>) -> usize {
    shared.lock().unwrap_or_else(PoisonError::into_inner).len()
}

/// Records every send, refuses every address starting with
/// `unreachable`, and renders with the bundled templates.
struct FakeMailer {
    enabled: bool,
    sent: Shared<Value>,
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
            if to.starts_with("unreachable") {
                return Err(EmailDeliveryException.into());
            }
            push(
                &self.sent,
                json!({"to": to, "subject": subject, "body": body, "html": html}),
            );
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

fn settings_sources(values: &Map<String, Value>) -> SettingsSources {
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
                "hashed_password": if user.hashed_password.starts_with("$2") { "<bcrypt>".to_owned() } else { user.hashed_password },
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

/// A revoker that records `[kind, user_id]` and reports `count`.
fn recording_revoker(kind: &'static str, log: &Shared<Value>, count: u64) -> SessionRevoker {
    let log: Shared<Value> = Arc::clone(log);
    Arc::new(move |user_id: Uuid| {
        push(&log, json!([kind, user_id.to_string()]));
        Box::pin(async move { Ok(count) })
    })
}

struct Scenario {
    app: Router,
    clock: Arc<Mutex<DateTime<Utc>>>,
    db: DatabaseConnection,
    sent: Shared<Value>,
    revocations: Shared<Value>,
    blocked: Arc<Mutex<HashSet<String>>>,
}

/// What a scenario plugs in beyond the fixture: the MFA seams.
#[derive(Default)]
struct Extras {
    mfa_challenge: Option<MfaChallenge<contract_user::Model>>,
    second_factor: Option<Arc<dyn SecondFactor<contract_user::Model>>>,
}

fn fixed_now(root: &Value) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(root["fixed_now"].as_str().expect("now"))
        .expect("rfc3339")
        .with_timezone(&Utc)
}

fn service(
    scenario: &Value,
    root: &Value,
    clock: &Arc<Mutex<DateTime<Utc>>>,
    db: &DatabaseConnection,
    sent: &Shared<Value>,
    blocked: &Arc<Mutex<HashSet<String>>>,
) -> UserAuthService<User> {
    let clock: Arc<Mutex<DateTime<Utc>>> = Arc::clone(clock);
    let mailer: Option<Arc<dyn AuthMailer>> = match scenario["mailer"].as_str() {
        Some("fake" | "disabled") => Some(Arc::new(FakeMailer {
            enabled: scenario["mailer"] == "fake",
            sent: Arc::clone(sent),
            templates: EmailTemplates::new(None),
        })),
        _ => None,
    };
    let ids: Arc<AtomicU64> = Arc::new(AtomicU64::new(0));
    let tokens: Arc<AtomicU64> = Arc::new(AtomicU64::new(0));
    let prefix: String = root["token_prefix"].as_str().expect("prefix").to_owned();
    let refused: Arc<Mutex<HashSet<String>>> = Arc::clone(blocked);
    UserAuthService::new(
        AuthSettings::load_from(settings_sources(
            scenario["settings"].as_object().expect("settings"),
        ))
        .expect("auth settings"),
        JwtSettings::load_from(settings_sources(root["jwt"].as_object().expect("jwt")))
            .expect("jwt settings"),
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
            clock: Arc::new(move || *clock.lock().unwrap_or_else(PoisonError::into_inner)),
            uuid_factory: Arc::new(move || {
                Uuid::from_u128(u128::from(ids.fetch_add(1, Ordering::SeqCst) + 1))
            }),
            token_factory: Arc::new(move |_nbytes: usize| {
                let plain: String =
                    format!("{prefix}{:04}", tokens.fetch_add(1, Ordering::SeqCst) + 1);
                let digest: String = hash_opaque_token(&plain);
                (plain, digest)
            }),
            ..UserAuthServiceOptions::default()
        },
    )
    .expect("service")
}

async fn build(scenario: &Value, root: &Value, extras: Extras) -> Scenario {
    let sent: Shared<Value> = Arc::new(Mutex::new(Vec::new()));
    let revocations: Shared<Value> = Arc::new(Mutex::new(Vec::new()));
    let blocked: Arc<Mutex<HashSet<String>>> = Arc::new(Mutex::new(HashSet::new()));
    let clock: Arc<Mutex<DateTime<Utc>>> = Arc::new(Mutex::new(fixed_now(root)));
    let db: DatabaseConnection = database().await;
    let service: UserAuthService<User> = service(scenario, root, &clock, &db, &sent, &blocked);
    service.add_session_revoker(recording_revoker("sessions", &revocations, 1));
    service.add_passkey_revoker(recording_revoker("passkeys", &revocations, 0));
    let throttle: Arc<AttemptThrottle> = Arc::new(
        AttemptThrottle::new(
            Arc::new(InMemoryThrottleBackend::with_clock(Arc::new(|| 1000.0))),
            5,
            900,
            AttemptThrottleOptions::default(),
        )
        .expect("throttle"),
    );
    let login_ip_throttle: Option<Arc<AttemptThrottle>> =
        scenario["login_ip_throttle"].as_i64().map(|max_attempts| {
            Arc::new(
                AttemptThrottle::new(
                    Arc::new(InMemoryThrottleBackend::with_clock(Arc::new(|| 1000.0))),
                    max_attempts,
                    900,
                    AttemptThrottleOptions::default(),
                )
                .expect("throttle"),
            )
        });
    let router: Router = make_auth_router(
        service,
        db.clone(),
        AuthRouterOptions {
            login_throttle: LoginThrottleOption::Custom(throttle),
            login_ip_throttle,
            mfa_challenge: extras.mfa_challenge,
            second_factor: extras.second_factor,
            ..AuthRouterOptions::default()
        },
    );
    Scenario {
        app: register_exception_handlers(router, ExceptionHandlerOptions::default()),
        clock,
        db,
        sent,
        revocations,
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

async fn emails_after(sent: &Shared<Value>, before: usize, expected: usize) -> Vec<Value> {
    for _ in 0..200 {
        if length(sent) >= before + expected {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    sent.lock().unwrap_or_else(PoisonError::into_inner)[before..].to_vec()
}

/// The status and canonical body of one request.
async fn status_and_body(app: &Router, request: &Value) -> (u16, String) {
    let response: Response = send(app, request).await;
    let status: u16 = response.status().as_u16();
    let bytes = to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("body");
    (
        status,
        canonical_body(std::str::from_utf8(&bytes).expect("utf-8")),
    )
}

async fn replay(built: &Scenario, name: &str, steps: &[Value], failures: &mut Vec<String>) {
    for (index, step) in steps.iter().enumerate() {
        for email in step["block"].as_array().expect("block") {
            built
                .blocked
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .insert(email.as_str().expect("email").to_owned());
        }
        *built.clock.lock().unwrap_or_else(PoisonError::into_inner) +=
            chrono::TimeDelta::seconds(step["advance"].as_i64().expect("advance"));
        let before: usize = length(&built.sent);
        let revoked_before: usize = length(&built.revocations);
        let response: Response = send(&built.app, &step["request"]).await;
        let status: u16 = response.status().as_u16();
        let set_cookie: Value = response
            .headers()
            .get_all("set-cookie")
            .iter()
            .map(|value| Value::from(canonical_cookie(value.to_str().expect("ascii"))))
            .collect();
        let bytes = to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("body");
        let body: String = canonical_body(std::str::from_utf8(&bytes).expect("utf-8"));
        let expected_emails: &Vec<Value> = step["emails"].as_array().expect("emails");
        let emails: Value = emails_after(&built.sent, before, expected_emails.len())
            .await
            .into();
        let revocations: Value = built
            .revocations
            .lock()
            .unwrap_or_else(PoisonError::into_inner)[revoked_before..]
            .to_vec()
            .into();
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
        for (field, actual) in [
            ("set_cookie", &set_cookie),
            ("emails", &emails),
            ("revocations", &revocations),
        ] {
            if actual != &step[field] {
                failures.push(format!(
                    "{label}: {field}\n  rust:   {actual}\n  python: {}",
                    step[field]
                ));
            }
        }
    }
}

fn root() -> Value {
    serde_json::from_str(FIXTURES).expect("fixture is valid JSON")
}

fn scenario<'a>(root: &'a Value, name: &str) -> &'a Value {
    root["scenarios"]
        .as_array()
        .expect("scenarios")
        .iter()
        .find(|scenario| scenario["name"] == name)
        .expect("scenario")
}

#[tokio::test]
async fn every_scenario_answers_as_python() {
    let root: Value = root();
    let mut failures: Vec<String> = Vec::new();
    for scenario in root["scenarios"].as_array().expect("scenarios") {
        let name: &str = scenario["name"].as_str().expect("name");
        let built: Scenario = build(scenario, &root, Extras::default()).await;
        replay(
            &built,
            name,
            scenario["steps"].as_array().expect("steps"),
            &mut failures,
        )
        .await;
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

/// A second factor that accepts `"246810"`, refuses any other code, and
/// answers `429` once `budget` codes were checked.
struct FakeSecondFactor {
    enrolled: String,
    checked: AtomicU64,
    budget: u64,
}

impl SecondFactor<contract_user::Model> for FakeSecondFactor {
    fn is_enrolled(&self, user: &contract_user::Model) -> bool {
        user.email == self.enrolled
    }

    fn verify<'a>(
        &'a self,
        _session: &'a mut AuthSession,
        _user: &'a contract_user::Model,
        code: &'a str,
    ) -> BoxFuture<'a, Result<bool, AppError>> {
        Box::pin(async move {
            if self.checked.fetch_add(1, Ordering::SeqCst) >= self.budget {
                return Err(TooManyRequestsException::default().into());
            }
            Ok(code == "246810")
        })
    }
}

async fn enrolled_scenario(budget: u64) -> (Scenario, String) {
    let root: Value = root();
    let base: &Value = scenario(&root, "surfaced_links_stateless");
    let extras: Extras = Extras {
        mfa_challenge: Some(Arc::new(
            |user: &contract_user::Model, methods: &[String]| {
                Some(format!("mfa-for-{}-{}", user.email, methods.join("+")))
            },
        )),
        second_factor: Some(Arc::new(FakeSecondFactor {
            enrolled: "eve@example.com".to_owned(),
            checked: AtomicU64::new(0),
            budget,
        })),
    };
    let built: Scenario = build(base, &root, extras).await;
    let response: Response = send(
        &built.app,
        &json!({"method": "POST", "path": "/auth/signup", "json": {"email": "eve@example.com", "password": root["password"]}}),
    )
    .await;
    let bytes = to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("body");
    let body: Value = serde_json::from_slice(&bytes).expect("json");
    let access: String = body["access_token"].as_str().expect("access").to_owned();
    (built, access)
}

fn change(access: &str, current: &Value, new: &Value, code: Option<&str>) -> Value {
    let mut payload: Value = json!({"current_password": current, "new_password": new});
    if let Some(code) = code {
        payload["code"] = Value::from(code);
    }
    json!({"method": "POST", "path": "/auth/password-change", "bearer": access, "json": payload})
}

/// The MFA seam of `POST /auth/password-change`, which the Python
/// contract does not reach (no MFA in its scenarios): an enrolled account
/// without `code` gets the password changed and the `/login` challenge;
/// with a wrong code nothing changes; with the right code the pair is
/// stamped `["pwd", "otp"]`.
#[tokio::test]
async fn password_change_asks_an_enrolled_account_for_the_second_factor() {
    let root: Value = root();
    let (built, access) = enrolled_scenario(10).await;
    let (status, body) = status_and_body(
        &built.app,
        &change(&access, &root["password"], &root["new_password"], None),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    assert!(
        body.contains(r#""mfa_required":true,"mfa_token":"mfa-for-eve@example.com-pwd""#),
        "{body}"
    );
    let (status, body) = status_and_body(
        &built.app,
        &change(
            &access,
            &root["new_password"],
            &root["password"],
            Some("000000"),
        ),
    )
    .await;
    assert_eq!(
        (status, body.as_str()),
        (
            401,
            r#"{"detail":"invalid MFA code","code":"UNAUTHORIZED","details":{}}"#
        )
    );
    let (status, body) = status_and_body(
        &built.app,
        &change(
            &access,
            &root["password"],
            &root["password"],
            Some("246810"),
        ),
    )
    .await;
    assert_eq!(
        (status, body.as_str()),
        (
            401,
            r#"{"detail":"current password is incorrect","code":"UNAUTHORIZED","details":{}}"#
        )
    );
    let (status, body) = status_and_body(
        &built.app,
        &change(
            &access,
            &root["new_password"],
            &root["password"],
            Some("246810"),
        ),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    let access_token: String = serde_json::from_str::<Value>(&body).expect("json")["access_token"]
        .as_str()
        .expect("pair")
        .to_owned();
    let jwt_settings: JwtSettings =
        JwtSettings::load_from(settings_sources(root["jwt"].as_object().expect("jwt")))
            .expect("jwt settings");
    let claims: Map<String, Value> = tempest_rust_sdk::auth::JwtUtils::new(
        jwt_settings.jwt_secret.get_secret_value(),
        jwt_settings.jwt_options().expect("hmac"),
    )
    .decode(&access_token)
    .expect("decodes");
    assert_eq!(claims["amr"], json!(["pwd", "otp"]));
}

/// The MFA seam of `POST /auth/email-recovery/request`: an enrolled
/// account without a code, with a wrong code, or past the MFA budget gets
/// the generic `202` and no link; the right code moves on.
#[tokio::test]
async fn email_recovery_asks_an_enrolled_account_for_the_second_factor() {
    let root: Value = root();
    let (built, _access) = enrolled_scenario(2).await;
    let recovery = |code: Option<&str>| {
        let mut payload: Value = json!({"email": "eve@example.com", "new_email": "eve.rec@example.com", "current_password": root["password"]});
        if let Some(code) = code {
            payload["mfa_code"] = Value::from(code);
        }
        json!({"method": "POST", "path": "/auth/email-recovery/request", "json": payload})
    };
    for code in [None, Some(""), Some("000000")] {
        let (status, body) = status_and_body(&built.app, &recovery(code)).await;
        assert_eq!(status, 202);
        assert!(body.ends_with(r#""confirm_url":null}"#), "{code:?}: {body}");
    }
    let (_, body) = status_and_body(&built.app, &recovery(Some("246810"))).await;
    assert!(
        body.contains(
            r#""confirm_url":"http://localhost:3000/confirm-email?token=account-token-0001""#
        ),
        "{body}"
    );
    let (_, body) = status_and_body(&built.app, &recovery(Some("246810"))).await;
    assert!(
        body.ends_with(r#""confirm_url":null}"#),
        "throttled: {body}"
    );
}
