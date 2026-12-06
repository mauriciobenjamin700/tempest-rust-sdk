# Signup, activation and login

`UserAuthService` and `make_auth_router` build the Python account flow:
signup, activation through an e-mailed link, login, refresh with family
rotation, logout and `GET /me`, with the tokens in the body, in cookies or
both. The responses, the cookies, the e-mails sent and the rows written are
those of `tempest-fastapi-sdk`: a front end that talks to the Python backend
talks to this one unchanged.

```toml
[dependencies]
tempest-rust-sdk = { version = "0.0.0", features = ["auth", "api", "sqlite", "settings", "email"] }
```

`email` is optional: without it there is no `EmailUtils`, but any type that
implements `AuthMailer` works.

## The user model

The user table is yours. `#[model(..., user)]` adds the columns of Python's
`BaseUserModel` (unique `email`, `hashed_password`, `is_admin`,
`last_login_at`, `email_verified_at`) to those of `BaseModel`, and you declare
your own after them:

```rust
mod user {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "UserModel", user)]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "users")]
    pub struct Model {
        pub name: Option<String>,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}
```

A `name` column takes the signup `name`, and a `locale` column picks the
language of that user's e-mails, as in Python.

The link table (`user_tokens`) and the refresh table (`user_refresh_tokens`)
ship ready in `db::user_token_model` and `db::user_refresh_token_model`, with
Python's default names.

## The service and the router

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
use tempest_rust_sdk::auth::PasswordUtils;
use tempest_rust_sdk::auth::router::{AuthRouterOptions, make_auth_router};
use tempest_rust_sdk::auth::service::{UserAuthService, UserAuthServiceOptions};
use tempest_rust_sdk::db::{AsyncDatabaseManager, DatabaseOptions, user_refresh_token_model, user_token_model};
use tempest_rust_sdk::settings::{AuthSettings, BaseAppSettings, JwtSettings, SettingsSources};
use tower::ServiceExt;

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

let auth = AuthSettings::load_from(
    SettingsSources::new().with_envs([("AUTH_AUTO_ACTIVATE", "true")]),
)
.unwrap();
let jwt = JwtSettings::load_from(
    SettingsSources::new().with_envs([("JWT_SECRET", "a-secret-with-at-least-32-bytes!!")]),
)
.unwrap();
let service: UserAuthService<user::Entity> = UserAuthService::new(
    auth,
    jwt,
    UserAuthServiceOptions {
        passwords: PasswordUtils::new(4, true),
        db: Some(db.clone()),
        refresh_tokens: true,
        ..UserAuthServiceOptions::default()
    },
)
.unwrap();
let app: Router = make_auth_router(service, db, AuthRouterOptions::default());

let response = app
    .oneshot(
        Request::post("/auth/signup")
            .header("content-type", "application/json")
            .body(Body::from(r#"{"email": "Ana@Example.com", "password": "Str0ng-pass!"}"#))
            .unwrap(),
    )
    .await
    .unwrap();
assert_eq!(response.status(), 201);
let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
assert!(std::str::from_utf8(&body).unwrap().contains(r#""activation_required":false"#));
# }
```

`UserAuthService::new` takes the two settings fragments and a
`UserAuthServiceOptions`, Python's kwargs under the same names. The ones
that change the flow most:

| Option | What it does |
| --- | --- |
| `email` | The mailer (`Arc<dyn AuthMailer>`). Without one the link comes back in the response, but only with `ENV` `development` or `test`. |
| `refresh_tokens` | `true` stores the refresh token as an opaque token in `user_refresh_tokens`: single use, rotated by family, revocable. `false` keeps the stateless JWT. It is Python's `refresh_token_model`. |
| `refuses_email_link` | Per-account predicate: a matching account neither gets nor uses e-mailed links. |
| `db` | The pool `GET /me` loads the user from. |
| `clock`, `uuid_factory`, `token_factory` | Clock, ids and tokens. The contract test pins all three; production keeps the defaults. |

The router takes the service and the connection: each request opens its own
`AuthSession`, a transaction the handler commits at the end. The routes
already carry the `prefix` (`/auth` by default), so the result goes into the
app with `merge`.

| Route | Mounted when | Answer |
| --- | --- | --- |
| `POST /auth/signup` | `AUTH_SIGNUP_ENABLED` (or `allow_signup`) | `201` |
| `POST /auth/activate/{token}` | always | `200` with the pair, or the MFA challenge |
| `POST /auth/activation/request` | always | `202`, the same message for any address |
| `POST /auth/login`, `POST /auth/refresh` | `bearer` or `both` delivery | `200` |
| `POST /auth/logout` | `bearer` or `both` delivery with `refresh_tokens` | `204` |
| `GET /auth/me` | always | `200` with the account, `401`, or `403` for an inactive account |
| cookie `login`, `refresh`, `logout` | `cookie` delivery (same paths) or `both` (under `/auth/cookie`) | tokens in cookies only |

!!! info "Rotated refresh"
    With `refresh_tokens`, each refresh spends the token in a single
    conditional update and issues the next one in the same family.
    Presenting a spent token revokes the whole family, committed before the
    `401`: it is the sign the token leaked.

## Token delivery

`AUTH_TOKEN_DELIVERY` picks where the tokens go. In `cookie`, the body
carries only the `user_id` and the tokens leave as `HttpOnly` `Set-Cookie`;
the refresh cookie lives at the router's path, so it only reaches the refresh
and logout routes. `apply_auth_cookies` and `clear_auth_cookies` (module
`auth::token_delivery`) are the functions the router uses, for a route of
your own that issues tokens.

## E-mail

With a mailer, the activation link goes by e-mail, rendered with Python's
templates (`activation.html` in `pt-BR` and `en-US`) and with the
`AUTH_EMAIL_BRAND_*` branding. The HTML comes out byte for byte the Jinja2
one. `EmailUtils` implements `AuthMailer`; for another transport, implement
the trait:

```rust
use serde_json::Value;
use tempest_rust_sdk::auth::service::AuthMailer;
use tempest_rust_sdk::core::BoxFuture;
use tempest_rust_sdk::email::EmailTemplates;
use tempest_rust_sdk::exceptions::AppError;

struct LogMailer {
    templates: EmailTemplates,
}

impl AuthMailer for LogMailer {
    fn send<'a>(
        &'a self,
        to: &'a str,
        subject: &'a str,
        _body: &'a str,
        _html: &'a str,
    ) -> BoxFuture<'a, Result<(), AppError>> {
        Box::pin(async move {
            println!("to {to}: {subject}");
            Ok(())
        })
    }

    fn render_template(&self, name: &str, context: &Value, locale: Option<&str>) -> Result<String, AppError> {
        self.templates.render(name, context, locale).map_err(|_| AppError::default())
    }
}

let mailer = LogMailer { templates: EmailTemplates::new(None) };
let html = mailer
    .render_template(
        "activation.html",
        &serde_json::json!({"user": {"email": "ana@example.com"}, "activation_url": "https://app.io/a?t=1", "expires_at_str": "x"}),
        Some("en-US"),
    )
    .unwrap();
assert!(html.contains("https://app.io/a?t=1"));
```

With `AUTH_SEND_EMAILS_IN_BACKGROUND`, the send happens after the response,
as FastAPI's `BackgroundTasks`: the router keeps the handler's sends and
fires them only when it answered successfully. A failure there goes to the
log with the recipient's domain, never the address.

!!! warning "Links in the response only outside production"
    Without a mailer, or with `AUTH_RETURN_TOKEN_IN_RESPONSE`, the link comes
    back in the body. Outside `ENV=development` or `ENV=test`, signup and
    resend answer `503 INTEGRATION_DISABLED` instead: an activation link in
    the response is anyone's account.

## Throttles

Login counts failures per e-mail (5 per 15 minutes by default, in memory)
and, with `login_ip_throttle`, attempts in flight per IP; signup counts per IP
with `signup_throttle`. Past the budget: `429` with `Retry-After`,
`LOGIN_THROTTLED` or `SIGNUP_THROTTLED`. `LoginThrottleOption::Disabled`
turns the e-mail one off, as `login_throttle=False`.

## Extension points

- `signup_schema::<S>()` swaps the signup body for a schema of yours that
  implements `SignupPayload`; the extra fields that are user columns go into
  the insert.
- `on_signup` runs after the insert and before the commit, in the same
  transaction.
- `mfa_challenge` decides whether login stops at a second factor. Without
  it the service's own applies (`is_mfa_enrolled`, then `issue_mfa_token`):
  see [Second factor (MFA)](auth-mfa.md).
- `add_session_revoker` and `add_passkey_revoker` register where else a
  session or a passkey lives, so `revoke_user_sessions` and
  `admin_set_password` end them all.
- `issue_token`, `consume_token`, `peek_token`, `send_email` and
  `render_email` are public: password reset and e-mail change
  ([Password and e-mail](auth-account.md)) use the same pieces.

## Differences from Python

- `GET /me` with a valid token whose `sub` is not a UUID answers `401`. In
  Python the router's loader runs `UUID(sub)` and answers `500`.
- The signup e-mail is validated as `email-validator` does on its ASCII
  path. An address with a non-ASCII character is taken as written: no NFC
  normalization (`jose` plus a combining accent stays decomposed; Python
  composes it into `josé`) and no IDNA check of the domain.
- `fields` with `null` leaves the column at the database default instead of
  writing an explicit `NULL`.
- Overriding `issue_token_pair` in a subclass does not exist: the MFA
  challenge comes in through `mfa_challenge` (the service's, by default)
  and the `amr` is always forwarded.
- The service's `require_authenticated`, `require_active` and
  `require_admin` are the `auth` functions (`require_active(user, options)`);
  the service has `require_active_user`, with its inactive-account error.

## Recap

- `#[model(..., user)]` declares the user table; the token tables ship
  ready.
- `UserAuthService` does signup, activation, login, refresh with rotation and
  revocation, with Python's errors and messages.
- `make_auth_router` mounts the routes, with tokens in the body, in cookies
  or both, and the login and signup throttles.
- The e-mails come out as Python's, now or after the response.
