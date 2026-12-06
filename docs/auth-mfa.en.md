# Second factor (MFA)

With `AUTH_MFA_ENABLED`, `make_auth_router` mounts Python's TOTP routes and
the login of an account with MFA stops halfway: it answers
`mfa_required: true` and an `mfa_token`, which only becomes a token pair
together with a code from the authenticator app or a recovery code.
Statuses, bodies, cookies, stored rows and the codes themselves are those of
`tempest-fastapi-sdk`.

```toml
[dependencies]
tempest-rust-sdk = { version = "0.0.0", features = ["auth", "api", "sqlite", "settings", "mfa"] }
```

Without the `mfa` feature no account counts as enrolled: there is no way to
check a code, so login stays one step, as with the kill-switch off.

## The user model

`#[model(..., user, mfa)]` adds the columns of Python's `MFAMixin`:
`totp_secret` (a secret column), `totp_enabled_at` and `totp_last_step`. The
recovery codes live in `db::user_recovery_code_model`, under the default
name `user_recovery_codes`; only the SHA-256 of each code is stored.

```rust
mod user {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "UserModel", user, mfa)]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "users")]
    pub struct Model {}

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}
```

The service finds the columns by name, as Python's
`isinstance(user, MFAMixin)` does: a table without them never has MFA, and
`mfa_enroll` on it is a `500`.

## Enrollment, login and verification

```rust
# mod user {
#     use sea_orm::entity::prelude::*;
#     #[tempest_rust_sdk::db::model(name = "UserModel", user, mfa)]
#     #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#     #[sea_orm(table_name = "users")]
#     pub struct Model {}
#     #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
#     pub enum Relation {}
# }
use std::sync::Arc;

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::Request;
use chrono::{DateTime, Utc};
use sea_orm::{ConnectionTrait, DatabaseConnection, DbBackend, Schema};
use serde_json::{Value, json};
use tempest_rust_sdk::auth::router::{AuthRouterOptions, make_auth_router};
use tempest_rust_sdk::auth::service::{UserAuthService, UserAuthServiceOptions};
use tempest_rust_sdk::auth::PasswordUtils;
use tempest_rust_sdk::db::{AsyncDatabaseManager, DatabaseOptions, user_recovery_code_model};
use tempest_rust_sdk::settings::{AuthSettings, BaseAppSettings, JwtSettings, SettingsSources};
use tower::ServiceExt;

async fn post(app: &Router, path: &str, bearer: Option<&str>, body: Value) -> (u16, Value) {
    let mut request = Request::post(path).header("content-type", "application/json");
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
    schema.create_table_from_entity(user_recovery_code_model::Entity),
] {
    db.execute(&table).await.unwrap();
}

let now: DateTime<Utc> = "2026-01-01T00:00:00Z".parse().unwrap();
let service: UserAuthService<user::Entity> = UserAuthService::new(
    AuthSettings::load_from(SettingsSources::new().with_envs([
        ("AUTH_AUTO_ACTIVATE", "true"),
        ("AUTH_MFA_ENABLED", "true"),
        ("AUTH_MFA_ISSUER", "My App"),
    ]))
    .unwrap(),
    JwtSettings::load_from(SettingsSources::new().with_envs([
        ("JWT_SECRET", "a-secret-with-at-least-32-bytes!!"),
        ("JWT_ACCESS_TTL_SECONDS", "315360000"),
    ]))
    .unwrap(),
    UserAuthServiceOptions {
        passwords: PasswordUtils::new(4, true),
        db: Some(db.clone()),
        clock: Arc::new(move || now),
        totp_secret_factory: Arc::new(|| "GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ".to_owned()),
        ..UserAuthServiceOptions::default()
    },
)
.unwrap();
let app: Router = make_auth_router(service, db, AuthRouterOptions::default());
let account = json!({"email": "ana@example.com", "password": "Str0ng-pass!"});

let (_, signup) = post(&app, "/auth/signup", None, account.clone()).await;
let access = signup["access_token"].as_str().unwrap();

let (status, enrollment) = post(&app, "/auth/mfa/enroll", Some(access), json!({})).await;
assert_eq!(status, 200);
assert_eq!(enrollment["recovery_codes"].as_array().unwrap().len(), 10);
assert_eq!(enrollment["secret"], "GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ");
let code_now = "745690";

let (status, _) = post(&app, "/auth/mfa/confirm", Some(access), json!({"code": code_now})).await;
assert_eq!(status, 200);

let (_, challenge) = post(&app, "/auth/login", None, account).await;
assert_eq!(challenge["mfa_required"], true);
let mfa_token = challenge["mfa_token"].as_str().unwrap();

let (status, _) = post(&app, "/auth/mfa/verify", None, json!({"mfa_token": mfa_token, "code": code_now})).await;
assert_eq!(status, 401, "the confirming code is spent");
let recovery = enrollment["recovery_codes"][0].as_str().unwrap();
let (status, pair) = post(&app, "/auth/mfa/verify", None, json!({"mfa_token": mfa_token, "code": recovery})).await;
assert_eq!(status, 200);
assert!(pair["access_token"].is_string());
# }
```

A code is single use: the accepted step goes to `totp_last_step` in a
conditional update, and a code of the same step or an earlier one is
refused even inside the window. That is why the code that confirmed the
enrollment does not open the first login.

| Route | Authentication | Response |
| --- | --- | --- |
| `POST /auth/mfa/enroll` | access token | `200` with `secret`, `provisioning_uri`, `provisioning_qr` (`null`) and `recovery_codes`; `409 MFA_ALREADY_ENROLLED` with MFA active |
| `POST /auth/mfa/confirm` | access token | `200` with a new pair (`amr` `["pwd", "otp"]`), in cookies when the caller came by cookie; revokes the other sessions |
| `POST /auth/mfa/verify` | `mfa_token` in the body | `200` with the pair; the `amr` is step one's plus `otp` |
| `POST /auth/mfa/disable` | access token, password and code | `204` |

Login, activation (`["email"]`) and password reset stop at the challenge
through the router's `mfa_challenge`, which defaults to the service's:
`is_mfa_enrolled` and `issue_mfa_token`. `AUTH_MFA_TOKEN_TTL_SECONDS` sets
the `mfa_token` lifetime; `AUTH_MFA_VERIFY_WINDOW`, the clock tolerance in
30-second steps.

!!! danger "The enroll response is the secret"
    `secret`, `provisioning_uri` and the recovery codes show up once. The QR
    code is up to the client (`provisioning_qr` is always `null`, D21).

`POST /auth/password-change` and `POST /auth/email-recovery/request` (page
[Password and e-mail](auth-account.md)) ask an enrolled account for its code
through `MfaSecondFactor`, which `make_auth_router` installs when
`AuthRouterOptions::second_factor` is `None`: a TOTP or recovery code, on the
same budget as `/mfa/verify`. It is the `reauthenticate` with
`recovery_code_model` and `mfa_throttle` that Python's route calls.

## Throttle

`mfa_throttle` (default: 5 failures per 15 minutes, in memory) counts per
account, key `mfa:<user_id>`, not per `mfa_token`: a new login does not hand
the budget back. The attempt is reserved before the code is checked, and the
one past the limit answers `429 MFA_THROTTLED` with `Retry-After`, even with
the right code; a success resets the count.

## Through the service

| Method | What it does |
| --- | --- |
| `is_mfa_enrolled(user)` | Enrolled, and `AUTH_MFA_ENABLED` is on. |
| `issue_mfa_token(user, amr)` / `second_factor_amr(token)` | Step one's token and the `amr` of the session step two opens. |
| `mfa_enroll`, `mfa_confirm`, `mfa_verify`, `mfa_disable` | What the routes call. |
| `reauthenticate(session, user, password, ReauthenticateOptions)` | Password and, with MFA, a code: fresh proof before a sensitive change. |
| `change_password_with_mfa(...)` | Replaces the password with the code standing in for the current one; the policy runs first, so a refused password never burns a code. |
| `mfa_reset(session, user, MfaResetOptions)` | Switches MFA off without proof: the operator's path, never a route the account holder reaches. |
| `verify_mfa_code` / `claim_totp_step` | The check they all share, for a flow of your own. |

`recovery_codes: true` in `ReauthenticateOptions` and
`ChangePasswordWithMfaOptions` is Python's `recovery_code_model=`: recovery
codes are accepted too. The table is fixed, so the routes ask for nothing.

## Different from Python

- `provisioning_qr` is always `null`: the `segno` QR code is not ported
  (D21).
- `POST /auth/mfa/disable` draws on the `mfa_throttle` budget. In Python the
  route checks the code outside it, and whoever holds the token and the
  password guesses codes without limit.
- A recovery code is spent by a conditional update (`used_at IS NULL`).
  Python reads the row and then writes, and two requests with the same code
  can both pass.
- A user table without the `MFAMixin` columns gives a `500` in
  `mfa_enroll`, as Python's `TypeError`; in the other methods it just never
  has MFA.

## Recap

- `#[model(..., user, mfa)]` and `user_recovery_code_model`.
- `AUTH_MFA_ENABLED` mounts `enroll`, `confirm`, `verify` and `disable` and
  makes login stop at the challenge.
- Single-use TOTP codes, single-use recovery codes, a per-account throttle.
- `reauthenticate`, `change_password_with_mfa` and `mfa_reset` for the flows
  outside the routes.
