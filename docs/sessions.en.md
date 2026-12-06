# Server-side sessions

The `sessions` feature is the alternative to the JWT flow: the cookie carries
only an opaque id, and the session (user, lifetime, IP, `User-Agent`, an
application data bag) lives in a store. Revoking is deleting the row: the
user is signed out everywhere at once, with no waiting for an access token to
expire. It is the port of `tempest_fastapi_sdk.sessions`.

```toml
[dependencies]
tempest-rust-sdk = { version = "0.0.0", features = ["sessions"] }
```

The feature turns on `api`, `auth`, `cache` and `settings`: the router uses
HTTP, the id is an opaque token from `auth`, the production store is Redis
and the configuration comes from `SessionSettings`.

!!! tip "One Redis, two SDKs"
    `RedisSessionStore` writes the same key, the same JSON and the same TTL as
    the Python store. A Python and a Rust service share one Redis: a session
    opened by one is read, renewed and revoked by the other. The contract test
    runs the same script (login, read, renewal, id rotation, revoking one and
    all, expiry) on both SDKs against a real Redis, with the clock and the ids
    pinned, and compares the response and Redis at every step.

## The store

The store keeps the `Session` under the **SHA-256 hash** of the cookie; the
cookie text is stored nowhere. A leak of the store yields no usable session.

```rust
use std::sync::Arc;
use tempest_rust_sdk::cache::AsyncRedisManager;
use tempest_rust_sdk::sessions::{
    MemorySessionStore, RedisSessionStore, RedisSessionStoreOptions, SessionStore,
};

let dev: Arc<dyn SessionStore> = Arc::new(MemorySessionStore::new());

let redis: AsyncRedisManager = AsyncRedisManager::new("redis://127.0.0.1:6379/0");
let production: Arc<dyn SessionStore> = Arc::new(RedisSessionStore::new(
    redis.client_proxy(),
    RedisSessionStoreOptions::default(),
));
# let _ = (dev, production);
```

- `MemorySessionStore` is for development, tests and a single replica.
- `RedisSessionStore` takes the `client_proxy()`, so it can be built before
  `connect` (see [Cache and Redis stores](cache.md)).
- An expired session is deleted when read; in Redis its own TTL drops it.

| Key | Type | Content |
| --- | --- | --- |
| `tempest:sess:<hash>` | string, `EX` = seconds until `expires_at` (at least 1) | the `Session` JSON, as Python's `json.dumps` writes it |
| `tempest:user:<user_id>` | set | the hashes of the user's sessions |

Change the `tempest:` prefix with `RedisSessionStoreOptions::prefix`.

## The service

`SessionAuth` runs the lifecycle. It checks the password against **your**
user table through a `SessionUserLoader`: the crate does not know your model
(D20, D33).

```rust
use std::sync::Arc;
use chrono::{DateTime, Utc};
use tempest_rust_sdk::AppError;
use tempest_rust_sdk::core::BoxFuture;
use tempest_rust_sdk::sessions::{
    LoginOptions, MemorySessionStore, SessionAuth, SessionLoginUser, SessionUserLoader,
};
use tempest_rust_sdk::settings::{BaseAppSettings, SessionSettings, SettingsSources};
use uuid::Uuid;

struct Users {
    ana: SessionLoginUser,
}

impl SessionUserLoader for Users {
    fn find_by_email<'a>(
        &'a self,
        email: &'a str,
    ) -> BoxFuture<'a, Result<Option<SessionLoginUser>, AppError>> {
        Box::pin(async move { Ok((email == "ana@example.com").then(|| self.ana.clone())) })
    }

    fn record_login(&self, _user_id: Uuid, _at: DateTime<Utc>) -> BoxFuture<'_, Result<(), AppError>> {
        Box::pin(async { Ok(()) })
    }
}

# tokio::runtime::Builder::new_multi_thread().enable_all().build().unwrap().block_on(async {
let users: Users = Users {
    ana: SessionLoginUser {
        id: Uuid::nil(),
        hashed_password: "$2b$04$abcdefghijklmnopqrstuujydOTSfIH/d5oUHpsygqV5X9xJLQc6e".to_owned(),
        is_active: true,
    },
};
let settings: SessionSettings = SessionSettings::load_from(SettingsSources::new()).unwrap();
let auth: SessionAuth =
    SessionAuth::with_users(Arc::new(users), Arc::new(MemorySessionStore::new()), settings);

let user: SessionLoginUser = auth.authenticate(" Ana@Example.com ", "correct horse").await.unwrap();
let (session, cookie) = auth.login(user.id, LoginOptions::default()).await.unwrap();

let resolved = auth.resolve(&cookie).await.unwrap().unwrap();
assert_eq!(resolved.session_id, session.session_id);

auth.revoke(&cookie).await.unwrap();
assert!(auth.resolve(&cookie).await.unwrap().is_none());
# });
```

- `authenticate` strips and lower-cases the e-mail and pays one bcrypt check
  on **every** refusal (unknown user, wrong password, inactive account): no
  answer comes back faster than another, and all say
  `401 invalid email or password`. On success it calls `record_login`,
  Python's `last_login_at`.
- `login` opens the session and returns the row and the id **text**, which
  goes into `Set-Cookie` and is never stored. With `SESSION_ROTATE_ON_LOGIN`
  (default), the cookie the request already carried (`previous_session_id`)
  is revoked first: session fixation is closed.
- `resolve` finds the cookie's session and renews `last_seen_at` and, with
  `SESSION_SLIDING` (default), `expires_at`. The renewal goes through
  `SessionStore::touch`, which writes only while the session still exists: a
  revoke in the middle of the request wins.
- `revoke`, `revoke_all(user_id)`, `list_sessions` and `revoke_by_public_id`
  complete the cycle.

### Without a user table

For a panel guarded by one credential from the environment,
`from_credentials` accepts a fixed pair, compared in constant time by
`StaticCredentialAuthenticator`. The default `user_id` is
`uuid5(STATIC_CREDENTIAL_NAMESPACE, username)`, the same as Python's.

```rust
use std::sync::Arc;
use tempest_rust_sdk::sessions::{LoginOptions, MemorySessionStore, SessionAuth};
use tempest_rust_sdk::settings::{BaseAppSettings, SessionSettings, SettingsSources};

# tokio::runtime::Builder::new_current_thread().build().unwrap().block_on(async {
let settings: SessionSettings = SessionSettings::load_from(SettingsSources::new()).unwrap();
let auth: SessionAuth =
    SessionAuth::from_credentials("root", "s3cret", Arc::new(MemorySessionStore::new()), settings, None)
        .unwrap();
let refused = auth
    .login_with_credentials("root", "wrong", LoginOptions::default())
    .await
    .unwrap_err();
assert_eq!(refused.message, "invalid username or password");
# });
```

For another source (LDAP, an API), implement `SessionAuthenticator` and use
`SessionAuth::with_authenticator`.

## The middleware and the extractors

`SessionMiddleware` resolves the cookie once per request and leaves a
`RequestSession` in the extensions. The extractors read it:

```rust
use std::sync::Arc;
use axum::response::Json;
use axum::routing::get;
use axum::{Extension, Router};
use serde_json::{Value, json};
use tempest_rust_sdk::sessions::{
    CurrentSession, DEFAULT_REDIRECT_STATUS, MemorySessionStore, SessionAuth, SessionDependency,
    SessionMiddleware, redirect_to_login,
};
use tempest_rust_sdk::settings::{BaseAppSettings, SessionSettings, SettingsSources};

async fn me(CurrentSession(session): CurrentSession) -> Json<Value> {
    Json(json!({"user_id": session.user_id}))
}

async fn home(session: Option<CurrentSession>) -> Json<Value> {
    Json(json!({"logged_in": session.is_some()}))
}

let settings: SessionSettings = SessionSettings::load_from(SettingsSources::new()).unwrap();
let auth: SessionAuth =
    SessionAuth::from_credentials("root", "s3cret", Arc::new(MemorySessionStore::new()), settings, None)
        .unwrap();
let to_login: SessionDependency = SessionDependency::new()
    .on_missing(redirect_to_login("/login", DEFAULT_REDIRECT_STATUS).unwrap());
let app: Router = Router::new()
    .route("/api/me", get(me))
    .route("/", get(home))
    .route("/dashboard", get(me).layer(Extension(to_login)))
    .layer(SessionMiddleware::new(auth));
```

- `CurrentSession` without a session answers `401 session required`; with a
  `SessionDependency` on the route, it answers what `on_missing` builds.
  `redirect_to_login("/login", 303)` sends the browser to
  `/login?next=/dashboard`; `redirect_to(url, status)` carries no `next`.
- `Option<CurrentSession>` is `required=False`: `None` without a session.
- `SessionDependency::session_auth(auth)` resolves the cookie in the extractor
  itself, for a route without the middleware.
- `SessionUser<U>`, with a `SessionUserAuth<U>` on the route, returns the
  **account**: it reloads the user on every request, so a deactivated
  account loses access on its next click. `require_mfa(true)` requires `otp`
  in `Session::amr` (`403 this action requires MFA`).

## The router

`make_session_router` mounts Python's five routes under `/auth/session`:

| Route | Does |
| --- | --- |
| `POST /login` | checks e-mail and password, opens the session, writes the cookie |
| `POST /logout` | revokes the current session and deletes the cookie; always `204` |
| `GET /me` | the current session |
| `GET /list` | the user's sessions, `is_current` on this one |
| `DELETE /{public_id}` | revokes one of them; your own also deletes the cookie |

```rust
use std::sync::Arc;
use axum::Router;
use tempest_rust_sdk::api::{ExceptionHandlerOptions, register_exception_handlers};
use tempest_rust_sdk::sessions::{
    SessionAuth, SessionMiddleware, SessionRouterOptions, SessionStore, SessionUserLoader,
    make_session_router,
};
use tempest_rust_sdk::settings::SessionSettings;

fn app(users: Arc<dyn SessionUserLoader>, store: Arc<dyn SessionStore>, settings: SessionSettings) -> Router {
    let auth: SessionAuth = SessionAuth::with_users(users, store, settings);
    let routes: Router = make_session_router(auth.clone(), &SessionRouterOptions::default()).unwrap();
    register_exception_handlers(routes, ExceptionHandlerOptions::default())
        .layer(SessionMiddleware::new(auth))
}
```

The cookie carries the `SessionSettings` attributes (`SESSION_COOKIE_NAME`,
`_PATH`, `_DOMAIN`, `_SECURE`, `_HTTPONLY`, `_SAMESITE`) and
`Max-Age` = `SESSION_TTL_SECONDS`; logout deletes it with the same
attributes, or the browser ignores it. A `SessionAuth` from
`from_credentials` has no table and the router refuses it
(`SessionRouterError`): write the login route with `login_with_credentials`.

## Different from Python

| Where | Python | Rust |
| --- | --- | --- |
| `SessionAuth(user_model=...)` | SQLAlchemy model and the database session; `authenticate` writes `last_login_at` and commits. | `SessionUserLoader` (`find_by_email`, `record_login`): the crate does not know your model (D33). |
| "exactly one of `user_model=` and `authenticator=`" | `ValueError` in the constructor. | Separate constructors (`with_users`, `with_authenticator`, `from_credentials`). |
| Store without `touch` | `resolve` falls back to `set` and emits `DeprecationWarning`. | `touch` is required by the trait. |
| `SessionMiddleware(settings=...)` | Takes the settings separately. | Reads the cookie name from the `SessionAuth`. |
| `make_session_dependency` | Factory with `required`, `session_auth`, `on_missing`; `on_missing` with `required=False` is a `ValueError`. | `CurrentSession` / `Option<CurrentSession>` + a `SessionDependency` on the route; the `Option` never calls `on_missing`. |
| `SessionAuthFactory` | `session_auth` may be a function of the request. | Not ported: the `SessionAuth` goes into the extension when the app is built. |
| `make_session_user_dependency` | Model + `session_factory`. | `SessionUserAuth<U>` with a loader `Fn(Uuid) -> future`; `U: AuthUser`. |
| Router `tags`, `docs_locale` | Document the routes in OpenAPI. | Not yet. |
| Login `EmailStr` | All of `email-validator`. | Only the first rules (an `@`, something before and after it, a period in the domain), with the same error item; the rest falls to the login's `401`. |
| User index TTL in Redis | Every `set`/`touch` writes the TTL of the session it wrote, even a shorter one: without `SESSION_SLIDING`, renewing an old session leaves the index with seconds while a new one lives for hours, and afterwards `revoke_all` and the list no longer see it. | The index TTL only grows (`EXPIRE NX` + `EXPIRE GT`, Redis 7). Session keys, values and TTLs are the same. |
| bcrypt on login | On the event loop thread. | In `spawn_blocking`. |

## Recap

- `MemorySessionStore` or `RedisSessionStore` keep the session under the
  cookie's hash; the Redis store is shareable with Python.
- `SessionAuth::with_users` (your table, through `SessionUserLoader`) or
  `from_credentials` (one fixed pair) run login, `resolve`, rotation and
  revocation.
- `SessionMiddleware` + `CurrentSession`, `Option<CurrentSession>` and
  `SessionUser<U>` hand the session to the handler; `redirect_to_login`
  serves HTML pages.
- `make_session_router` mounts login, logout, `me`, the list and revocation.
