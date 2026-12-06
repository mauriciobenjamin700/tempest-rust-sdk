//! Contract tests: the social-login routes of `make_auth_router`, the
//! bundled Google, GitHub and OIDC clients and `login_with_oauth` answer as
//! the Python SDK does.
//!
//! `tests/fixtures/auth_oauth.json` is recorded by
//! `scripts/python_auth_oauth_fixtures.py` from a real FastAPI app with
//! `AUTH_OAUTH_ENABLED` on SQLite in memory, its providers served by one
//! in-process HTTP server (`FakeHttp`, reimplemented in
//! `tests/http/fake_http.rs`). Each scenario is rebuilt here with the same
//! settings, clock, ids and tokens, the clients pointed at the same fake
//! server through `with_endpoints` (Python rewrites the public origins in
//! its `HTTPClient`, so both send the same paths). Every HTTP step queues
//! the same provider replies and compares the status, `Location`,
//! `Set-Cookie`, the raw body and the requests the provider received; every
//! service call its result or error; each scenario ends comparing the user,
//! linked-identity and refresh-token rows.
#![cfg(all(
    feature = "auth",
    feature = "api",
    feature = "sqlite",
    feature = "settings",
    feature = "http",
    feature = "mfa"
))]

#[path = "http/fake_http.rs"]
mod fake_http;

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::extract::Request;
use axum::http::Method;
use axum::response::Response;
use chrono::{DateTime, Utc};
use sea_orm::sea_query::Expr;
use sea_orm::{
    ColumnTrait, ConnectionTrait, DatabaseConnection, DbBackend, EntityTrait, QueryFilter,
    QueryOrder, Schema,
};
use serde_json::{Map, Value, json};
use tempest_rust_sdk::api::oauth::{
    GitHubEndpoints, GitHubOAuthClient, GoogleEndpoints, GoogleOAuthClient, OAuthClient,
    OAuthClientOptions, OAuthUser, OidcProvider, OidcProviderOptions,
};
use tempest_rust_sdk::api::{ExceptionHandlerOptions, register_exception_handlers};
use tempest_rust_sdk::auth::router::{AuthRouterOptions, LoginThrottleOption, make_auth_router};
use tempest_rust_sdk::auth::service::{
    AuthSession, OAuthLoginOptions, UserAuthService, UserAuthServiceOptions,
};
use tempest_rust_sdk::auth::{PasswordUtils, hash_opaque_token};
use tempest_rust_sdk::db::{
    AsyncDatabaseManager, DatabaseOptions, user_oauth_account_model, user_recovery_code_model,
    user_refresh_token_model, user_token_model,
};
use tempest_rust_sdk::exceptions::AppError;
use tempest_rust_sdk::settings::{
    AuthLocale, AuthSettings, BaseAppSettings, JwtSettings, SettingsSources,
};
use tower::ServiceExt;

use fake_http::FakeHttp;

const FIXTURES: &str = include_str!("fixtures/auth_oauth.json");

/// Where the providers send the browser back, as Python registers it.
const REDIRECT_BASE: &str = "http://testserver/auth/oauth";

mod contract_user {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "OAuthContractUser", user, mfa)]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "oauth_users")]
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

/// Every `created_at` / `updated_at` of a body marked, as Python marks them.
fn canonical_body(text: &str) -> String {
    let mut text: String = text.to_owned();
    for field in ["created_at", "updated_at"] {
        let marker: String = format!("\"{field}\":\"");
        let mut from: usize = 0;
        while let Some(offset) = text[from..].find(&marker) {
            let value_start: usize = from + offset + marker.len();
            let end: usize = value_start + text[value_start..].find('"').expect("closing quote");
            text.replace_range(value_start..end, "<ts>");
            from = value_start;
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
        schema.create_table_from_entity(user_recovery_code_model::Entity),
        schema.create_table_from_entity(user_oauth_account_model::Entity),
    ] {
        connection.execute(&statement).await.expect("creates");
    }
    for index in user_oauth_account_model::unique_indexes() {
        connection.execute(&index).await.expect("indexes");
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
                "email_verified_at": canonical_datetime(user.email_verified_at),
                "last_login_at": canonical_datetime(user.last_login_at),
                "totp_enabled_at": canonical_datetime(user.totp_enabled_at),
                "created_at": "<ts>",
                "updated_at": "<ts>",
            })
        })
        .collect();
    let accounts: Vec<Value> = user_oauth_account_model::Entity::find()
        .order_by_asc(user_oauth_account_model::Column::Id)
        .all(db)
        .await
        .expect("accounts")
        .into_iter()
        .map(|account| {
            json!({
                "id": account.id.to_string(),
                "user_id": account.user_id.to_string(),
                "provider": account.provider,
                "subject": account.subject,
                "email": account.email,
                "email_verified": account.email_verified,
                "name": account.name,
                "picture": account.picture,
                "last_login_at": canonical_datetime(account.last_login_at),
                "is_active": account.is_active,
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
    json!({"users": users, "user_oauth_accounts": accounts, "user_refresh_tokens": refresh})
}

fn options(id: &str, secret: &str, key: &str) -> OAuthClientOptions {
    OAuthClientOptions {
        client_id: id.to_owned(),
        client_secret: secret.to_owned(),
        redirect_uri: format!("{REDIRECT_BASE}/{key}/callback"),
        ..OAuthClientOptions::default()
    }
}

/// The clients Python registers, pointed at the fake server.
fn clients(base: &str, keys: &[Value]) -> BTreeMap<String, Arc<dyn OAuthClient>> {
    let mut every: BTreeMap<String, Arc<dyn OAuthClient>> = BTreeMap::new();
    let google: GoogleOAuthClient = GoogleOAuthClient::new(OAuthClientOptions {
        extra_audiences: vec!["google-android".to_owned()],
        ..options("google-web", "google-secret", "google")
    })
    .expect("google")
    .with_endpoints(GoogleEndpoints {
        token_url: format!("{base}/google-oauth2/token"),
        userinfo_url: format!("{base}/google-oidc/v1/userinfo"),
        tokeninfo_url: format!("{base}/google-oauth2/tokeninfo"),
        ..GoogleEndpoints::default()
    });
    every.insert("google".to_owned(), Arc::new(google));
    let github: GitHubOAuthClient =
        GitHubOAuthClient::new(options("gh-app", "gh-secret", "github"))
            .expect("github")
            .with_endpoints(GitHubEndpoints {
                token_url: format!("{base}/github-web/login/oauth/access_token"),
                api_url: format!("{base}/github-api"),
                ..GitHubEndpoints::default()
            });
    every.insert("github".to_owned(), Arc::new(github));
    let corp: OidcProvider = OidcProvider::new(OidcProviderOptions {
        client: options("corp-client", "corp-secret", "corp"),
        authorize_url: "https://sso.corp.test/authorize".to_owned(),
        token_url: format!("{base}/oidc/token"),
        userinfo_url: Some(format!("{base}/oidc/userinfo")),
        introspection_url: Some(format!("{base}/oidc/introspect")),
        provider_name: Some("oidc:corp".to_owned()),
        ..OidcProviderOptions::default()
    })
    .expect("corp");
    every.insert("corp".to_owned(), Arc::new(corp));
    let plain: OidcProvider = OidcProvider::new(OidcProviderOptions {
        client: OAuthClientOptions {
            scopes: Some(vec!["openid".to_owned()]),
            ..options("plain-client", "plain-secret", "plain")
        },
        authorize_url: "https://plain.test/authorize".to_owned(),
        token_url: format!("{base}/oidc/token"),
        userinfo_url: Some(format!("{base}/oidc/userinfo")),
        provider_name: Some("oidc:plain".to_owned()),
        ..OidcProviderOptions::default()
    })
    .expect("plain");
    every.insert("plain".to_owned(), Arc::new(plain));
    keys.iter()
        .map(|key| {
            let key: &str = key.as_str().expect("provider");
            (key.to_owned(), Arc::clone(&every[key]))
        })
        .collect()
}

struct Scenario {
    app: Router,
    db: DatabaseConnection,
    service: UserAuthService<User>,
    server: FakeHttp,
    now: DateTime<Utc>,
}

async fn build(scenario: &Value, root: &Value) -> Scenario {
    let now: DateTime<Utc> = DateTime::parse_from_rfc3339(root["fixed_now"].as_str().expect("now"))
        .expect("rfc3339")
        .with_timezone(&Utc);
    let ids: Arc<AtomicU64> = Arc::new(AtomicU64::new(0));
    let tokens: Arc<AtomicU64> = Arc::new(AtomicU64::new(0));
    let db: DatabaseConnection = database().await;
    let server: FakeHttp = FakeHttp::start(&json!({})).await;
    let base: String = format!("http://127.0.0.1:{}", server.port);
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
            oauth_accounts: true,
            environment: Some("test".to_owned()),
            clock: Arc::new(move || now),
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
    let router: Router = make_auth_router(
        service.clone(),
        db.clone(),
        AuthRouterOptions {
            login_throttle: LoginThrottleOption::Disabled,
            oauth_clients: clients(&base, scenario["providers"].as_array().expect("keys")),
            ..AuthRouterOptions::default()
        },
    );
    Scenario {
        app: register_exception_handlers(router, ExceptionHandlerOptions::default()),
        db,
        service,
        server,
        now,
    }
}

/// Python's `_substitute`: `{name}` replaced in every string of `value`.
fn substitute(value: &Value, saved: &BTreeMap<String, String>) -> Value {
    match value {
        Value::String(text) => {
            let mut text: String = text.clone();
            for (name, saved_value) in saved {
                text = text.replace(&format!("{{{name}}}"), saved_value);
            }
            Value::from(text)
        }
        Value::Object(map) => Value::Object(
            map.iter()
                .map(|(key, item)| (key.clone(), substitute(item, saved)))
                .collect(),
        ),
        other => other.clone(),
    }
}

/// Python's `_mark`: a saved random `state` written back as `{name}`.
fn mark(value: &str, saved: &BTreeMap<String, String>, state_names: &[String]) -> String {
    state_names.iter().fold(value.to_owned(), |text, name| {
        text.replace(&saved[name], &format!("{{{name}}}"))
    })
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
    if let Some(headers) = request.get("headers").and_then(Value::as_object) {
        for (name, value) in headers {
            builder = builder.header(name.as_str(), value.as_str().expect("header"));
        }
    }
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

fn query_state(location: &str) -> String {
    location
        .split_once('?')
        .expect("query")
        .1
        .split('&')
        .find_map(|pair| pair.strip_prefix("state="))
        .expect("state")
        .to_owned()
}

fn cookie_value(set_cookie: &[String], name: &str) -> String {
    set_cookie
        .iter()
        .find_map(|header| {
            let first: &str = header.split(';').next().unwrap_or_default();
            first
                .strip_prefix(name)
                .and_then(|rest| rest.strip_prefix('='))
                .map(str::to_owned)
        })
        .expect("cookie")
}

fn dig(body: &Value, path: &str) -> String {
    let found: &Value = path.split('.').fold(body, |value, key| &value[key]);
    found
        .as_str()
        .map_or_else(|| found.to_string(), str::to_owned)
}

/// The requests the provider received since `before`, per path.
fn received(now: &Value, before: &Value) -> Value {
    let mut fresh: Map<String, Value> = Map::new();
    for (path, list) in now.as_object().expect("requests") {
        let seen: usize = before
            .get(path)
            .and_then(Value::as_array)
            .map_or(0, Vec::len);
        let list: &Vec<Value> = list.as_array().expect("list");
        if list.len() > seen {
            fresh.insert(path.clone(), Value::from(list[seen..].to_vec()));
        }
    }
    Value::Object(fresh)
}

fn refusal(error: &AppError) -> Value {
    json!({
        "status": error.status_code,
        "code": error.code,
        "message": error.message,
        "details": error.details,
    })
}

fn profile(value: &Value) -> OAuthUser {
    let text = |key: &str| value[key].as_str().map(str::to_owned);
    OAuthUser {
        provider: text("provider").expect("provider"),
        subject: text("subject").expect("subject"),
        email: text("email"),
        email_verified: value["email_verified"].as_bool(),
        name: text("name"),
        picture: text("picture"),
        raw: Map::new(),
    }
}

/// One recorded `login_with_oauth`; `(result, error)` as the fixture
/// writes them.
async fn call(built: &Scenario, args: &Value) -> (Value, Value) {
    let mut session: AuthSession = AuthSession::new(built.db.clone());
    let outcome = built
        .service
        .login_with_oauth(
            &mut session,
            &profile(&args["profile"]),
            AuthLocale::matching(args["locale"].as_str().expect("locale")).expect("locale"),
            OAuthLoginOptions {
                link_by_verified_email: args["link_by_verified_email"].as_bool(),
                allow_account_creation: args["allow_account_creation"].as_bool(),
            },
        )
        .await;
    match outcome {
        Ok((user, access, refresh)) => {
            session.commit().await.expect("commits");
            (
                json!({"user_id": user.id.to_string(), "access_token": access, "refresh_token": refresh}),
                Value::Null,
            )
        }
        Err(error) => (Value::Null, refusal(&error)),
    }
}

/// Python's direct database writes.
async fn write(built: &Scenario, step: &Value) {
    let update = User::update_many()
        .filter(contract_user::Column::Email.eq(step["email"].as_str().expect("email")));
    let update = match step["db"].as_str().expect("db") {
        "verify_email" => update.col_expr(
            contract_user::Column::EmailVerifiedAt,
            Expr::value(built.now),
        ),
        "deactivate" => update.col_expr(contract_user::Column::IsActive, Expr::value(false)),
        "enroll_mfa" => update
            .col_expr(
                contract_user::Column::TotpSecret,
                Expr::value("JBSWY3DPEHPK3PXP"),
            )
            .col_expr(contract_user::Column::TotpEnabledAt, Expr::value(built.now)),
        other => panic!("unknown write {other}"),
    };
    update.exec(&built.db).await.expect("writes");
}

/// The Rust answer to one HTTP step, in the fixture's shape.
async fn http_step(
    built: &Scenario,
    step: &Value,
    saved: &mut BTreeMap<String, String>,
    state_names: &mut Vec<String>,
) -> Value {
    if let Some(script) = step.get("provider").and_then(Value::as_object) {
        for (path, replies) in script {
            built
                .server
                .push(path, replies.as_array().expect("replies"));
        }
    }
    let before: Value = built.server.requests();
    let response: Response = send(&built.app, &substitute(&step["request"], saved)).await;
    let status: u16 = response.status().as_u16();
    let location: Option<String> = response
        .headers()
        .get("location")
        .map(|value| value.to_str().expect("ascii").to_owned());
    let set_cookie: Vec<String> = response
        .headers()
        .get_all("set-cookie")
        .iter()
        .map(|value| value.to_str().expect("ascii").to_owned())
        .collect();
    let bytes = to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("body");
    let text: String = String::from_utf8(bytes.to_vec()).expect("utf-8");
    if let Some(name) = step["save_state"].as_str() {
        saved.insert(
            name.to_owned(),
            query_state(location.as_deref().expect("location")),
        );
        state_names.push(name.to_owned());
    }
    if let Some(paths) = step.get("save").and_then(Value::as_object) {
        let body: Value = serde_json::from_str(&text).expect("json body");
        for (name, path) in paths {
            saved.insert(name.clone(), dig(&body, path.as_str().expect("path")));
        }
    }
    if let Some(cookies) = step.get("save_cookie").and_then(Value::as_object) {
        for (name, cookie) in cookies {
            saved.insert(
                name.clone(),
                cookie_value(&set_cookie, cookie.as_str().expect("cookie")),
            );
        }
    }
    let unused: Vec<String> = built.server.unused();
    assert!(unused.is_empty(), "replies left on {unused:?}");
    json!({
        "status": status,
        "location": location.map(|value| mark(&value, saved, state_names)),
        "set_cookie": set_cookie
            .iter()
            .map(|value| mark(&canonical_cookie(value), saved, state_names))
            .collect::<Vec<String>>(),
        "body": canonical_body(&text),
        "received": received(&built.server.requests(), &before),
    })
}

async fn replay(built: &Scenario, name: &str, steps: &[Value]) -> Vec<String> {
    let mut failures: Vec<String> = Vec::new();
    let mut saved: BTreeMap<String, String> = BTreeMap::new();
    let mut state_names: Vec<String> = Vec::new();
    for (index, step) in steps.iter().enumerate() {
        if step.get("db").is_some() {
            write(built, step).await;
            continue;
        }
        if step.get("call").is_some() {
            let (result, error): (Value, Value) = call(built, &step["args"]).await;
            if result != step["result"] || error != step["error"] {
                failures.push(format!(
                    "{name} #{index} login_with_oauth\n  rust:   {result} {error}\n  python: {} {}",
                    step["result"], step["error"]
                ));
            }
            continue;
        }
        let actual: Value = http_step(built, step, &mut saved, &mut state_names).await;
        let label: String = format!(
            "{name} #{index} {} {}",
            step["request"]["method"], step["request"]["path"]
        );
        for field in ["status", "location", "set_cookie", "body", "received"] {
            if actual[field] != step[field] {
                failures.push(format!(
                    "{label}: {field}\n  rust:   {}\n  python: {}",
                    actual[field], step[field]
                ));
            }
        }
    }
    failures
}

#[tokio::test]
async fn every_scenario_answers_as_python() {
    let root: Value = serde_json::from_str(FIXTURES).expect("fixture is valid JSON");
    let mut failures: Vec<String> = Vec::new();
    for scenario in root["scenarios"].as_array().expect("scenarios") {
        let name: &str = scenario["name"].as_str().expect("name");
        let built: Scenario = build(scenario, &root).await;
        failures.extend(replay(&built, name, scenario["steps"].as_array().expect("steps")).await);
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

fn oauth_settings(enabled: bool) -> AuthSettings {
    let values: Map<String, Value> = json!({"AUTH_OAUTH_ENABLED": enabled})
        .as_object()
        .expect("object")
        .clone();
    AuthSettings::load_from(settings_sources(&values)).expect("auth settings")
}

fn jwt_settings() -> JwtSettings {
    let root: Value = serde_json::from_str(FIXTURES).expect("fixture is valid JSON");
    JwtSettings::load_from(settings_sources(root["jwt"].as_object().expect("jwt")))
        .expect("jwt settings")
}

/// D11: Python takes the table class (`oauth_account_model=`); Rust has the
/// fixed `user_oauth_account_model`, switched on by `oauth_accounts`.
/// Without it the service refuses with a 500, as Python's missing model.
#[tokio::test]
async fn social_login_needs_the_linked_identity_table() {
    let db: DatabaseConnection = database().await;
    let service: UserAuthService<User> = UserAuthService::new(
        oauth_settings(true),
        jwt_settings(),
        UserAuthServiceOptions {
            passwords: PasswordUtils::new(4, true),
            db: Some(db.clone()),
            ..UserAuthServiceOptions::default()
        },
    )
    .expect("service");
    let mut session: AuthSession = AuthSession::new(db);
    let refused: AppError = service
        .login_with_oauth(
            &mut session,
            &OAuthUser {
                provider: "google".to_owned(),
                subject: "g-1".to_owned(),
                email: Some("ana@example.com".to_owned()),
                email_verified: Some(true),
                ..OAuthUser::default()
            },
            AuthLocale::EnUs,
            OAuthLoginOptions::default(),
        )
        .await
        .expect_err("no table");
    assert_eq!(refused.status_code, 500);
}

/// D11: Python raises `RuntimeError` from `make_auth_router`; Rust panics
/// while the app is being assembled, with the same sentence.
#[tokio::test]
#[should_panic(expected = "AUTH_OAUTH_ENABLED=True requires at least one configured client")]
async fn the_router_refuses_social_login_without_clients() {
    let db: DatabaseConnection = database().await;
    let service: UserAuthService<User> = UserAuthService::new(
        oauth_settings(true),
        jwt_settings(),
        UserAuthServiceOptions {
            passwords: PasswordUtils::new(4, true),
            db: Some(db.clone()),
            oauth_accounts: true,
            ..UserAuthServiceOptions::default()
        },
    )
    .expect("service");
    let _router: Router = make_auth_router(service, db, AuthRouterOptions::default());
}

/// D11: Python raises `ValueError` from the constructor; Rust returns the
/// error, and the HTTP client options error the same way.
#[test]
fn an_oidc_provider_takes_one_audience_check() {
    let Err(refused) = OidcProvider::new(OidcProviderOptions {
        client: options("c", "s", "corp"),
        authorize_url: "https://sso.test/authorize".to_owned(),
        token_url: "https://sso.test/token".to_owned(),
        tokeninfo_url: Some("https://sso.test/tokeninfo".to_owned()),
        introspection_url: Some("https://sso.test/introspect".to_owned()),
        ..OidcProviderOptions::default()
    }) else {
        panic!("both checks are refused");
    };
    assert_eq!(
        refused.to_string(),
        "pass tokeninfo_url or introspection_url, not both"
    );
}
