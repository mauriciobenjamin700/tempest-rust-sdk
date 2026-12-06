//! Contract tests: the session router, middleware, extractors and stores
//! answer as Python's `tempest_fastapi_sdk.sessions`, and the Redis store
//! leaves the same keys, values and TTLs behind.
//!
//! `tests/fixtures/sessions.json` is recorded by
//! `scripts/python_sessions_fixtures.py`: a FastAPI app driven step by step
//! on a scripted clock and scripted session ids. The axum app below has the
//! same routes; every step compares status, `Set-Cookie`, `Content-Type`,
//! `Location`, `WWW-Authenticate`, the raw body and, for the Redis store,
//! the dump of the disposable Redis (D27).

#![cfg(feature = "sessions")]

mod redis_support;

use std::fmt::Write;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock};

use axum::body::{Body, to_bytes};
use axum::extract::{ConnectInfo, Request};
use axum::http::{HeaderMap, HeaderValue};
use axum::response::Json;
use axum::routing::{get, post};
use axum::{Extension, Router};
use chrono::{DateTime, TimeDelta, Utc};
use serde_json::{Value, json};
use tempest_rust_sdk::api::{ExceptionHandlerOptions, register_exception_handlers};
use tempest_rust_sdk::auth::PasswordUtils;
use tempest_rust_sdk::authz::AuthUser;
use tempest_rust_sdk::cache::AsyncRedisManager;
use tempest_rust_sdk::core::BoxFuture;
use tempest_rust_sdk::schemas::input::Schema;
use tempest_rust_sdk::sessions::{
    CurrentSession, MemorySessionStore, RedisSessionStore, RedisSessionStoreOptions,
    STATIC_CREDENTIAL_NAMESPACE, SessionAuth, SessionAuthenticator, SessionDependency,
    SessionLoginSchema, SessionLoginUser, SessionMiddleware, SessionRouterOptions, SessionStore,
    SessionUser, SessionUserAuth, SessionUserLoader, StaticCredentialAuthenticator, UtcClock,
    make_session_router, redirect_to, redirect_to_login,
};
use tempest_rust_sdk::settings::{BaseAppSettings, SessionSettings, SettingsSources};
use tempest_rust_sdk::{AppError, ValidateError, parse_utc};
use tower::ServiceExt;
use uuid::Uuid;

use redis_support::{dump, flush, redis_url};

const FIXTURES: &str = include_str!("fixtures/sessions.json");

static FIXTURE: LazyLock<Value> =
    LazyLock::new(|| serde_json::from_str(FIXTURES).expect("valid JSON"));

const SLIDING_DB: u8 = 9;
const FIXED_DB: u8 = 10;

#[derive(Debug, Clone)]
struct Account {
    id: Uuid,
    email: String,
    is_active: bool,
}

impl AuthUser for Account {
    fn is_active(&self) -> bool {
        self.is_active
    }

    fn is_admin(&self) -> bool {
        false
    }
}

fn accounts() -> Vec<Account> {
    FIXTURE["users"]
        .as_array()
        .expect("users")
        .iter()
        .map(|user| Account {
            id: Uuid::parse_str(user["id"].as_str().expect("id")).expect("uuid"),
            email: user["email"].as_str().expect("email").to_owned(),
            is_active: user["is_active"].as_bool().expect("is_active"),
        })
        .collect()
}

struct Users {
    accounts: Vec<Account>,
    logins: AtomicUsize,
}

impl SessionUserLoader for Users {
    fn find_by_email<'a>(
        &'a self,
        email: &'a str,
    ) -> BoxFuture<'a, Result<Option<SessionLoginUser>, AppError>> {
        Box::pin(async move {
            Ok(self
                .accounts
                .iter()
                .find(|account| account.email == email)
                .map(|account| SessionLoginUser {
                    id: account.id,
                    hashed_password: FIXTURE["password_hash"].as_str().expect("hash").to_owned(),
                    is_active: account.is_active,
                }))
        })
    }

    fn record_login(
        &self,
        _user_id: Uuid,
        _at: DateTime<Utc>,
    ) -> BoxFuture<'_, Result<(), AppError>> {
        Box::pin(async move {
            self.logins.fetch_add(1, Ordering::SeqCst);
            Ok(())
        })
    }
}

fn start() -> DateTime<Utc> {
    parse_utc(FIXTURE["start"].as_str().expect("start")).expect("datetime")
}

fn settings(sliding: bool) -> SessionSettings {
    SessionSettings::load_from(
        SettingsSources::new()
            .without_env_file()
            .with_value("SESSION_TTL_SECONDS", 3600)
            .with_value("SESSION_SLIDING", sliding),
    )
    .expect("settings")
}

fn peer() -> SocketAddr {
    let peer: &Vec<Value> = FIXTURE["peer"].as_array().expect("peer");
    SocketAddr::new(
        peer[0].as_str().expect("host").parse().expect("ip"),
        u16::try_from(peer[1].as_u64().expect("port")).expect("port"),
    )
}

/// The scenario app: what `build_app` of the recorder mounts.
fn build_app(service: &SessionAuth) -> Router {
    let accounts: Arc<Vec<Account>> = Arc::new(accounts());
    let loader = move |user_id: Uuid| {
        let accounts: Arc<Vec<Account>> = Arc::clone(&accounts);
        async move {
            Ok::<Option<Account>, AppError>(
                accounts
                    .iter()
                    .find(|account| account.id == user_id)
                    .cloned(),
            )
        }
    };
    let account: SessionUserAuth<Account> = SessionUserAuth::new(service.clone(), loader.clone());
    let account_mfa: SessionUserAuth<Account> =
        SessionUserAuth::new(service.clone(), loader).require_mfa(true);
    let user_of = |session: &tempest_rust_sdk::sessions::Session| {
        Json(json!({"user_id": session.user_id.to_string()}))
    };
    let routes: Router = make_session_router(service.clone(), &SessionRouterOptions::default())
        .expect("user table")
        .route(
            "/page",
            get(move |CurrentSession(session): CurrentSession| async move { user_of(&session) })
                .layer(Extension(SessionDependency::new().on_missing(
                    redirect_to_login("/login", 303).expect("3xx"),
                ))),
        )
        .route(
            "/go",
            post(move |CurrentSession(session): CurrentSession| async move { user_of(&session) })
                .layer(Extension(
                    SessionDependency::new().on_missing(redirect_to("/login", 307).expect("3xx")),
                )),
        )
        .route(
            "/optional",
            get(|session: Option<CurrentSession>| async move {
                Json(json!({"user_id": session.map(|CurrentSession(session)| session.user_id.to_string())}))
            }),
        )
        .route(
            "/account",
            get(|SessionUser(user): SessionUser<Account>| async move {
                Json(json!({"email": user.email}))
            })
            .layer(Extension(account)),
        )
        .route(
            "/account/mfa",
            get(|SessionUser(user): SessionUser<Account>| async move {
                Json(json!({"email": user.email}))
            })
            .layer(Extension(account_mfa)),
        );
    register_exception_handlers(routes, ExceptionHandlerOptions::default())
        .layer(SessionMiddleware::new(service.clone()))
}

/// httpx's encoding of a request target: space and non-ASCII as `%XX`.
fn encode_target(path: &str) -> String {
    path.bytes().fold(String::new(), |mut text, byte| {
        if byte == b' ' || !byte.is_ascii() {
            let _ = write!(text, "%{byte:02X}");
        } else {
            text.push(char::from(byte));
        }
        text
    })
}

fn public_id(plaintext: &str) -> String {
    tempest_rust_sdk::auth::hash_opaque_token(plaintext)[..32].to_owned()
}

fn concrete_path(path: &str) -> String {
    let mut concrete: String = path.to_owned();
    while let Some(start) = concrete.find("{sid-") {
        let end: usize = start + concrete[start..].find('}').expect("closing brace");
        let id: String = public_id(&concrete[start + 1..end]);
        concrete.replace_range(start..=end, &id);
    }
    concrete
}

/// `Set-Cookie` values with a deletion's `expires` (the current instant)
/// checked and replaced by `<now>`, as the recorder does.
fn set_cookies(headers: &HeaderMap) -> Vec<Value> {
    headers
        .get_all("set-cookie")
        .iter()
        .map(|value| {
            let text: &str = value.to_str().expect("ASCII cookie");
            let Some(start) = text.find("expires=") else {
                return Value::from(text);
            };
            let end: usize = start + text[start..].find(';').expect("attribute end");
            let date: &str = &text[start + "expires=".len()..end];
            assert!(
                chrono::NaiveDateTime::parse_from_str(date, "%a, %d %b %Y %H:%M:%S GMT").is_ok(),
                "{date}"
            );
            Value::from(format!("{}expires=<now>{}", &text[..start], &text[end..]))
        })
        .collect()
}

async fn send(app: &Router, step: &Value) -> Value {
    let mut builder = Request::builder()
        .method(step["method"].as_str().expect("method"))
        .uri(encode_target(&concrete_path(
            step["path"].as_str().expect("path"),
        )));
    let user_agent: &str = step["user_agent"].as_str().unwrap_or("contract-test");
    let latin1: Vec<u8> = user_agent
        .chars()
        .map(|character| u8::try_from(u32::from(character)).expect("Latin-1"))
        .collect();
    builder = builder.header(
        "user-agent",
        HeaderValue::from_bytes(&latin1).expect("header"),
    );
    if let Some(cookie) = step["cookie"].as_str() {
        builder = builder.header("cookie", format!("tempest_session={cookie}"));
    }
    let body: Body = match step.get("json") {
        Some(payload) => {
            builder = builder.header("content-type", "application/json");
            Body::from(payload.to_string())
        }
        None => Body::empty(),
    };
    let mut request: Request = builder.body(body).expect("request");
    request.extensions_mut().insert(ConnectInfo(peer()));
    let response = app.clone().oneshot(request).await.expect("infallible");
    let status: u16 = response.status().as_u16();
    let cookies: Vec<Value> = set_cookies(response.headers());
    let mut headers: serde_json::Map<String, Value> = serde_json::Map::new();
    for name in ["content-type", "location", "www-authenticate"] {
        if let Some(value) = response.headers().get(name) {
            headers.insert(name.to_owned(), Value::from(value.to_str().expect("ASCII")));
        }
    }
    let bytes = to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("body");
    json!({
        "status": status,
        "set_cookie": cookies,
        "headers": headers,
        "body": String::from_utf8(bytes.to_vec()).expect("UTF-8"),
    })
}

/// The user index entries of a dump.
fn is_index(entry: &Value) -> bool {
    entry["key"]
        .as_str()
        .is_some_and(|key| key.starts_with("tempest:user:"))
}

/// Without `SESSION_SLIDING`, Python's `touch` shrinks the user index TTL
/// to the touched session's (D11): compare everything else, and check the
/// Rust index outlives every session it points at.
fn compare_fixed_dump(name: &str, rust: &Value, python: &Value, failures: &mut Vec<String>) {
    let strip = |dump: &Value| -> Vec<Value> {
        dump.as_array()
            .expect("dump")
            .iter()
            .map(|entry| {
                let mut entry: Value = entry.clone();
                if is_index(&entry) {
                    entry["ttl"] = Value::Null;
                }
                entry
            })
            .collect()
    };
    if strip(rust) != strip(python) {
        failures.push(format!("{name}: redis\n rust   {rust}\n python {python}"));
    }
    let entries: &Vec<Value> = rust.as_array().expect("dump");
    let longest: i64 = entries
        .iter()
        .filter(|entry| !is_index(entry))
        .filter_map(|entry| entry["ttl"].as_i64())
        .max()
        .unwrap_or(0);
    for index in entries.iter().filter(|entry| is_index(entry)) {
        if index["ttl"].as_i64().expect("ttl") < longest {
            failures.push(format!("{name}: index TTL below a live session: {rust}"));
        }
    }
}

async fn run_scenario(scenario: &Value) -> Vec<String> {
    let store_kind: &str = scenario["store"].as_str().expect("store");
    let sliding: bool = scenario["sliding"].as_bool().expect("sliding");
    let offset: Arc<AtomicI64> = Arc::new(AtomicI64::new(0));
    let reading: Arc<AtomicI64> = Arc::clone(&offset);
    let clock: UtcClock =
        Arc::new(move || start() + TimeDelta::seconds(reading.load(Ordering::SeqCst)));
    let counter: Arc<AtomicUsize> = Arc::new(AtomicUsize::new(0));
    let db: Option<u8> =
        (store_kind == "redis").then_some(if sliding { SLIDING_DB } else { FIXED_DB });
    let mut manager: Option<AsyncRedisManager> = None;
    let store: Arc<dyn SessionStore> = if let Some(db) = db {
        flush(db).await;
        let redis: AsyncRedisManager = AsyncRedisManager::new(redis_url(db));
        redis.connect().await.expect("Redis is up");
        let store =
            RedisSessionStore::new(redis.client_proxy(), RedisSessionStoreOptions::default())
                .with_clock(Arc::clone(&clock));
        manager = Some(redis);
        Arc::new(store)
    } else {
        Arc::new(MemorySessionStore::new().with_clock(Arc::clone(&clock)))
    };
    let users: Arc<Users> = Arc::new(Users {
        accounts: accounts(),
        logins: AtomicUsize::new(0),
    });
    let service: SessionAuth = SessionAuth::with_users(
        Arc::clone(&users) as Arc<dyn SessionUserLoader>,
        store,
        settings(sliding),
    )
    .with_passwords(PasswordUtils::new(4, true))
    .with_clock(clock)
    .with_id_generator(Arc::new(move || {
        format!("sid-{}", counter.fetch_add(1, Ordering::SeqCst) + 1)
    }));
    let app: Router = build_app(&service);
    let mut failures: Vec<String> = Vec::new();
    for step in scenario["steps"].as_array().expect("steps") {
        if let Some(seconds) = step["advance"].as_i64() {
            offset.fetch_add(seconds, Ordering::SeqCst);
            continue;
        }
        let name: String = step["name"]
            .as_str()
            .or_else(|| step["call"].as_str())
            .expect("name")
            .to_owned();
        if let Some(call) = step["call"].as_str() {
            let user_id: Uuid =
                Uuid::parse_str(step["user_id"].as_str().expect("user")).expect("uuid");
            let result: Value = if call == "revoke_all" {
                json!(service.revoke_all(user_id).await.expect("revoke_all"))
            } else {
                serde_json::to_value(service.list_sessions(user_id, None).await.expect("list"))
                    .expect("serializes")
            };
            if result != step["result"] {
                failures.push(format!("{name}: rust {result} python {}", step["result"]));
            }
        } else {
            let outcome: Value = send(&app, step).await;
            for field in ["status", "set_cookie", "headers", "body"] {
                if outcome[field] != step[field] {
                    failures.push(format!(
                        "{name}: {field}\n rust   {}\n python {}",
                        outcome[field], step[field]
                    ));
                }
            }
        }
        if let Some(db) = db {
            let rust: Value = dump(db).await;
            if sliding {
                if rust != step["redis"] {
                    failures.push(format!(
                        "{name}: redis\n rust   {rust}\n python {}",
                        step["redis"]
                    ));
                }
            } else {
                compare_fixed_dump(&name, &rust, &step["redis"], &mut failures);
            }
        }
    }
    if let Some(manager) = manager {
        manager.disconnect();
    }
    assert!(users.logins.load(Ordering::SeqCst) > 0);
    failures
}

#[tokio::test]
async fn every_scenario_matches_fastapi() {
    let mut failures: Vec<String> = Vec::new();
    let scenarios: &Vec<Value> = FIXTURE["scenarios"].as_array().expect("scenarios");
    assert_eq!(scenarios.len(), 3);
    for scenario in scenarios {
        for failure in run_scenario(scenario).await {
            failures.push(format!(
                "[{} sliding={}] {failure}",
                scenario["store"], scenario["sliding"]
            ));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// The Python store shrinks the user index to the TTL of the session it
/// touches: at "the expiry instant" without sliding the index has 1 s left
/// while a newer session of the same user has 2600 s, so after that second
/// `revoke_all` and the session list no longer see it. The Rust store only
/// grows the index TTL (D11).
#[test]
fn python_shrinks_the_user_index_below_a_live_session() {
    let fixed: &Value = &FIXTURE["scenarios"][1];
    assert_eq!(fixed["sliding"], false);
    let step: &Value = fixed["steps"]
        .as_array()
        .expect("steps")
        .iter()
        .find(|step| step["name"] == "at the expiry instant")
        .expect("step");
    let entries: &Vec<Value> = step["redis"].as_array().expect("dump");
    let index_ttl: i64 = entries.iter().find(|entry| is_index(entry)).expect("index")["ttl"]
        .as_i64()
        .expect("ttl");
    let longest: i64 = entries
        .iter()
        .filter(|entry| !is_index(entry))
        .filter_map(|entry| entry["ttl"].as_i64())
        .max()
        .expect("sessions");
    assert_eq!((index_ttl, longest), (1, 2600));
}

#[tokio::test]
async fn static_credential_matches_python() {
    let fixture: &Value = &FIXTURE["static_credential"];
    assert_eq!(
        STATIC_CREDENTIAL_NAMESPACE.to_string(),
        fixture["namespace"].as_str().expect("namespace")
    );
    for (name, expected) in fixture["derived"].as_object().expect("derived") {
        let derived: StaticCredentialAuthenticator =
            StaticCredentialAuthenticator::new(name, "x", None).expect("non-empty");
        assert_eq!(
            derived.user_id.to_string(),
            expected.as_str().expect("uuid")
        );
    }
    let explicit: Uuid =
        Uuid::parse_str(fixture["explicit"].as_str().expect("uuid")).expect("uuid");
    assert_eq!(
        StaticCredentialAuthenticator::new("root", "s3cret", Some(explicit))
            .expect("non-empty")
            .user_id,
        explicit
    );
    let root: StaticCredentialAuthenticator =
        StaticCredentialAuthenticator::new("root", "s3cret", None).expect("non-empty");
    for answer in fixture["answers"].as_array().expect("answers") {
        let outcome = root
            .authenticate(
                answer["username"].as_str().expect("username"),
                answer["password"].as_str().expect("password"),
            )
            .await;
        match outcome {
            Ok(user_id) => assert_eq!(user_id.to_string(), answer["user_id"].as_str().expect("id")),
            Err(error) => {
                assert_eq!(error.code, answer["error"].as_str().expect("code"));
                assert_eq!(error.message, answer["message"].as_str().expect("message"));
            }
        }
    }
    for refused in fixture["refused"].as_array().expect("refused") {
        let error = StaticCredentialAuthenticator::new(
            refused["username"].as_str().expect("username"),
            refused["password"].as_str().expect("password"),
            None,
        )
        .expect_err("refused");
        assert_eq!(
            error.to_string(),
            refused["error"].as_str().expect("message")
        );
    }
}

#[test]
fn redirect_statuses_match_python() {
    for case in FIXTURE["redirects"].as_array().expect("redirects") {
        let status: u16 = u16::try_from(case["status"].as_u64().expect("status")).expect("u16");
        let outcome = if case["function"] == "redirect_to" {
            redirect_to("/login", status).map(|_| ())
        } else {
            redirect_to_login("/login", status).map(|_| ())
        };
        assert_eq!(
            outcome.err().map(|error| error.to_string()),
            case["error"].as_str().map(ToOwned::to_owned),
            "{case}"
        );
    }
}

#[tokio::test]
async fn a_credential_service_has_no_bundled_router() {
    let service: SessionAuth = SessionAuth::from_credentials(
        "root",
        "s3cret",
        Arc::new(MemorySessionStore::new()),
        settings(true),
        None,
    )
    .expect("non-empty");
    let error = make_session_router::<()>(service.clone(), &SessionRouterOptions::default())
        .expect_err("no user table");
    assert!(
        error
            .to_string()
            .starts_with("make_session_router needs a SessionAuth built with user_model=")
    );
    assert_eq!(
        service
            .authenticate("ana@example.com", "x")
            .await
            .expect_err("wrong mode")
            .status_code,
        500
    );
    let (session, cookie) = service
        .login_with_credentials(
            "root",
            "s3cret",
            tempest_rust_sdk::sessions::LoginOptions::default(),
        )
        .await
        .expect("login");
    let resolved = service
        .resolve(&cookie)
        .await
        .expect("store")
        .expect("live");
    assert_eq!(resolved.session_id, session.session_id);
    assert_eq!(
        service
            .login_with_credentials(
                "root",
                "nope",
                tempest_rust_sdk::sessions::LoginOptions::default()
            )
            .await
            .expect_err("refused")
            .status_code,
        401
    );
}

/// The ported `EmailStr` rules refuse with Python's item; what only the rest
/// of `email-validator` refuses passes in Rust and falls to the login's
/// `401` (D11). Both strip the value; Python also lower-cases the domain.
#[test]
fn login_emails_match_the_ported_rules() {
    const PORTED: [&str; 4] = [
        "An email address must have an @-sign.",
        "There must be something before the @-sign.",
        "There must be something after the @-sign.",
        "The part after the @-sign is not valid. It should have a period.",
    ];
    for case in FIXTURE["emails"].as_array().expect("emails") {
        let email: &str = case["email"].as_str().expect("email");
        let rust = SessionLoginSchema::model_validate(&json!({"email": email, "password": "x"}));
        let python_reason: Option<&str> = case["errors"][0]["ctx"]["reason"].as_str();
        match (rust, python_reason) {
            (Ok(parsed), None) => assert_eq!(parsed.email, email.trim()),
            (Ok(parsed), Some(reason)) => {
                assert!(!PORTED.contains(&reason), "{email}: {reason}");
                assert_eq!(parsed.email, email.trim());
            }
            (Err(ValidateError::Fields(items)), Some(_)) => {
                let rust_items: Value = serde_json::to_value(&items).expect("serializes");
                assert_eq!(rust_items, case["errors"], "{email}");
            }
            (Err(error), _) => panic!("{email}: {error:?}"),
        }
    }
}
