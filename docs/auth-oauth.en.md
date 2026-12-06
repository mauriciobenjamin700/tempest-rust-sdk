# Social login (OAuth/OIDC)

With `AUTH_OAUTH_ENABLED`, `make_auth_router` mounts Python's provider
login: the redirect to the consent screen, the callback that swaps the code
and opens the session, the route that accepts a token the native app
already holds, and the list of linked identities. Statuses, bodies,
cookies, the requests made to the provider and the stored rows are those of
`tempest-fastapi-sdk`.

```toml
[dependencies]
tempest-rust-sdk = { version = "0.0.0", features = ["auth", "api", "sqlite", "settings", "http"] }
```

The provider clients (`GoogleOAuthClient`, `GitHubOAuthClient`,
`OidcProvider`) live in `api::oauth` and talk to the provider through the
SDK's [HTTP client](http-client.md).

## The model and the tables

The user needs a `name` column: the callback creates accounts and stores
the name the provider reports. Identities live in
`db::user_oauth_account_model` (table `user_oauth_accounts`): one row per
`(provider, subject)` pair, at most one per provider for each user.

```rust
use sea_orm::{ConnectionTrait, DatabaseConnection};
use tempest_rust_sdk::db::user_oauth_account_model;

async fn create_indexes(db: &DatabaseConnection) -> Result<(), sea_orm::DbErr> {
    for index in user_oauth_account_model::unique_indexes() {
        db.execute(&index).await?;
    }
    Ok(())
}
```

`create_table_from_entity` does not create the two composite `UNIQUE`
constraints (SeaORM takes one `unique_key` per column): `unique_indexes()`
returns both, with Python's names, for the migration to run.

The service switches the table on with `oauth_accounts: true` in
`UserAuthServiceOptions`. It is Python's `oauth_account_model=`: the table
is fixed, like the recovery-code one.

## Registering providers

`AuthRouterOptions::oauth_clients` maps the URL key to the client:
`"google"` serves `/auth/oauth/google/login`. Any type implementing
`OAuthClient` fits, including a provider the SDK does not ship. The example
below uses an in-memory provider so it runs without a network.

```rust
# mod user {
#     use sea_orm::entity::prelude::*;
#     #[tempest_rust_sdk::db::model(name = "UserModel", user)]
#     #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#     #[sea_orm(table_name = "users")]
#     pub struct Model {
#         pub name: Option<String>,
#     }
#     #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
#     pub enum Relation {}
# }
use std::collections::BTreeMap;
use std::sync::Arc;

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::Request;
use sea_orm::{ConnectionTrait, DatabaseConnection, DbBackend, Schema};
use serde_json::Value;
use tempest_rust_sdk::api::oauth::{OAuthClient, OAuthTokens, OAuthUser};
use tempest_rust_sdk::auth::PasswordUtils;
use tempest_rust_sdk::auth::router::{AuthRouterOptions, make_auth_router};
use tempest_rust_sdk::auth::service::{UserAuthService, UserAuthServiceOptions};
use tempest_rust_sdk::core::BoxFuture;
use tempest_rust_sdk::db::{AsyncDatabaseManager, DatabaseOptions, user_oauth_account_model};
use tempest_rust_sdk::exceptions::AppError;
use tempest_rust_sdk::settings::{AuthSettings, BaseAppSettings, JwtSettings, SettingsSources};
use tower::ServiceExt;

struct Demo;

impl OAuthClient for Demo {
    fn provider_name(&self) -> &str {
        "demo"
    }

    fn build_authorize_url(&self, state: &str, _extra: &[(&str, &str)]) -> String {
        format!("https://id.example.com/authorize?state={state}")
    }

    fn exchange_code<'a>(&'a self, code: &'a str) -> BoxFuture<'a, Result<OAuthTokens, AppError>> {
        Box::pin(async move { Ok(OAuthTokens::presented(&format!("at-{code}"), "Bearer")) })
    }

    fn fetch_user<'a>(&'a self, _tokens: &'a OAuthTokens) -> BoxFuture<'a, Result<OAuthUser, AppError>> {
        Box::pin(async move {
            Ok(OAuthUser {
                provider: "demo".to_owned(),
                subject: "42".to_owned(),
                email: Some("ana@example.com".to_owned()),
                email_verified: Some(true),
                name: Some("Ana".to_owned()),
                ..OAuthUser::default()
            })
        })
    }
}

async fn get(app: &Router, path: &str, header: Option<(&str, String)>) -> (u16, Vec<String>, Value) {
    let mut request = Request::get(path);
    if let Some((name, value)) = header {
        request = request.header(name, value);
    }
    let response = app.clone().oneshot(request.body(Body::empty()).unwrap()).await.unwrap();
    let status = response.status().as_u16();
    let mut headers: Vec<String> = Vec::new();
    for name in ["location", "set-cookie"] {
        if let Some(value) = response.headers().get(name) {
            headers.push(value.to_str().unwrap().to_owned());
        }
    }
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    (status, headers, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

# #[tokio::main(flavor = "current_thread")]
# async fn main() {
let manager = AsyncDatabaseManager::new("sqlite::memory:", DatabaseOptions::default());
manager.connect().await.unwrap();
let db: DatabaseConnection = manager.connection().unwrap().clone();
let schema = Schema::new(DbBackend::Sqlite);
for table in [
    schema.create_table_from_entity(user::Entity),
    schema.create_table_from_entity(user_oauth_account_model::Entity),
] {
    db.execute(&table).await.unwrap();
}
for index in user_oauth_account_model::unique_indexes() {
    db.execute(&index).await.unwrap();
}

let service: UserAuthService<user::Entity> = UserAuthService::new(
    AuthSettings::load_from(SettingsSources::new().with_envs([("AUTH_OAUTH_ENABLED", "true")])).unwrap(),
    JwtSettings::load_from(SettingsSources::new().with_envs([
        ("JWT_SECRET", "a-secret-with-at-least-32-bytes!!"),
    ]))
    .unwrap(),
    UserAuthServiceOptions {
        passwords: PasswordUtils::new(4, true),
        db: Some(db.clone()),
        oauth_accounts: true,
        ..UserAuthServiceOptions::default()
    },
)
.unwrap();
let mut clients: BTreeMap<String, Arc<dyn OAuthClient>> = BTreeMap::new();
clients.insert("demo".to_owned(), Arc::new(Demo));
let app: Router = make_auth_router(
    service,
    db,
    AuthRouterOptions { oauth_clients: clients, ..AuthRouterOptions::default() },
);

let (status, headers, _) = get(&app, "/auth/oauth/demo/login", None).await;
assert_eq!(status, 302);
let state = headers[0].split("state=").nth(1).unwrap().to_owned();
let cookie = headers[1].split(';').next().unwrap().to_owned();
assert_eq!(cookie, format!("oauth_state=demo:{state}"));

let callback = format!("/auth/oauth/demo/callback?code=c1&state={state}");
let (status, _, session) = get(&app, &callback, Some(("cookie", cookie))).await;
assert_eq!(status, 200);
let access = session["access_token"].as_str().unwrap();

let (status, _, accounts) = get(&app, "/auth/oauth/accounts", Some(("authorization", format!("Bearer {access}")))).await;
assert_eq!(status, 200);
assert_eq!(accounts[0]["provider"], "demo");
assert_eq!(accounts[0]["subject"], "42");
# }
```

With no client registered, without `oauth_accounts` or without the `name`
column, `make_auth_router` panics while being assembled, with the sentence
of Python's `RuntimeError`.

## The routes

| Route | Authentication | Answer |
| --- | --- | --- |
| `GET /auth/oauth/{provider}/login` | none | `302` to the provider, with the state cookie (`<provider>:<state>`, `HttpOnly`, `SameSite=Lax`, `Path` of the prefix) |
| `GET /auth/oauth/{provider}/callback` | state cookie | `200` with the session (or the MFA challenge); deletes the state cookie |
| `POST /auth/oauth/{provider}/token` | provider token in the body | `200` with the session, after checking who the token was issued to |
| `GET /auth/oauth/accounts` | access token | the user's identities, oldest first; `[]` with none |
| `POST /auth/oauth/accounts/unlink` | access token | `204`; `404 OAUTH_ACCOUNT_NOT_LINKED` when the provider is not linked |

The callback checks, in this order: a registered provider (`404
OAUTH_PROVIDER_NOT_CONFIGURED`), the provider's `error` (`401
OAUTH_PROVIDER_DENIED`), a `state` equal to the cookie's in constant time
(`401 OAUTH_STATE_MISMATCH`) and a `code` (`422 OAUTH_CODE_MISSING`). Then
it swaps the code, reads the profile and opens the session with `amr`
`["ext"]`. An account with MFA gets `mfa_required: true` and the
`mfa_token`, as in the [password login](auth-mfa.md).
`AUTH_OAUTH_STATE_COOKIE_NAME` and `AUTH_OAUTH_STATE_TTL_SECONDS` give the
cookie's name and lifetime.

The token route only accepts a provider that can tell who the token was
issued to (`OAuthClient::audience_verifier`). The three SDK clients can; an
`OidcProvider` with neither `tokeninfo_url` nor `introspection_url` answers
`501 OAUTH_AUDIENCE_UNVERIFIABLE`. Accepting without checking would let a
token issued to any other app open a session here.

## From profile to user

`login_with_oauth` (and `authenticate_oauth`, which issues no tokens)
resolves the identity in this order:

1. the already linked `(provider, subject)` pair: the only lookup that
   authenticates;
2. with `AUTH_OAUTH_LINK_BY_VERIFIED_EMAIL`, an account with the same
   e-mail, only if the provider states it verified the address **and** the
   account already proved it here (`email_verified_at`). Without both
   proofs, `409 OAUTH_EMAIL_TAKEN` or `409 OAUTH_EMAIL_UNVERIFIED`;
3. a new account, active and verified, when creation is allowed
   (`AUTH_OAUTH_ALLOW_ACCOUNT_CREATION`, which by default follows
   `AUTH_SIGNUP_ENABLED`) and the provider verified the e-mail. Without
   creation, `403 OAUTH_REGISTRATION_DISABLED`. The password is random; the
   name is the provider's or `"Você"` / `"You"`.

On every login the identity row is refreshed from the profile and both
`last_login_at` are stamped. An inactive account answers `401
OAUTH_ACCOUNT_INACTIVE`.

## The SDK clients

| Client | Code exchange | Profile | Token check |
| --- | --- | --- | --- |
| `GoogleOAuthClient` | `oauth2.googleapis.com/token` | `openidconnect.googleapis.com/v1/userinfo` | `tokeninfo` (`aud`, `azp`, `client_id`) |
| `GitHubOAuthClient` | `github.com/login/oauth/access_token` | `GET /user` and `GET /user/emails` (the verified primary e-mail) | `POST /applications/{client_id}/token` with Basic auth |
| `OidcProvider` | `token_url` | `userinfo_url` (`sub`, else `id`) | `tokeninfo_url` **or** `introspection_url` (RFC 7662) |

`extra_audiences` accepts the other `client_id`s of the same app (the
Android one of a web app, for instance). `with_endpoints` swaps the Google
and GitHub URLs, for a test environment. `OidcProvider::new` refuses
`tokeninfo_url` and `introspection_url` together.

A provider failure is `502 OAUTH_ERROR` (exchange or profile refused) or
`502 OAUTH_PROVIDER_UNAVAILABLE` (introspection down, with `reason`); a
refused token is `401 OAUTH_TOKEN_REJECTED`, another app's token `401
OAUTH_TOKEN_AUDIENCE_MISMATCH`.

## Different from Python

- The identity table is fixed and switched on with `oauth_accounts: true`,
  instead of `oauth_account_model=`.
- Missing configuration is a panic in `make_auth_router`, not a
  `RuntimeError`; `OidcProvider::new` returns `Err` instead of `ValueError`.
- A text claim that is not a string (`"email": 42`) becomes Python's
  `str()` (`"42"`). In Python the raw value goes on and breaks at the
  e-mail's `strip()`.
- `OIDCProvider`'s offline `token_verifier` (JWKS, RSA) was not ported: the
  crate only has HMAC JWT (D11). The token check goes to the provider.

## Recap

- A `name` column on the user, `user_oauth_account_model` with
  `unique_indexes()` and `oauth_accounts: true`.
- `AUTH_OAUTH_ENABLED` and `oauth_clients` mount login, callback, token,
  listing and unlink.
- Linking by e-mail only with both proofs; a new account only with a
  verified e-mail and creation allowed.
- Google, GitHub and OIDC ready; any other provider fits through the
  `OAuthClient` trait.
