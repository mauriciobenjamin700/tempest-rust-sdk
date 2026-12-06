//! Contract tests: the passkey routes of `make_auth_router`, the
//! `WebAuthnService` behind them and `revoke_user_passkeys` answer as the
//! Python SDK does.
//!
//! `tests/fixtures/auth_webauthn.json` is recorded by
//! `scripts/python_auth_webauthn_fixtures.py` from a real FastAPI app with
//! `AUTH_WEBAUTHN_ENABLED` on SQLite in memory, driven by a deterministic
//! fake authenticator (fixed P-256, Ed25519 and RSA keys, fixed credential
//! ids, challenge `n` made of the byte `n`). Each scenario is rebuilt here
//! with the same settings, one clock moved by the same `advance`, the same
//! ids, tokens and challenges, and the very requests Python received; every
//! HTTP step compares the status, the `Set-Cookie` headers and the raw body,
//! every service call its result, and each scenario ends comparing the user,
//! refresh-token and credential rows. The one difference allowed is D11's:
//! the registration options offer only the algorithms this crate verifies.
#![cfg(all(
    feature = "auth",
    feature = "api",
    feature = "sqlite",
    feature = "settings",
    feature = "mfa",
    feature = "webauthn"
))]

#[cfg(feature = "cache")]
mod redis_support;

use std::fmt::Write;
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
use sha2::{Digest, Sha256};
use tempest_rust_sdk::api::{ExceptionHandlerOptions, register_exception_handlers};
use tempest_rust_sdk::auth::router::{AuthRouterOptions, LoginThrottleOption, make_auth_router};
use tempest_rust_sdk::auth::service::{AuthSession, UserAuthService, UserAuthServiceOptions};
use tempest_rust_sdk::auth::webauthn::{
    COSE_EDDSA, COSE_ES256, COSE_RS256, CeremonyState, MemoryWebAuthnChallengeStore,
    SUPPORTED_ALGORITHMS, WebAuthnChallengeStore, WebAuthnConfigError, WebAuthnService,
    WebAuthnServiceOptions,
};
use tempest_rust_sdk::auth::{PasswordUtils, hash_opaque_token};
use tempest_rust_sdk::db::{
    AsyncDatabaseManager, DatabaseOptions, user_recovery_code_model, user_refresh_token_model,
    user_token_model, user_webauthn_credential_model,
};
use tempest_rust_sdk::settings::{AuthSettings, BaseAppSettings, JwtSettings, SettingsSources};
use tempest_rust_sdk::throttle::{
    AttemptThrottle, AttemptThrottleOptions, InMemoryThrottleBackend,
};
use tower::ServiceExt;

const FIXTURES: &str = include_str!("fixtures/auth_webauthn.json");

/// The `provisioning_qr` Python draws with `segno` (D21: not ported).
const QR_PREFIX: &str = "\"provisioning_qr\":\"data:image/svg+xml;base64,";

/// The Redis database of the challenge-store test (D35 reserved it).
#[cfg(feature = "cache")]
const STORE_DB: u8 = 11;

mod contract_user {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "WebAuthnContractUser", user, mfa)]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "webauthn_users")]
    pub struct Model {
        pub name: Option<String>,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

type User = contract_user::Entity;

fn fixtures() -> Value {
    serde_json::from_str(FIXTURES).expect("fixture JSON")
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

fn bcrypt_marker(hash: &str) -> Value {
    Value::from(if hash.starts_with("$2") {
        "<bcrypt>"
    } else {
        hash
    })
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().fold(String::new(), |mut out, byte| {
        let _ = write!(out, "{byte:02x}");
        out
    })
}

/// Every `created_at` / `updated_at` value replaced by `<ts>`, as the
/// recorder writes them.
fn canonical_body(text: &str) -> String {
    let mut text: String = text.to_owned();
    for field in ["created_at", "updated_at"] {
        let marker: String = format!("\"{field}\":\"");
        let mut from: usize = 0;
        while let Some(found) = text[from..].find(&marker) {
            let value_start: usize = from + found + marker.len();
            let end: usize = value_start + text[value_start..].find('"').expect("closing quote");
            text.replace_range(value_start..end, "<ts>");
            from = value_start + "<ts>".len();
        }
    }
    text
}

/// The `pubKeyCredParams` this crate offers (D11): Python's list, minus
/// the algorithms only `cryptography` verifies.
fn rust_algorithms() -> String {
    let params: Vec<Value> = SUPPORTED_ALGORITHMS
        .iter()
        .map(|alg| json!({"type": "public-key", "alg": alg}))
        .collect();
    format!(
        "\"pubKeyCredParams\":{}",
        serde_json::to_string(&params).expect("json")
    )
}

/// Python's body with the `segno` QR code of `/mfa/enroll` replaced by
/// Rust's `null` (D21: not ported).
fn without_qr(python: &str) -> String {
    let Some(start) = python.find(QR_PREFIX) else {
        return python.to_owned();
    };
    let value_start: usize = start + "\"provisioning_qr\":".len();
    let end: usize = value_start + 1 + python[value_start + 1..].find('"').expect("closing quote");
    let mut body: String = python.to_owned();
    body.replace_range(value_start..=end, "null");
    body
}

/// Python's body with its `pubKeyCredParams` swapped for Rust's, and
/// whether it had one.
fn with_rust_algorithms(python: &str) -> (String, bool) {
    let marker: &str = "\"pubKeyCredParams\":[";
    let Some(start) = python.find(marker) else {
        return (python.to_owned(), false);
    };
    let end: usize = start + python[start..].find(']').expect("closing bracket") + 1;
    let mut body: String = python.to_owned();
    body.replace_range(start..end, &rust_algorithms());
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
        schema.create_table_from_entity(user_webauthn_credential_model::Entity),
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
                "hashed_password": bcrypt_marker(&user.hashed_password),
                "last_login_at": canonical_datetime(user.last_login_at),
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
    let credentials: Vec<Value> = user_webauthn_credential_model::Entity::find()
        .order_by_asc(user_webauthn_credential_model::Column::Id)
        .all(db)
        .await
        .expect("credentials")
        .into_iter()
        .map(|record| {
            json!({
                "id": record.id.to_string(),
                "user_id": record.user_id.to_string(),
                "credential_id": hex(&record.credential_id),
                "credential_data": hex(&record.credential_data),
                "sign_count": record.sign_count,
                "name": record.name,
                "transports": record.transports,
                "aaguid": record.aaguid,
                "backed_up": record.backed_up,
                "last_used_at": canonical_datetime(record.last_used_at),
                "is_active": record.is_active,
                "created_at": "<ts>",
                "updated_at": "<ts>",
            })
        })
        .collect();
    json!({
        "users": users,
        "user_refresh_tokens": refresh,
        "user_webauthn_credentials": credentials,
    })
}

struct Scenario {
    app: Router,
    db: DatabaseConnection,
    service: UserAuthService<User>,
    now: Arc<Mutex<DateTime<Utc>>>,
}

impl Scenario {
    fn advance(&self, seconds: i64) {
        let mut now = self.now.lock().unwrap_or_else(PoisonError::into_inner);
        *now += TimeDelta::seconds(seconds);
    }
}

fn fixed_now(root: &Value) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(root["fixed_now"].as_str().expect("now"))
        .expect("rfc3339")
        .with_timezone(&Utc)
}

/// The service of a scenario: one clock, ids and tokens counted from one,
/// the recorded TOTP secrets.
fn service(
    settings: &Value,
    root: &Value,
    db: &DatabaseConnection,
    now: &Arc<Mutex<DateTime<Utc>>>,
) -> UserAuthService<User> {
    let clock: Arc<Mutex<DateTime<Utc>>> = Arc::clone(now);
    let secrets: Vec<String> = root["secrets"]
        .as_array()
        .expect("secrets")
        .iter()
        .map(|secret| secret.as_str().expect("secret").to_owned())
        .collect();
    let drawn: Arc<AtomicUsize> = Arc::new(AtomicUsize::new(0));
    let ids: Arc<AtomicU64> = Arc::new(AtomicU64::new(0));
    let tokens: Arc<AtomicU64> = Arc::new(AtomicU64::new(0));
    UserAuthService::new(
        AuthSettings::load_from(settings_sources(settings.as_object().expect("settings")))
            .expect("auth settings"),
        JwtSettings::load_from(settings_sources(root["jwt"].as_object().expect("jwt")))
            .expect("jwt settings"),
        UserAuthServiceOptions {
            passwords: PasswordUtils::new(4, true),
            db: Some(db.clone()),
            refresh_tokens: true,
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
    .expect("service")
}

/// The passkey options of a scenario: the in-memory store on the scenario
/// clock, challenge `n` made of the byte `n`, handle `challenge-<n>`.
fn passkey_options(now: &Arc<Mutex<DateTime<Utc>>>) -> WebAuthnServiceOptions {
    let clock: Arc<Mutex<DateTime<Utc>>> = Arc::clone(now);
    let challenges: Arc<AtomicU64> = Arc::new(AtomicU64::new(0));
    let handles: Arc<AtomicU64> = Arc::new(AtomicU64::new(0));
    #[expect(
        clippy::cast_precision_loss,
        reason = "a timestamp in seconds is far below 2^52"
    )]
    let monotonic = move || {
        clock
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .timestamp() as f64
    };
    WebAuthnServiceOptions {
        challenge_store: Some(Arc::new(MemoryWebAuthnChallengeStore::with_clock(
            Arc::new(monotonic),
        ))),
        challenge_factory: Arc::new(move || {
            let byte: u8 = u8::try_from(challenges.fetch_add(1, Ordering::SeqCst) + 1)
                .expect("fewer than 256 challenges");
            vec![byte; 32]
        }),
        challenge_id_factory: Arc::new(move || {
            format!("challenge-{}", handles.fetch_add(1, Ordering::SeqCst) + 1)
        }),
    }
}

async fn build(scenario: &Value, root: &Value) -> Scenario {
    let now: Arc<Mutex<DateTime<Utc>>> = Arc::new(Mutex::new(fixed_now(root)));
    let db: DatabaseConnection = database().await;
    let service: UserAuthService<User> = service(&scenario["settings"], root, &db, &now);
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
            mfa_throttle: Some(throttle),
            webauthn: Some(passkey_options(&now)),
            ..AuthRouterOptions::default()
        },
    );
    Scenario {
        app: register_exception_handlers(router, ExceptionHandlerOptions::default()),
        db,
        service,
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

/// Status, `Set-Cookie` and canonical body of a response.
async fn answer(response: Response) -> (u16, Value, String) {
    let status: u16 = response.status().as_u16();
    let set_cookie: Vec<Value> = response
        .headers()
        .get_all("set-cookie")
        .iter()
        .map(|value| Value::from(value.to_str().expect("ascii")))
        .collect();
    let bytes = to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("body");
    let body: String = canonical_body(std::str::from_utf8(&bytes).expect("utf-8"));
    (status, Value::from(set_cookie), body)
}

/// Run one recorded service call: `(result, error)`.
async fn call(built: &Scenario, step: &Value) -> (Value, Value) {
    assert_eq!(step["call"], "revoke_user_passkeys", "unknown call");
    let user: contract_user::Model = User::find()
        .filter(contract_user::Column::Email.eq(step["email"].as_str().expect("email")))
        .one(&built.db)
        .await
        .expect("query")
        .expect("user");
    let mut session: AuthSession = AuthSession::new(built.db.clone());
    match built
        .service
        .revoke_user_passkeys(&mut session, user.id)
        .await
    {
        Ok(revoked) => {
            session.commit().await.expect("commits");
            (Value::from(revoked), Value::Null)
        }
        Err(error) => (Value::Null, Value::from(error.code)),
    }
}

/// What a replay found: the mismatches, the HTTP statuses Rust answered
/// and how many bodies carried the registration algorithms.
struct Replay {
    failures: Vec<String>,
    statuses: Vec<u16>,
    algorithm_lists: usize,
}

async fn replay(built: &Scenario, name: &str, steps: &[Value]) -> Replay {
    let mut outcome: Replay = Replay {
        failures: Vec::new(),
        statuses: Vec::new(),
        algorithm_lists: 0,
    };
    for (index, step) in steps.iter().enumerate() {
        built.advance(step["advance"].as_i64().expect("advance"));
        if let Some(sql) = step["sql"].as_str() {
            built.db.execute_unprepared(sql).await.expect("sql");
            continue;
        }
        if step.get("call").is_some() {
            let (result, error): (Value, Value) = call(built, step).await;
            if result != step["result"] || error != step["error"] {
                outcome.failures.push(format!(
                    "{name} #{index} call\n  rust:   {result} {error}\n  python: {} {}",
                    step["result"], step["error"]
                ));
            }
            continue;
        }
        let (status, set_cookie, body) = answer(send(&built.app, &step["request"]).await).await;
        outcome.statuses.push(status);
        let (expected, had_algorithms): (String, bool) =
            with_rust_algorithms(&without_qr(step["body"].as_str().expect("body")));
        outcome.algorithm_lists += usize::from(had_algorithms);
        let label: String = format!(
            "{name} #{index} {} {}",
            step["request"]["method"], step["request"]["path"]
        );
        if status != step["status"] {
            outcome
                .failures
                .push(format!("{label}: status {status} != {}", step["status"]));
        }
        if body != expected {
            outcome.failures.push(format!(
                "{label}: body\n  rust:   {body}\n  python: {expected}"
            ));
        }
        if set_cookie != step["set_cookie"] {
            outcome.failures.push(format!(
                "{label}: set-cookie\n  rust:   {set_cookie}\n  python: {}",
                step["set_cookie"]
            ));
        }
    }
    outcome
}

#[tokio::test]
async fn every_scenario_answers_and_stores_as_python_does() {
    let root: Value = fixtures();
    let scenarios: &Vec<Value> = root["scenarios"].as_array().expect("scenarios");
    assert_eq!(scenarios.len(), 3);
    let mut failures: Vec<String> = Vec::new();
    let mut steps: usize = 0;
    let mut algorithm_lists: usize = 0;
    let mut seen: std::collections::BTreeSet<u16> = std::collections::BTreeSet::new();
    for scenario in scenarios {
        let name: &str = scenario["name"].as_str().expect("name");
        let built: Scenario = build(scenario, &root).await;
        let recorded: &Vec<Value> = scenario["steps"].as_array().expect("steps");
        steps += recorded.len();
        let outcome: Replay = replay(&built, name, recorded).await;
        failures.extend(outcome.failures);
        seen.extend(outcome.statuses);
        algorithm_lists += outcome.algorithm_lists;
        let stored: Value = rows(&built.db).await;
        if stored != scenario["rows"] {
            failures.push(format!(
                "{name}: rows\n  rust:   {stored}\n  python: {}",
                scenario["rows"]
            ));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
    assert_eq!(steps, 110);
    assert!(
        algorithm_lists >= 4,
        "{algorithm_lists} registration options"
    );
    for status in [200, 204, 401, 404, 422, 429] {
        assert!(
            seen.contains(&status),
            "no step answered {status}: {seen:?}"
        );
    }
}

#[test]
fn the_registration_options_offer_only_what_this_crate_verifies() {
    let root: Value = fixtures();
    let body: &str = root["scenarios"][0]["steps"]
        .as_array()
        .expect("steps")
        .iter()
        .filter_map(|step| step["body"].as_str())
        .find(|body| body.contains("pubKeyCredParams"))
        .expect("a registration begin");
    let options: Value = serde_json::from_str(body).expect("json");
    let python: Vec<i64> = options["options"]["publicKey"]["pubKeyCredParams"]
        .as_array()
        .expect("params")
        .iter()
        .map(|param| param["alg"].as_i64().expect("alg"))
        .collect();
    assert_eq!(
        python,
        [-7, -8, -35, -36, -37, -257, -47, -48, -49, -50],
        "Python offers every algorithm `cryptography` verifies"
    );
    assert_eq!(SUPPORTED_ALGORITHMS, [COSE_ES256, COSE_EDDSA, COSE_RS256]);
    let kept: Vec<i64> = python
        .into_iter()
        .filter(|alg| SUPPORTED_ALGORITHMS.contains(alg))
        .collect();
    assert_eq!(kept, SUPPORTED_ALGORITHMS, "same order as fido2's list");
}

/// A CBOR head: major type and argument, shortest form.
fn cbor_head(major: u8, value: u64) -> Vec<u8> {
    let major: u8 = major << 5;
    match value {
        0..=23 => vec![major | u8::try_from(value).expect("small")],
        24..=255 => vec![major | 0x18, u8::try_from(value).expect("byte")],
        _ => {
            let mut out: Vec<u8> = vec![major | 0x19];
            out.extend_from_slice(&u16::try_from(value).expect("u16").to_be_bytes());
            out
        }
    }
}

fn cbor_bytes(bytes: &[u8]) -> Vec<u8> {
    let mut out: Vec<u8> = cbor_head(2, bytes.len() as u64);
    out.extend_from_slice(bytes);
    out
}

fn cbor_text(text: &str) -> Vec<u8> {
    let mut out: Vec<u8> = cbor_head(3, text.len() as u64);
    out.extend_from_slice(text.as_bytes());
    out
}

fn b64url(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out: String = String::new();
    for chunk in bytes.chunks(3) {
        let mut group: [u8; 3] = [0; 3];
        group[..chunk.len()].copy_from_slice(chunk);
        let bits: u32 = u32::from_be_bytes([0, group[0], group[1], group[2]]);
        for index in 0..=chunk.len() {
            let sextet: usize =
                usize::try_from((bits >> (18 - 6 * index)) & 0x3f).expect("six bits");
            out.push(char::from(ALPHABET[sextet]));
        }
    }
    out
}

/// A `none` attestation of an `ES384` (`-35`) key on P-384 for
/// `challenge`, from `https://example.com`.
fn es384_registration(challenge: &str) -> Value {
    let mut key: Vec<u8> = vec![0xa5];
    key.extend([0x01, 0x02]);
    key.extend([0x03, 0x38, 0x22]);
    key.extend([0x20, 0x02]);
    key.push(0x21);
    key.extend(cbor_bytes(&[0x11; 48]));
    key.push(0x22);
    key.extend(cbor_bytes(&[0x22; 48]));
    let credential_id: [u8; 16] = [0x35; 16];
    let mut auth_data: Vec<u8> = Sha256::digest(b"example.com").to_vec();
    auth_data.push(0x41);
    auth_data.extend([0, 0, 0, 0]);
    auth_data.extend([0; 16]);
    auth_data.extend(16u16.to_be_bytes());
    auth_data.extend(credential_id);
    auth_data.extend(key);
    let mut attestation: Vec<u8> = vec![0xa3];
    attestation.extend(cbor_text("fmt"));
    attestation.extend(cbor_text("none"));
    attestation.extend(cbor_text("attStmt"));
    attestation.push(0xa0);
    attestation.extend(cbor_text("authData"));
    attestation.extend(cbor_bytes(&auth_data));
    let client_data: String = format!(
        "{{\"type\":\"webauthn.create\",\"challenge\":\"{challenge}\",\"origin\":\"https://example.com\"}}"
    );
    json!({
        "id": b64url(&credential_id),
        "rawId": b64url(&credential_id),
        "type": "public-key",
        "response": {
            "clientDataJSON": b64url(client_data.as_bytes()),
            "attestationObject": b64url(&attestation),
        },
    })
}

/// D11: `fido2` stores a key of any algorithm `cryptography` knows and only
/// fails at login if it cannot verify it; this crate verifies three, so it
/// refuses the rest at registration, where the user can still pick another
/// authenticator.
#[tokio::test]
async fn a_key_this_crate_cannot_verify_is_refused_at_registration() {
    let root: Value = fixtures();
    let scenario: &Value = &root["scenarios"][0];
    let built: Scenario = build(scenario, &root).await;
    let (_, _, signup) = answer(
        send(
            &built.app,
            &json!({"method": "POST", "path": "/auth/signup",
                    "json": {"email": "eve@example.com", "password": root["password"]}}),
        )
        .await,
    )
    .await;
    let signup: Value = serde_json::from_str(&signup).expect("json");
    let bearer: &str = signup["access_token"].as_str().expect("token");
    let (status, _, begun) = answer(
        send(
            &built.app,
            &json!({"method": "POST", "path": "/auth/webauthn/register/begin", "bearer": bearer,
                    "json": {"current_password": root["password"]}}),
        )
        .await,
    )
    .await;
    assert_eq!(status, 200, "{begun}");
    let begun: Value = serde_json::from_str(&begun).expect("json");
    let challenge: &str = begun["options"]["publicKey"]["challenge"]
        .as_str()
        .expect("challenge");
    let (status, _, body) = answer(
        send(
            &built.app,
            &json!({"method": "POST", "path": "/auth/webauthn/register/complete", "bearer": bearer,
                    "json": {"challenge_id": begun["challenge_id"],
                             "credential": es384_registration(challenge)}}),
        )
        .await,
    )
    .await;
    assert_eq!(status, 401);
    assert_eq!(
        body,
        r#"{"detail":"invalid WebAuthn registration","code":"UNAUTHORIZED","details":{}}"#
    );
    assert_eq!(
        rows(&built.db).await["user_webauthn_credentials"],
        json!([])
    );
}

#[tokio::test]
async fn an_empty_relying_party_id_is_refused_at_construction() {
    let root: Value = fixtures();
    let now: Arc<Mutex<DateTime<Utc>>> = Arc::new(Mutex::new(fixed_now(&root)));
    let db: DatabaseConnection = database().await;
    let service: UserAuthService<User> =
        service(&json!({"AUTH_WEBAUTHN_ENABLED": true}), &root, &db, &now);
    let refused: WebAuthnConfigError =
        WebAuthnService::new(service.clone(), WebAuthnServiceOptions::default())
            .expect_err("no RP id");
    assert!(
        refused
            .to_string()
            .starts_with("AUTH_WEBAUTHN_RP_ID must be set")
    );
    assert!(!service.webauthn_credentials_enabled());
}

#[test]
#[should_panic(
    expected = "AUTH_WEBAUTHN_ENABLED=True requires a configured WebAuthnServiceOptions"
)]
fn the_router_refuses_passkeys_switched_on_without_options() {
    let root: Value = fixtures();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    let (db, service) = runtime.block_on(async {
        let now: Arc<Mutex<DateTime<Utc>>> = Arc::new(Mutex::new(fixed_now(&root)));
        let db: DatabaseConnection = database().await;
        let service: UserAuthService<User> =
            service(&root["scenarios"][0]["settings"], &root, &db, &now);
        (db, service)
    });
    let _ = make_auth_router(service, db, AuthRouterOptions::default());
}

/// Without a `WebAuthnService` the credential table is not touched (Python's
/// `webauthn_credential_model=None`); building one turns the delete on, and
/// a rollback brings the rows back.
#[tokio::test]
async fn revoking_passkeys_deletes_in_the_session_only_once_wired() {
    let root: Value = fixtures();
    let scenario: &Value = &root["scenarios"][0];
    let built: Scenario = build(scenario, &root).await;
    replay(
        &built,
        "setup",
        scenario["steps"].as_array().expect("steps"),
    )
    .await;
    let owner: uuid::Uuid = uuid::Uuid::from_u128(1);
    let before: usize = rows(&built.db).await["user_webauthn_credentials"]
        .as_array()
        .expect("rows")
        .len();
    assert!(before > 0);
    let mut session: AuthSession = AuthSession::new(built.db.clone());
    let revoked: u64 = built
        .service
        .revoke_user_passkeys(&mut session, owner)
        .await
        .expect("revokes");
    assert_eq!(usize::try_from(revoked).expect("count"), before);
    drop(session);
    assert_eq!(
        rows(&built.db).await["user_webauthn_credentials"]
            .as_array()
            .expect("rows")
            .len(),
        before,
        "an uncommitted session rolls the delete back"
    );
    let now: Arc<Mutex<DateTime<Utc>>> = Arc::new(Mutex::new(fixed_now(&root)));
    let unwired: UserAuthService<User> = service(&scenario["settings"], &root, &built.db, &now);
    let mut session: AuthSession = AuthSession::new(built.db.clone());
    assert_eq!(
        unwired
            .revoke_user_passkeys(&mut session, owner)
            .await
            .expect("revokes"),
        0
    );
}

#[tokio::test]
async fn the_memory_store_is_single_use_and_expires() {
    let clock: Arc<Mutex<f64>> = Arc::new(Mutex::new(100.0));
    let reader: Arc<Mutex<f64>> = Arc::clone(&clock);
    let store: MemoryWebAuthnChallengeStore =
        MemoryWebAuthnChallengeStore::with_clock(Arc::new(move || {
            *reader.lock().unwrap_or_else(PoisonError::into_inner)
        }));
    let mut state: CeremonyState = Map::new();
    state.insert("challenge".to_owned(), Value::from("abc"));
    store.put("one", state.clone(), 60).await.expect("put");
    store.put("two", state.clone(), 60).await.expect("put");
    assert_eq!(store.pop("one").await.expect("pop"), Some(state.clone()));
    assert_eq!(store.pop("one").await.expect("pop"), None);
    *clock.lock().unwrap_or_else(PoisonError::into_inner) = 160.0;
    assert_eq!(store.pop("two").await.expect("pop"), None, "expires at ttl");
}

#[cfg(feature = "cache")]
#[tokio::test]
async fn the_redis_store_writes_what_python_writes() {
    use tempest_rust_sdk::auth::webauthn::RedisWebAuthnChallengeStore;
    use tempest_rust_sdk::cache::{AsyncRedisManager, redis};

    let root: Value = fixtures();
    let recorded: &Value = &root["redis_store"];
    let commands: &Vec<Value> = recorded["commands"].as_array().expect("commands");
    assert_eq!(commands[0][0], "SET");
    let key: &str = commands[0][1].as_str().expect("key");
    redis_support::flush(STORE_DB).await;
    let manager: AsyncRedisManager = AsyncRedisManager::new(redis_support::redis_url(STORE_DB));
    manager.connect().await.expect("connects");
    let store: RedisWebAuthnChallengeStore =
        RedisWebAuthnChallengeStore::new(manager.client_proxy(), "passkeys");
    let challenge_id: &str = recorded["challenge_id"].as_str().expect("id");
    let state: CeremonyState = recorded["state"].as_object().expect("state").clone();
    store
        .put(challenge_id, state, recorded["ttl"].as_i64().expect("ttl"))
        .await
        .expect("put");
    let mut connection = redis_support::raw(STORE_DB).await;
    let stored: String = redis::cmd("GET")
        .arg(key)
        .query_async(&mut connection)
        .await
        .expect("GET");
    assert_eq!(stored, commands[0][2].as_str().expect("value"));
    let ttl: i64 = redis::cmd("TTL")
        .arg(key)
        .query_async(&mut connection)
        .await
        .expect("TTL");
    assert!((1..=recorded["ttl"].as_i64().expect("ttl")).contains(&ttl));
    let first: Option<CeremonyState> = store.pop(challenge_id).await.expect("pop");
    assert_eq!(
        first.map(Value::Object),
        Some(recorded["first_pop"].clone())
    );
    let second: Option<CeremonyState> = store.pop(challenge_id).await.expect("pop");
    assert_eq!(
        second.map_or(Value::Null, Value::Object),
        recorded["second_pop"]
    );
    redis_support::flush(STORE_DB).await;
}

/// Every assertion Python accepted, with one byte of its signature changed,
/// is refused: the signature check of each key type (P-256, Ed25519, RSA) is
/// what decides, not the steps around it.
#[tokio::test]
async fn a_tampered_signature_is_refused_for_every_key_type() {
    let root: Value = fixtures();
    let scenario: &Value = &root["scenarios"][0];
    let steps: &Vec<Value> = scenario["steps"].as_array().expect("steps");
    let accepted: Vec<usize> = steps
        .iter()
        .enumerate()
        .filter(|(_, step)| {
            step["status"] == 200
                && step["request"]["path"] == "/auth/webauthn/authenticate/complete"
        })
        .map(|(index, _)| index)
        .collect();
    let mut keys: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    for index in accepted {
        let built: Scenario = build(scenario, &root).await;
        replay(&built, "prefix", &steps[..index]).await;
        built.advance(steps[index]["advance"].as_i64().expect("advance"));
        let mut request: Value = steps[index]["request"].clone();
        keys.insert(
            request["json"]["credential"]["id"]
                .as_str()
                .expect("id")
                .to_owned(),
        );
        let signature: &mut Value = &mut request["json"]["credential"]["response"]["signature"];
        let mut text: String = signature.as_str().expect("signature").to_owned();
        let first: char = text.remove(0);
        text.insert(0, if first == 'A' { 'B' } else { 'A' });
        *signature = Value::from(text);
        let (status, _, body) = answer(send(&built.app, &request).await).await;
        assert_eq!(status, 401, "step {index}: {body}");
        assert!(
            body.contains("invalid WebAuthn assertion"),
            "step {index}: {body}"
        );
    }
    assert_eq!(keys.len(), 3, "P-256, Ed25519 and RSA: {keys:?}");
}
