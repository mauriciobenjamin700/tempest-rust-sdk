# Password and e-mail

`make_auth_router` also mounts Python's password and e-mail routes: reset by
link, password change while logged in, e-mail change, re-verification of the
address and recovery of an account without its mailbox. Status, body,
`Set-Cookie`, e-mails (the HTML byte for byte) and written rows are the
`tempest-fastapi-sdk` ones. This page builds on the service and router of
[Signup, activation and login](auth-flows.md).

## The routes

| Route | Authentication | Answer |
| --- | --- | --- |
| `POST /auth/password-reset/request` | none | `202`, the same message for any address |
| `POST /auth/password-reset/confirm` | the link's token | `200` with the pair (`amr` `["email"]`), or the MFA challenge |
| `POST /auth/password-change` | access token | `200` with the new pair, or the MFA challenge |
| `POST /auth/email-change/request` | access token | `202`; the link goes to the **new** address |
| `POST /auth/email-change/confirm` | the link's token | `200`; the old address gets a notice |
| `POST /auth/email-verify/request` | access token | `202`; the link goes to the current address |
| `POST /auth/email-verify/confirm` | the link's token | `200`; the account becomes active |
| `POST /auth/email-recovery/request` | password (and second factor) | `202`; only with `AUTH_EMAIL_RECOVERY_ENABLED` |

The unauthenticated `request` routes always answer the same, whether they
find the account or not: unknown address, wrong password, an account that
refuses links and a send the mail server refused are all the same `202`.
Link tokens have at least 16 characters; fewer is a `422` before any query.

## Example

Without a mailer and with `ENV=test`, the link comes back in the body, which
makes the whole flow visible in a test:

```rust
# mod user {
#     use sea_orm::entity::prelude::*;
#     #[tempest_rust_sdk::db::model(name = "UserModel", user)]
#     #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#     #[sea_orm(table_name = "users")]
#     pub struct Model {}
#     #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
#     pub enum Relation {}
# }
use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::Request;
use sea_orm::{ConnectionTrait, DatabaseConnection, DbBackend, Schema};
use serde_json::Value;
use tempest_rust_sdk::auth::PasswordUtils;
use tempest_rust_sdk::auth::router::{AuthRouterOptions, make_auth_router};
use tempest_rust_sdk::auth::service::{UserAuthService, UserAuthServiceOptions};
use tempest_rust_sdk::db::{AsyncDatabaseManager, DatabaseOptions, user_refresh_token_model, user_token_model};
use tempest_rust_sdk::settings::{AuthSettings, BaseAppSettings, JwtSettings, SettingsSources};
use tower::ServiceExt;

async fn post(app: &Router, path: &str, body: &str) -> (u16, Value) {
    let response = app
        .clone()
        .oneshot(
            Request::post(path)
                .header("content-type", "application/json")
                .body(Body::from(body.to_owned()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status().as_u16();
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    (status, serde_json::from_slice(&bytes).unwrap())
}

# #[tokio::main(flavor = "current_thread")]
# async fn main() {
let manager = AsyncDatabaseManager::new("sqlite::memory:", DatabaseOptions::default());
manager.connect().await.unwrap();
let db: DatabaseConnection = manager.connection().unwrap().clone();
let schema = Schema::new(DbBackend::Sqlite);
for table in [
    schema.create_table_from_entity(user::Entity),
    schema.create_table_from_entity(user_token_model::Entity),
    schema.create_table_from_entity(user_refresh_token_model::Entity),
] {
    db.execute(&table).await.unwrap();
}
let service: UserAuthService<user::Entity> = UserAuthService::new(
    AuthSettings::load_from(SettingsSources::new().with_envs([("AUTH_AUTO_ACTIVATE", "true")])).unwrap(),
    JwtSettings::load_from(
        SettingsSources::new().with_envs([("JWT_SECRET", "a-secret-with-at-least-32-bytes!!")]),
    )
    .unwrap(),
    UserAuthServiceOptions {
        passwords: PasswordUtils::new(4, true),
        db: Some(db.clone()),
        environment: Some("test".to_owned()),
        ..UserAuthServiceOptions::default()
    },
)
.unwrap();
let app: Router = make_auth_router(service, db, AuthRouterOptions::default());

post(&app, "/auth/signup", r#"{"email": "ana@example.com", "password": "Str0ng-pass!"}"#).await;
let (status, body) = post(&app, "/auth/password-reset/request", r#"{"email": "ana@example.com"}"#).await;
assert_eq!(status, 202);
let link: &str = body["reset_url"].as_str().unwrap();
let token: &str = link.split("token=").nth(1).unwrap();

let confirm = format!(r#"{{"token": "{token}", "new_password": "N3w-passw0rd!"}}"#);
let (status, body) = post(&app, "/auth/password-reset/confirm", &confirm).await;
assert_eq!(status, 200);
assert!(body["access_token"].is_string());

let (status, _) = post(&app, "/auth/password-reset/confirm", &confirm).await;
assert_eq!(status, 401);
# }
```

## What ends sessions

Password and address are credentials, so the flows that change them end the
user's sessions in the same transaction, as in Python:

| Flow | Refresh tokens and `add_session_revoker` | Passkeys ([credential table](auth-webauthn.md) and `add_passkey_revoker`) |
| --- | --- | --- |
| `confirm_password_reset` | yes | yes: it is account recovery |
| `change_password` | yes, the caller's own included | no |
| `confirm_email_change` | yes | no |

An access token already issued lives until its TTL ends.
`POST /auth/password-change` returns a new pair after the revocation, with
the `amr` of the calling token minus the second factor (or `["pwd"]`); a
caller that came with the access cookie gets the pair in cookies. Each
service method takes `false` in `revoke_sessions` (and `revoke_passkeys`)
for a caller that ends the sessions some other way.

## E-mails

With a mailer, each link is rendered with Python's template
(`password_reset.html`, `email_change.html`, `email_verification.html` and,
for the notice to the old address, `email_changed_notice.html`), in the
user's language and with `?lang=` on the link. The change notice goes out
with `AUTH_EMAIL_CHANGE_NOTIFY_OLD` (on by default); if it cannot go out, the
change is not written and the same link works later.

A refused send on e-mail change or re-verification answers
`503 EMAIL_UNAVAILABLE` and stores no token: the caller is authenticated,
there is nothing to enumerate. On password reset, the same refused send
becomes the usual `202`.

!!! info "Links in the response only outside production"
    Without a mailer, or with `AUTH_RETURN_TOKEN_IN_RESPONSE`, the links come
    back in the body (`reset_url`, `confirm_url`). Outside `ENV=development`
    or `ENV=test` these routes answer `503 INTEGRATION_DISABLED` before
    looking the account up. A link that only comes back in the response does
    not prove the mailbox, so it does not write `email_verified_at`.

## E-mail recovery and the second factor

`POST /auth/email-recovery/request` moves an account whose owner lost the
mailbox: they prove the password and, with MFA, the code. The password
spends the same budgets as `/auth/login` (per e-mail and, with
`login_ip_throttle`, per IP), so the route is no way around them.

The second factor plugs in through the `SecondFactor` trait, in
`AuthRouterOptions::second_factor`. It is the same point
`POST /auth/password-change` uses: an account with MFA and no `code` changes
the password and gets the `/login` challenge (through `mfa_challenge`); with
a wrong `code`, `401` and nothing changes; with the right one, the pair
carries `amr` `["pwd", "otp"]`. Without `second_factor`, the router uses the
service's `MfaSecondFactor` (TOTP or recovery code under `mfa_throttle`, see
[Second factor (MFA)](auth-mfa.md)); without the `mfa` feature, no account
has MFA and the `code` and `mfa_code` fields are ignored. The trait is there
to swap the MFA for another:

```rust
use tempest_rust_sdk::auth::service::{AuthSession, SecondFactor};
use tempest_rust_sdk::core::BoxFuture;
use tempest_rust_sdk::exceptions::AppError;

struct Account {
    totp_enabled: bool,
}

struct Totp;

impl SecondFactor<Account> for Totp {
    fn is_enrolled(&self, user: &Account) -> bool {
        user.totp_enabled
    }

    fn verify<'a>(
        &'a self,
        _session: &'a mut AuthSession,
        _user: &'a Account,
        code: &'a str,
    ) -> BoxFuture<'a, Result<bool, AppError>> {
        Box::pin(async move { Ok(code == "123456") })
    }
}

assert!(Totp.is_enrolled(&Account { totp_enabled: true }));
```

`verify` spends the code (the TOTP step or the recovery code) under the
per-account budget and answers `429 MFA_THROTTLED` once it is spent; on
recovery that becomes the same `202` as the other failures.

## Through the service

The routes are thin: each calls one `UserAuthService` method and commits the
`AuthSession`. For a flow of your own (a page, a job), call it directly:

| Method | Python |
| --- | --- |
| `request_password_reset(session, email)` | `request_password_reset` |
| `confirm_password_reset(session, token, new_password, revoke_sessions, revoke_passkeys)` | `confirm_password_reset` |
| `change_password(session, user, current_password, new_password, revoke_sessions)` | `change_password` |
| `request_email_change(session, user, current_password, new_email)` | `request_email_change` |
| `confirm_email_change(session, token, revoke_sessions)` | `confirm_email_change` |
| `request_email_verification(session, user)` | `request_email_verification` |
| `confirm_email_verification(session, token)` | `confirm_email_verification` |
| `request_email_recovery(session, email, new_email, current_password, EmailRecoveryOptions)` | `request_email_recovery` |
| `verify_current_password(user, password)` | the `401` they all repeat |

What Python takes as `recovery_code_model` and `mfa_throttle` comes in the
`second_factor` of `EmailRecoveryOptions`.

## Recap

- Reset, password change, e-mail change and verification and recovery come
  from the same router, with Python's answers.
- Changing the password or the address ends the sessions; the reset also
  deletes the passkeys.
- The e-mails come from Python's templates, byte for byte.
- MFA plugs in through `SecondFactor` and `mfa_challenge`; both default to
  the service's, and without the `mfa` feature no one has a second factor.
