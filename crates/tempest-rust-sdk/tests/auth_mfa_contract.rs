//! Contract tests: the MFA routes of `make_auth_router` and the MFA methods
//! of `UserAuthService` answer as the Python SDK does.
//!
//! `tests/fixtures/auth_mfa.json` is recorded by
//! `scripts/python_auth_mfa_fixtures.py` from a real FastAPI app with
//! `AUTH_MFA_ENABLED` on SQLite in memory. Each scenario is rebuilt here
//! with the same settings, one clock moved by the same `advance` (service,
//! JWT and TOTP read it), the same ids, tokens and TOTP secrets, and the
//! same requests, TOTP codes included; every HTTP step compares the status,
//! the `Set-Cookie` and `Retry-After` headers and the raw body, every
//! service call its result or error, and each scenario ends comparing the
//! user, refresh-token and recovery-code rows.
#![cfg(all(
    feature = "auth",
    feature = "api",
    feature = "sqlite",
    feature = "settings",
    feature = "mfa"
))]

use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::extract::Request;
use axum::http::Method;
use axum::response::Response;
use chrono::{DateTime, TimeDelta, Utc};
use sea_orm::{
    ColumnTrait, ConnectionTrait, DatabaseConnection, DbBackend, EntityTrait, QueryFilter,
    QueryOrder, Schema,
};
use serde_json::{Map, Value, json};
use tempest_rust_sdk::api::{ExceptionHandlerOptions, register_exception_handlers};
use tempest_rust_sdk::auth::router::{AuthRouterOptions, LoginThrottleOption, make_auth_router};
use tempest_rust_sdk::auth::service::{
    AuthSession, ChangePasswordWithMfaOptions, MfaResetOptions, MfaVerifyOptions,
    ReauthenticateOptions, UserAuthService, UserAuthServiceOptions,
};
use tempest_rust_sdk::auth::{PasswordUtils, hash_opaque_token};
use tempest_rust_sdk::db::{
    AsyncDatabaseManager, DatabaseOptions, user_recovery_code_model, user_refresh_token_model,
    user_token_model,
};
use tempest_rust_sdk::exceptions::AppError;
use tempest_rust_sdk::settings::{AuthSettings, BaseAppSettings, JwtSettings, SettingsSources};
use tempest_rust_sdk::throttle::{
    AttemptThrottle, AttemptThrottleOptions, InMemoryThrottleBackend,
};
use tower::ServiceExt;

const FIXTURES: &str = include_str!("fixtures/auth_mfa.json");

/// The `provisioning_qr` Python draws with `segno` (D21: not ported).
const QR_PREFIX: &str = "\"provisioning_qr\":\"data:image/svg+xml;base64,";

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

fn bcrypt_marker(hash: &str) -> Value {
    Value::from(if hash.starts_with("$2") {
        "<bcrypt>"
    } else {
        hash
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

/// Python's body with the `segno` QR code replaced by Rust's `null`, and
/// whether there was one.
fn without_qr(python: &str) -> (String, bool) {
    let Some(start) = python.find(QR_PREFIX) else {
        return (python.to_owned(), false);
    };
    let value_start: usize = start + "\"provisioning_qr\":".len();
    let end: usize = value_start + 1 + python[value_start + 1..].find('"').expect("closing quote");
    let mut body: String = python.to_owned();
    body.replace_range(value_start..=end, "null");
    (body, true)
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
                "is_active": user.is_active,
                "hashed_password": bcrypt_marker(&user.hashed_password),
                "last_login_at": canonical_datetime(user.last_login_at),
                "totp_secret": user.totp_secret,
                "totp_enabled_at": canonical_datetime(user.totp_enabled_at),
                "totp_last_step": user.totp_last_step,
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
    let codes: Vec<Value> = user_recovery_code_model::Entity::find()
        .order_by_asc(user_recovery_code_model::Column::Id)
        .all(db)
        .await
        .expect("recovery codes")
        .into_iter()
        .map(|code| {
            json!({
                "id": code.id.to_string(),
                "user_id": code.user_id.to_string(),
                "code_hash": code.code_hash,
                "used_at": canonical_datetime(code.used_at),
                "is_active": code.is_active,
                "created_at": "<ts>",
                "updated_at": "<ts>",
            })
        })
        .collect();
    json!({"users": users, "user_refresh_tokens": refresh, "user_recovery_codes": codes})
}

struct Scenario {
    app: Router,
    db: DatabaseConnection,
    service: UserAuthService<User>,
    throttle: Arc<AttemptThrottle>,
    now: Arc<Mutex<DateTime<Utc>>>,
}

impl Scenario {
    fn advance(&self, seconds: i64) {
        let mut now = self.now.lock().unwrap_or_else(PoisonError::into_inner);
        *now += TimeDelta::seconds(seconds);
    }
}

async fn build(scenario: &Value, root: &Value) -> Scenario {
    let fixed_now: DateTime<Utc> =
        DateTime::parse_from_rfc3339(root["fixed_now"].as_str().expect("now"))
            .expect("rfc3339")
            .with_timezone(&Utc);
    let now: Arc<Mutex<DateTime<Utc>>> = Arc::new(Mutex::new(fixed_now));
    let clock: Arc<Mutex<DateTime<Utc>>> = Arc::clone(&now);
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
    let service: UserAuthService<User> = UserAuthService::new(
        AuthSettings::load_from(settings_sources(
            scenario["settings"].as_object().expect("settings"),
        ))
        .expect("auth settings"),
        JwtSettings::load_from(settings_sources(root["jwt"].as_object().expect("jwt")))
            .expect("jwt settings"),
        UserAuthServiceOptions {
            passwords: PasswordUtils::new(4, true),
            db: Some(db.clone()),
            refresh_tokens: scenario["refresh_tokens"] == true,
            environment: Some("test".to_owned()),
            clock: Arc::new(move || *clock.lock().unwrap_or_else(PoisonError::into_inner)),
            uuid_factory: Arc::new(move || {
                uuid::Uuid::from_u128(u128::from(ids.fetch_add(1, Ordering::SeqCst) + 1))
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
    let throttle: Arc<AttemptThrottle> = Arc::new(
        AttemptThrottle::new(
            Arc::new(InMemoryThrottleBackend::with_clock(Arc::new(|| 1000.0))),
            3,
            900,
            AttemptThrottleOptions::default(),
        )
        .expect("throttle"),
    );
    let router: Router = make_auth_router(
        service.clone(),
        db.clone(),
        AuthRouterOptions {
            login_throttle: LoginThrottleOption::Disabled,
            mfa_throttle: Some(Arc::clone(&throttle)),
            ..AuthRouterOptions::default()
        },
    );
    Scenario {
        app: register_exception_handlers(router, ExceptionHandlerOptions::default()),
        db,
        service,
        throttle,
        now,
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

/// Status, `Set-Cookie`, `Retry-After` and canonical body of a response.
async fn answer(response: Response) -> (u16, Value, Value, String) {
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
    (status, Value::from(set_cookie), retry_after, body)
}

fn refusal(error: &AppError) -> Value {
    json!({"status": error.status_code, "code": error.code, "message": error.message})
}

/// Run one recorded service call; `(result, error)` as the fixture writes
/// them.
async fn call(built: &Scenario, step: &Value) -> (Value, Value) {
    let args: &Value = &step["args"];
    let mut session: AuthSession = AuthSession::new(built.db.clone());
    let user: contract_user::Model = User::find()
        .filter(contract_user::Column::Email.eq(step["email"].as_str().expect("email")))
        .one(&built.db)
        .await
        .expect("query")
        .expect("user");
    let service: &UserAuthService<User> = &built.service;
    let code: Option<String> = args["code"].as_str().map(str::to_owned);
    let recovery_codes: bool = args["recovery"] == true;
    let throttle: Option<Arc<AttemptThrottle>> =
        (args["throttle"] == true).then(|| Arc::clone(&built.throttle));
    let outcome: Result<Value, AppError> = match step["call"].as_str().expect("call") {
        "reauthenticate" => service
            .reauthenticate(
                &mut session,
                &user,
                args["current_password"].as_str().expect("password"),
                ReauthenticateOptions {
                    code,
                    recovery_codes,
                    throttle,
                },
            )
            .await
            .map(|user| Value::from(user.id.to_string())),
        "change_password_with_mfa" => service
            .change_password_with_mfa(
                &mut session,
                &user,
                &code.expect("code"),
                args["new_password"].as_str().expect("password"),
                ChangePasswordWithMfaOptions {
                    recovery_codes,
                    ..ChangePasswordWithMfaOptions::default()
                },
            )
            .await
            .map(|user| Value::from(user.id.to_string())),
        "mfa_reset" => service
            .mfa_reset(&mut session, &user, MfaResetOptions::default())
            .await
            .map(Value::from),
        "issue_mfa_token" => {
            let amr: Vec<String> = args["amr"]
                .as_array()
                .expect("amr")
                .iter()
                .map(|method| method.as_str().expect("method").to_owned())
                .collect();
            Ok(Value::from(service.issue_mfa_token(&user, Some(&amr))))
        }
        other => panic!("unknown call {other}"),
    };
    match outcome {
        Ok(value) => {
            session.commit().await.expect("commits");
            (value, Value::Null)
        }
        Err(error) => (Value::Null, refusal(&error)),
    }
}

/// Replay `steps` and return the mismatches; the Rust answers of the HTTP
/// steps come back in `statuses`.
async fn replay(built: &Scenario, name: &str, steps: &[Value]) -> (Vec<String>, Vec<u16>, usize) {
    let mut failures: Vec<String> = Vec::new();
    let mut statuses: Vec<u16> = Vec::new();
    let mut qr_codes: usize = 0;
    for (index, step) in steps.iter().enumerate() {
        built.advance(step["advance"].as_i64().expect("advance"));
        if let Some(name_of_call) = step["call"].as_str() {
            let (result, error): (Value, Value) = call(built, step).await;
            if result != step["result"] || error != step["error"] {
                failures.push(format!(
                    "{name} #{index} call {name_of_call}\n  rust:   {result} {error}\n  python: {} {}",
                    step["result"], step["error"]
                ));
            }
            continue;
        }
        let (status, set_cookie, retry_after, body) =
            answer(send(&built.app, &step["request"]).await).await;
        statuses.push(status);
        let (expected, had_qr): (String, bool) = without_qr(step["body"].as_str().expect("body"));
        qr_codes += usize::from(had_qr);
        let label: String = format!(
            "{name} #{index} {} {}",
            step["request"]["method"], step["request"]["path"]
        );
        if status != step["status"] {
            failures.push(format!("{label}: status {status} != {}", step["status"]));
        }
        if body != expected {
            failures.push(format!(
                "{label}: body\n  rust:   {body}\n  python: {expected}"
            ));
        }
        if set_cookie != step["set_cookie"] {
            failures.push(format!(
                "{label}: set-cookie\n  rust:   {set_cookie}\n  python: {}",
                step["set_cookie"]
            ));
        }
        if retry_after != step["retry_after"] {
            failures.push(format!(
                "{label}: retry-after {retry_after} != {}",
                step["retry_after"]
            ));
        }
    }
    (failures, statuses, qr_codes)
}

#[tokio::test]
async fn every_scenario_answers_as_python() {
    let root: Value = serde_json::from_str(FIXTURES).expect("fixture is valid JSON");
    let mut failures: Vec<String> = Vec::new();
    for scenario in root["scenarios"].as_array().expect("scenarios") {
        if !scenario["deviation"].is_null() {
            continue;
        }
        let name: &str = scenario["name"].as_str().expect("name");
        let built: Scenario = build(scenario, &root).await;
        let (mismatches, _, _) =
            replay(&built, name, scenario["steps"].as_array().expect("steps")).await;
        failures.extend(mismatches);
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

/// Deviation (D21, D11): Python answers `/mfa/enroll` with the URI drawn as
/// an SVG QR code when `segno` is installed; Rust always sends `null` and
/// leaves the drawing to the client. The rest of the body is equal.
#[tokio::test]
async fn the_qr_code_is_left_to_the_client() {
    let root: Value = serde_json::from_str(FIXTURES).expect("fixture is valid JSON");
    let scenario: &Value = &root["scenarios"][1];
    let built: Scenario = build(scenario, &root).await;
    let steps: &[Value] = &scenario["steps"].as_array().expect("steps")[..3];
    let (failures, statuses, qr_codes) = replay(&built, "qr", steps).await;
    assert!(failures.is_empty(), "{failures:?}");
    assert_eq!(statuses, vec![201, 200, 200]);
    assert_eq!(qr_codes, 1, "Python drew the QR code");
}

/// Deviation (D11): Python's `/mfa/disable` checks the code outside the
/// `mfa_throttle` budget, so whoever holds an access token and the password
/// can guess TOTP codes there without limit. Rust spends the same
/// `mfa:<user_id>` budget as `/mfa/verify`: past three wrong codes it is
/// `429 MFA_THROTTLED`, even for the right code.
#[tokio::test]
async fn disable_draws_on_the_mfa_budget() {
    let root: Value = serde_json::from_str(FIXTURES).expect("fixture is valid JSON");
    let scenario: &Value = &root["scenarios"][2];
    assert_eq!(scenario["deviation"], "mfa_disable_throttle");
    let built: Scenario = build(scenario, &root).await;
    let steps: &[Value] = scenario["steps"].as_array().expect("steps");
    let (_, statuses, _) = replay(&built, "disable", steps).await;
    let python: Vec<u64> = steps
        .iter()
        .map(|step| step["status"].as_u64().expect("status"))
        .collect();
    assert_eq!(python, vec![201, 200, 200, 401, 401, 401, 401, 401, 204]);
    assert_eq!(statuses, vec![201, 200, 200, 401, 401, 401, 429, 429, 429]);
}

/// Deviation (D11): Python spends a recovery code by reading the row and
/// then writing `used_at`, so a session that read it before another spent
/// it accepts it a second time. Rust spends it in one conditional `UPDATE`:
/// the second session is refused.
#[tokio::test]
async fn a_recovery_code_is_spent_once_across_sessions() {
    let root: Value = serde_json::from_str(FIXTURES).expect("fixture is valid JSON");
    let scenario: &Value = &root["scenarios"][1];
    let built: Scenario = build(scenario, &root).await;
    let steps: &[Value] = &scenario["steps"].as_array().expect("steps")[..4];
    let (failures, _, _) = replay(&built, "recovery", steps).await;
    assert!(failures.is_empty(), "{failures:?}");
    let user: contract_user::Model = User::find()
        .one(&built.db)
        .await
        .expect("query")
        .expect("user");
    let mut first: AuthSession = AuthSession::new(built.db.clone());
    assert!(
        built
            .service
            .verify_mfa_code(&mut first, &user, "token-1")
            .await
            .expect("verifies")
    );
    first.commit().await.expect("commits");
    let mut second: AuthSession = AuthSession::new(built.db.clone());
    assert!(
        !built
            .service
            .verify_mfa_code(&mut second, &user, "token-1")
            .await
            .expect("verifies")
    );
}

/// The kill-switch: with `AUTH_MFA_ENABLED` off an enrolled account logs in
/// with the password alone and the MFA routes are not mounted, as in Python.
#[tokio::test]
async fn the_kill_switch_skips_the_second_factor() {
    let root: Value = serde_json::from_str(FIXTURES).expect("fixture is valid JSON");
    let mut scenario: Value = root["scenarios"][1].clone();
    let built: Scenario = build(&scenario, &root).await;
    let steps: &[Value] = &scenario["steps"].as_array().expect("steps")[..4];
    let (failures, _, _) = replay(&built, "kill-switch", steps).await;
    assert!(failures.is_empty(), "{failures:?}");
    scenario["settings"]["AUTH_MFA_ENABLED"] = Value::Bool(false);
    let off: UserAuthService<User> = build(&scenario, &root).await.service;
    let app: Router = register_exception_handlers(
        make_auth_router(off.clone(), built.db.clone(), AuthRouterOptions::default()),
        ExceptionHandlerOptions::default(),
    );
    let user: contract_user::Model = User::find()
        .one(&built.db)
        .await
        .expect("query")
        .expect("user");
    assert!(built.service.is_mfa_enrolled(&user));
    assert!(!off.is_mfa_enrolled(&user));
    let (status, _, _, body) = answer(
        send(
            &app,
            &json!({"method": "POST", "path": "/auth/login", "json": {"email": user.email, "password": root["password"]}}),
        )
        .await,
    )
    .await;
    assert_eq!(status, 200);
    assert!(body.contains("\"mfa_required\":false"), "{body}");
    let (status, _, _, _) = answer(
        send(
            &app,
            &json!({"method": "POST", "path": "/auth/mfa/verify", "json": {"mfa_token": "x", "code": "123456"}}),
        )
        .await,
    )
    .await;
    assert_eq!(status, 404);
}

/// A second enrollment before confirming replaces the recovery codes of
/// the first, as Python's `mfa_enroll` deletes them: ten rows, none of
/// them the first batch.
#[tokio::test]
async fn enrolling_again_replaces_the_recovery_codes() {
    let root: Value = serde_json::from_str(FIXTURES).expect("fixture is valid JSON");
    let scenario: &Value = &root["scenarios"][1];
    let built: Scenario = build(scenario, &root).await;
    let steps: &[Value] = &scenario["steps"].as_array().expect("steps")[..3];
    let (failures, _, _) = replay(&built, "re-enroll", steps).await;
    assert!(failures.is_empty(), "{failures:?}");
    let user: contract_user::Model = User::find()
        .one(&built.db)
        .await
        .expect("query")
        .expect("user");
    let mut session: AuthSession = AuthSession::new(built.db.clone());
    let (_, _, codes): (String, String, Vec<String>) = built
        .service
        .mfa_enroll(&mut session, &user)
        .await
        .expect("enrolls again");
    session.commit().await.expect("commits");
    let stored: Vec<user_recovery_code_model::Model> = user_recovery_code_model::Entity::find()
        .all(&built.db)
        .await
        .expect("query");
    assert_eq!(stored.len(), codes.len());
    assert!(stored.iter().all(|row| {
        codes
            .iter()
            .any(|code| hash_opaque_token(code) == row.code_hash)
    }));
}

/// A pending `mfa_token` of an account deactivated after step one is
/// refused as `invalid MFA token`, as in Python; the same token and code
/// pass once the account is active again.
#[tokio::test]
async fn an_inactive_account_cannot_finish_the_challenge() {
    let root: Value = serde_json::from_str(FIXTURES).expect("fixture is valid JSON");
    let scenario: &Value = &root["scenarios"][1];
    let built: Scenario = build(scenario, &root).await;
    let steps: &[Value] = &scenario["steps"].as_array().expect("steps")[..4];
    let (failures, _, _) = replay(&built, "inactive", steps).await;
    assert!(failures.is_empty(), "{failures:?}");
    let user: contract_user::Model = User::find()
        .one(&built.db)
        .await
        .expect("query")
        .expect("user");
    let token: String = built.service.issue_mfa_token(&user, None);
    built
        .db
        .execute_unprepared("UPDATE mfa_users SET is_active = 0")
        .await
        .expect("deactivates");
    let mut session: AuthSession = AuthSession::new(built.db.clone());
    let error: AppError = built
        .service
        .mfa_verify(&mut session, &token, "token-2", MfaVerifyOptions::default())
        .await
        .expect_err("inactive account");
    drop(session);
    assert_eq!(
        refusal(&error),
        json!({"status": 401, "code": "UNAUTHORIZED", "message": "invalid MFA token"})
    );
    built
        .db
        .execute_unprepared("UPDATE mfa_users SET is_active = 1")
        .await
        .expect("reactivates");
    let mut session: AuthSession = AuthSession::new(built.db.clone());
    built
        .service
        .mfa_verify(&mut session, &token, "token-2", MfaVerifyOptions::default())
        .await
        .expect("active account");
}
