# Passkeys (WebAuthn)

With `AUTH_WEBAUTHN_ENABLED`, `make_auth_router` mounts Python's passkey
routes: register an authenticator (security key, Touch ID, Windows Hello,
synced passkey) on a signed-in account and sign in with it, no password.
Statuses, bodies, the options handed to the browser and the stored rows are
those of `tempest-fastapi-sdk`, and a credential one side stored verifies on
the other.

```toml
[dependencies]
tempest-rust-sdk = { version = "0.0.0", features = ["auth", "api", "sqlite", "settings", "webauthn"] }
```

Each ceremony takes two requests. *Begin* returns the options the frontend
passes to `navigator.credentials.create()` or `.get()` and a
`challenge_id`; *complete* takes what the authenticator produced
(`PublicKeyCredential.toJSON()`) and the same `challenge_id`. The state in
between lives on the server and is consumed by the first *complete*: a
captured response does not work twice.

## The table and the settings

Credentials live in `db::user_webauthn_credential_model` (table
`user_webauthn_credentials`): the credential id (unique), the public key in
`fido2`'s format, the signature counter, the user's label, the transports,
the AAGUID and whether the passkey is synced.

| Variable | Default | What it does |
| --- | --- | --- |
| `AUTH_WEBAUTHN_ENABLED` | `false` | Mounts the six routes. |
| `AUTH_WEBAUTHN_RP_ID` | `""` | The domain the credential is bound to (`example.com`). Required. |
| `AUTH_WEBAUTHN_RP_NAME` | `"Tempest"` | The name the browser shows. |
| `AUTH_WEBAUTHN_ALLOWED_ORIGINS` | `[]` | Accepted origins, compared as text. Empty: `https://` on the `RP_ID` or a subdomain of it, and `http://localhost`. |
| `AUTH_WEBAUTHN_USER_VERIFICATION` | `preferred` | `required` refuses a ceremony without PIN or biometrics. |
| `AUTH_WEBAUTHN_RESIDENT_KEY` | `preferred` | `required` asks for a discoverable passkey, which makes the e-mail optional at login. |
| `AUTH_WEBAUTHN_CHALLENGE_TTL_SECONDS` | `300` | How long *complete* has after *begin*. |

An empty `RP_ID` makes `make_auth_router` panic with the message of
Python's `ValueError`: the whole phishing resistance rests on it.

## Registration and login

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
use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::Request;
use sea_orm::{ConnectionTrait, DatabaseConnection, DbBackend, Schema};
use serde_json::{Value, json};
use tempest_rust_sdk::auth::PasswordUtils;
use tempest_rust_sdk::auth::router::{AuthRouterOptions, make_auth_router};
use tempest_rust_sdk::auth::service::{UserAuthService, UserAuthServiceOptions};
use tempest_rust_sdk::auth::webauthn::WebAuthnServiceOptions;
use tempest_rust_sdk::db::{AsyncDatabaseManager, DatabaseOptions, user_webauthn_credential_model};
use tempest_rust_sdk::settings::{AuthSettings, BaseAppSettings, JwtSettings, SettingsSources};
use tower::ServiceExt;

async fn send(app: &Router, method: &str, path: &str, bearer: Option<&str>, body: Value) -> (u16, Value) {
    let mut request = Request::builder()
        .method(method)
        .uri(path)
        .header("content-type", "application/json");
    if let Some(token) = bearer {
        request = request.header("authorization", format!("Bearer {token}"));
    }
    let response = app
        .clone()
        .oneshot(request.body(Body::from(body.to_string())).unwrap())
        .await
        .unwrap();
    let status = response.status().as_u16();
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

# #[tokio::main(flavor = "current_thread")]
# async fn main() {
let manager = AsyncDatabaseManager::new("sqlite::memory:", DatabaseOptions::default());
manager.connect().await.unwrap();
let db: DatabaseConnection = manager.connection().unwrap().clone();
let schema = Schema::new(DbBackend::Sqlite);
for table in [
    schema.create_table_from_entity(user::Entity),
    schema.create_table_from_entity(user_webauthn_credential_model::Entity),
] {
    db.execute(&table).await.unwrap();
}

let service: UserAuthService<user::Entity> = UserAuthService::new(
    AuthSettings::load_from(SettingsSources::new().with_envs([
        ("AUTH_AUTO_ACTIVATE", "true"),
        ("AUTH_WEBAUTHN_ENABLED", "true"),
        ("AUTH_WEBAUTHN_RP_ID", "example.com"),
        ("AUTH_WEBAUTHN_RP_NAME", "My App"),
    ]))
    .unwrap(),
    JwtSettings::load_from(SettingsSources::new().with_envs([(
        "JWT_SECRET",
        "a-secret-with-at-least-32-bytes!!",
    )]))
    .unwrap(),
    UserAuthServiceOptions {
        passwords: PasswordUtils::new(4, true),
        db: Some(db.clone()),
        ..UserAuthServiceOptions::default()
    },
)
.unwrap();
let app: Router = make_auth_router(
    service,
    db,
    AuthRouterOptions {
        webauthn: Some(WebAuthnServiceOptions::default()),
        ..AuthRouterOptions::default()
    },
);

let (_, signup) = send(&app, "POST", "/auth/signup", None,
    json!({"email": "ana@example.com", "password": "Str0ng-pass!", "name": "Ana"})).await;
let access = signup["access_token"].as_str().unwrap();

let (status, _) = send(&app, "POST", "/auth/webauthn/register/begin", Some(access),
    json!({"current_password": "wrong"})).await;
assert_eq!(status, 401, "the token alone does not register a passkey");

let (status, begun) = send(&app, "POST", "/auth/webauthn/register/begin", Some(access),
    json!({"current_password": "Str0ng-pass!"})).await;
assert_eq!(status, 200);
let options = &begun["options"]["publicKey"];
assert_eq!(options["rp"], json!({"name": "My App", "id": "example.com"}));
assert_eq!(options["user"]["displayName"], "Ana");
assert_eq!(options["pubKeyCredParams"].as_array().unwrap().len(), 3);

let (status, login) = send(&app, "POST", "/auth/webauthn/authenticate/begin", None, json!({})).await;
assert_eq!(status, 200);
assert_eq!(login["options"]["publicKey"]["allowCredentials"], json!([]));

let (status, refused) = send(&app, "POST", "/auth/webauthn/authenticate/complete", None,
    json!({"challenge_id": "unknown", "credential": {}})).await;
assert_eq!(status, 401);
assert_eq!(refused["detail"], "WebAuthn challenge is unknown or expired");

let (status, listed) = send(&app, "GET", "/auth/webauthn/credentials", Some(access), Value::Null).await;
assert_eq!((status, listed), (200, json!([])));
# }
```

Each ceremony's *complete* takes the `credential` as the browser serialized
it; the frontend calls `navigator.credentials.create({publicKey:
options.publicKey})` (or `.get`) and sends `credential.toJSON()` along with
the `challenge_id`.

| Route | Authentication | Response |
| --- | --- | --- |
| `POST /auth/webauthn/register/begin` | access token, `current_password` and, with MFA, `code` | `200` with `challenge_id` and `options` |
| `POST /auth/webauthn/register/complete` | access token | `200` with the stored credential; `422` for an authenticator already registered |
| `POST /auth/webauthn/authenticate/begin` | none; optional `email` | `200`; an unknown e-mail gets the same empty list |
| `POST /auth/webauthn/authenticate/complete` | the signature | `200` with the token pair, `amr` `["hwk"]`, no MFA challenge |
| `GET /auth/webauthn/credentials` | access token | `200` with the list, empty when there is none |
| `POST /auth/webauthn/credentials/delete` | access token and `credential_id` (base64url) | `204`; `404` for another account's credential |

Registration asks for the password, and the second factor of an account
with MFA, before it issues the challenge: a passkey signs in without either,
so a leaked access token cannot become a credential that outlives it. The
code is spent and the spend committed right there, on the same `mfa:<id>`
budget as `/mfa/verify`.

A signature counter that did not advance is the cloned-authenticator signal
and refuses the login; authenticators that always send `0` (most synced
passkeys) are exempt.

## Account recovery

Building the `WebAuthnService` turns `webauthn_credentials` on in the
service, and `revoke_user_passkeys(session, user_id)` then deletes the
table's rows in the caller's session, before the `add_passkey_revoker`
stores. Password reset and `mfa_reset` call it by default: whoever recovers
the account removes the passkeys somebody else may have registered while
holding it.

## Ceremony state

`WebAuthnServiceOptions::challenge_store` is where the state waits. The
default, `MemoryWebAuthnChallengeStore`, fits a single process. With
replicas, use `RedisWebAuthnChallengeStore` (`cache` feature): `SET` with
`EX` and `GETDEL`, Python's JSON, so a ceremony begun on a Python service
completes on a Rust one through the same Redis.

```rust
# #[cfg(feature = "cache")]
# fn build(redis: tempest_rust_sdk::cache::RedisClient) {
use std::sync::Arc;

use tempest_rust_sdk::auth::webauthn::{RedisWebAuthnChallengeStore, WebAuthnServiceOptions};

let options = WebAuthnServiceOptions {
    challenge_store: Some(Arc::new(RedisWebAuthnChallengeStore::new(redis, "webauthn"))),
    ..WebAuthnServiceOptions::default()
};
# let _ = options;
# }
```

## Through the service

`WebAuthnService::new(service, options)` gives the same operations outside
the router: `register_begin`, `register_complete`, `authenticate_begin`,
`authenticate_complete`, `list_credentials` and `delete_credential`, each
taking the caller's `AuthSession`, which commits.

## Different from Python

- The registration options offer ES256 (`-7`), EdDSA (`-8`) and RS256
  (`-257`), the three this crate verifies (D41). Python also offers ES384,
  ES512, PS256 and ML-DSA, everything the installed `cryptography`
  verifies.
- A key of another algorithm is refused at registration (`401 "invalid
  WebAuthn registration"`). `fido2` stores it and only fails at login, when
  the user can no longer pick another authenticator.
- RSA takes a 1024 to 16384-bit modulus; `cryptography` has no ceiling.
- A binary field of the browser's response that is not a base64url string
  (a number, a list) is refused. `fido2` turns those values into bytes.
- The display name the browser shows comes from any `name` column of the
  user; in Python, only with `NameMixin`.
- `make_auth_router` takes `WebAuthnServiceOptions` and builds the service
  over its own `UserAuthService`, instead of a ready `WebAuthnService`; the
  effect on `revoke_user_passkeys` is the same.

## Recap

- `user_webauthn_credential_model` and `AUTH_WEBAUTHN_*`, with `RP_ID`
  required.
- `AuthRouterOptions::webauthn` mounts six routes; registering asks for the
  password and MFA, signing in returns the pair with `amr` `["hwk"]`.
- `revoke_user_passkeys` deletes the passkeys on account recovery.
- State in memory for one process, in Redis for several.
