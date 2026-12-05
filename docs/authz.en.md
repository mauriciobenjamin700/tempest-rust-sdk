# Authorization

Authentication says **who** is calling. Authorization says **what** that
person may do. This page gathers the four answers the SDK gives, from the
simplest to the finest:

1. `JwtUser<U>`: the user of the token, loaded by your service.
2. `RoleToken` and `PermissionToken`: the route requires a role or a
   permission that **the token** carries.
3. The guards (`require_active`, `require_admin`, `make_flag_guard`…): the
   handler checks an attribute of the user it already loaded.
4. `PermissionRegistry` and `Permitted<U>`: "may this user touch **this**
   order?", one rule per permission.

And, on the side, `TokenAuth`: a shared secret in a header, for internal
routes.

Everything needs the `auth` and `api` features, except `PermissionRegistry`
(always compiled, like Python's `authz`) and the guards (`auth` only):

```toml
[dependencies]
tempest-rust-sdk = { version = "0.0.0", features = ["api", "auth"] }
```

## The user of the token

`JwtUser<U>` is the extractor of `make_jwt_user_dependency`. It reads the
token as `BearerToken` does (see [Passwords and tokens](auth.md)), takes the
`sub` claim and calls **your** loader with it. The crate does not know your
user model: the loader is the single place where the service turns the `sub`
into a user.

```rust
use std::collections::HashMap;
use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use axum::{Extension, Json, Router, routing::get};
use serde_json::{Map, Value, json};
use tempest_rust_sdk::api::{ExceptionHandlerOptions, register_exception_handlers};
use tempest_rust_sdk::auth::{JwtOptions, JwtUser, JwtUserAuth, JwtUserOptions, JwtUtils};
use tower::ServiceExt;

#[derive(Clone)]
struct User {
    id: String,
    name: String,
}

async fn me(JwtUser(user): JwtUser<User>) -> Json<Value> {
    Json(json!({"id": user.id, "name": user.name}))
}

async fn home(user: Option<JwtUser<User>>) -> String {
    user.map_or("anonymous".to_owned(), |JwtUser(user)| user.name)
}

let users: Arc<HashMap<String, User>> = Arc::new(HashMap::from([(
    "42".to_owned(),
    User { id: "42".to_owned(), name: "Ana".to_owned() },
)]));
let tokens = Arc::new(JwtUtils::new("s3cret-key-with-at-least-32-bytes!!", JwtOptions::default()));
let auth: JwtUserAuth<User> = JwtUserAuth::new(
    Arc::clone(&tokens),
    move |subject: Value| {
        let users = Arc::clone(&users);
        async move { Ok(subject.as_str().and_then(|id| users.get(id)).cloned()) }
    },
    JwtUserOptions::default(),
);
let routes: Router = Router::new()
    .route("/me", get(me))
    .route("/home", get(home))
    .layer(Extension(auth));
let app: Router = register_exception_handlers(routes, ExceptionHandlerOptions::default());

let mut claims: Map<String, Value> = Map::new();
claims.insert("sub".to_owned(), json!("42"));
claims.insert("typ".to_owned(), json!("access"));
let token: String = tokens.encode(&claims, None);
let runtime = tokio::runtime::Builder::new_current_thread().build().unwrap();
let ok = runtime
    .block_on(app.clone().oneshot(
        Request::get("/me").header("authorization", format!("Bearer {token}")).body(Body::empty()).unwrap(),
    ))
    .unwrap();
assert_eq!(ok.status(), StatusCode::OK);
let anonymous = runtime
    .block_on(app.oneshot(Request::get("/me").body(Body::empty()).unwrap()))
    .unwrap();
assert_eq!(anonymous.status(), StatusCode::UNAUTHORIZED);
```

- No token, a token of another type, no `sub`, or the loader returning
  `Ok(None)`: `401 UNAUTHORIZED` with `error_message`. The loader's `None` is
  how a deactivated account is refused: it loses access right away, not when
  the token expires.
- The loader may return `Err(...)` with any message; the error goes out as
  is, in soft mode too.
- `Option<JwtUser<U>>` is `soft=True`: `None` instead of the `401`.
- `subject_claim` changes the claim read; `cookie_name`, `query_param`,
  `accepted_typ`, `strict` and `legacy_claims` are those of `BearerToken`.

!!! tip "Database in the loader"
    The loader is a `Fn(Value) -> Future`. To read from the database, capture
    the `DatabaseConnection` (a pool, cheap to clone) and build the repository
    inside the `async move`. There is no Python `session_dependency`: SeaORM
    does not tie an instance to a session.

## Role and permission in the token

When the token already carries the roles (`"roles": ["admin"]`) or the
permissions (`"permissions": ["orders:write"]`), the route requires what it
needs without a database round trip. `RoleToken` is `make_role_dependency`;
`PermissionToken`, `make_permission_dependency`:

```rust
use std::sync::Arc;

use axum::{Extension, Router, routing::{get, post}};
use tempest_rust_sdk::auth::{
    JwtOptions, JwtUtils, PermissionAuth, PermissionOptions, PermissionToken, RoleAuth,
    RoleOptions, RoleToken,
};

async fn reports(_: RoleToken) -> &'static str {
    "reports"
}

async fn create_order(_: PermissionToken) -> &'static str {
    "created"
}

let tokens = Arc::new(JwtUtils::new("s3cret-key-with-at-least-32-bytes!!", JwtOptions::default()));
let staff = RoleAuth::new(Arc::clone(&tokens), ["admin", "staff"], RoleOptions::default());
let writer = PermissionAuth::new(tokens, ["orders:write"], PermissionOptions::default());
let app: Router = Router::new()
    .route("/reports", get(reports).route_layer(Extension(staff)))
    .route("/orders", post(create_order).route_layer(Extension(writer)));
```

- Missing or invalid token: `401`, with `unauthorized_message`.
- Valid token without the role: `403 FORBIDDEN`, with `forbidden_message`.
- `RoleOptions::require_all` is `false` (one role is enough);
  `PermissionOptions` starts at `true` (every permission is needed).
- The claim may be a string (`"roles": "admin"`) or a list; an object counts
  by its keys, as in Python.

## Guards: the user's attribute

With the user at hand, a guard checks an attribute and returns the user (no
longer an `Option`) or an `AppError`. The user implements `AuthUser`, the two
`BaseUserModel` attributes authorization reads:

```rust
use tempest_rust_sdk::auth::{FlagGuard, GuardOptions, make_flag_guard, require_active, require_admin};
use tempest_rust_sdk::authz::AuthUser;
use tempest_rust_sdk::{AppError, AppException, ForbiddenException};

struct User {
    active: bool,
    admin: bool,
    is_staff: bool,
}

impl AuthUser for User {
    fn is_active(&self) -> bool {
        self.active
    }

    fn is_admin(&self) -> bool {
        self.admin
    }
}

#[derive(Debug, AppException)]
#[app_exception(parent = ForbiddenException, code = "USER_IS_NOT_STAFF", message = "Staff only")]
struct UserIsNotStaffError;

fn close_month(user: Option<User>) -> Result<User, AppError> {
    let user: User = require_active(user, GuardOptions::default())?;
    require_admin(Some(user), GuardOptions::default())
}

let require_staff: FlagGuard<User> =
    make_flag_guard(|user: &User| user.is_staff, || UserIsNotStaffError.into(), None);

assert_eq!(close_month(None).err().unwrap().status_code, 401);
let member = User { active: true, admin: false, is_staff: false };
assert_eq!(require_staff(Some(member)).err().unwrap().code, "USER_IS_NOT_STAFF");
```

| Guard | No user | False attribute |
| --- | --- | --- |
| `require_authenticated` | `401 "Authentication required"` | — |
| `require_active` | same | `403 "User account is inactive"` |
| `require_admin` | same | `403 "Admin privileges required"` |
| `make_flag_guard` | same | your exception |
| `make_value_guard` | same | your exception |

`GuardOptions::exception` replaces the attribute refusal and
`GuardOptions::unauthenticated` the missing-user one: a service that declared
`USER_IS_NOT_ADMIN` keeps its `code`.

## Object-level permission

The token cannot answer "may Ana delete **this** order?": it depends on the
row. `PermissionRegistry` keeps one rule per permission and decides in this
order:

1. no user: denied;
2. a superuser (`AuthUser::is_admin`, by default) passes;
3. with a registered rule and an object: passes when **any** rule grants,
   and only then;
4. without an object: passes when a rule grants **or** the permission is in
   the static set (`AuthUser::permissions`).

The key matches by exact text, by `"order.*"` (dotted prefix) or by `"*"`.
`Permitted<U>` takes this to the route, reading a `PermissionChecker` from
the `Extension`:

```rust
use std::sync::Arc;

use axum::extract::{FromRequestParts, Path};
use axum::{Extension, Router, routing::delete};
use tempest_rust_sdk::auth::JwtUser;
use tempest_rust_sdk::authz::{
    AuthUser, PermissionChecker, PermissionCheckerOptions, PermissionObject, PermissionRegistry,
    Permitted, object_getter,
};
use tempest_rust_sdk::NotFoundException;

struct User {
    id: u32,
    admin: bool,
}

struct Order {
    owner_id: u32,
}

impl AuthUser for User {
    fn is_active(&self) -> bool {
        true
    }

    fn is_admin(&self) -> bool {
        self.admin
    }
}

let mut registry: PermissionRegistry<User> = PermissionRegistry::new();
registry.register("order.delete", |user: &User, order: Option<&PermissionObject>| {
    order
        .and_then(|order| order.downcast_ref::<Order>())
        .is_some_and(|order| order.owner_id == user.id)
});

let get_order = object_getter(|parts| {
    Box::pin(async move {
        let Path(id): Path<u32> = Path::from_request_parts(parts, &())
            .await
            .map_err(|_| NotFoundException::default())?;
        Ok(Some(Box::new(Order { owner_id: id }) as Box<PermissionObject>))
    })
});
let checker: PermissionChecker<User> = PermissionChecker::new(
    "order.delete",
    JwtUser::getter(),
    Arc::new(registry),
    PermissionCheckerOptions { get_object: Some(get_order), ..Default::default() },
);

async fn delete_order(Permitted(user): Permitted<User>) -> String {
    format!("deleted by {}", user.id)
}

let app: Router<()> = Router::new()
    .route("/orders/{id}", delete(delete_order).route_layer(Extension(checker)));
```

- `JwtUser::getter()` answers `401` without a user; `JwtUser::soft_getter()`
  lets the anonymous caller reach the rule, which denies with `403`.
- `get_object` runs after the user: its `404` only shows to callers with a
  token.
- Outside a route, use the registry directly: `registry.has_perm(Some(&user),
  "order.delete", Some(&order)).await` or `check_permission(...)`, which
  returns the `403` (`"Permission denied: order.delete"`).
- An async rule goes in with `register_async`; a static set read from the
  database, with `with_permission_resolver`.

## Shared secret

`TokenAuth` is `make_token_dependency`: it compares a header (`X-Token` by
default) with the secret, in constant time. It is a `Layer` because, besides
refusing, it marks the route's response with `Cache-Control: no-store`, so a
cache in front of the app never serves the gated response to a caller that
did not show the secret:

```rust
use axum::{Router, routing::get};
use tempest_rust_sdk::api::{RequireXTokenOptions, TokenAuth, TokenOptions, require_x_token};

let gate = TokenAuth::new("shared-secret", TokenOptions::default()).expect("a secret");
let app: Router = Router::new().route("/internal", get(|| async { "ok" }).route_layer(gate));

assert!(require_x_token("shared-secret", "shared-secret", &RequireXTokenOptions::default()).is_ok());
assert!(TokenAuth::new("", TokenOptions::default()).is_err());
```

An empty secret is refused when the gate is built (`EmptySecretError`): a
`TOKEN_SECRET` forgotten in `.env` does not turn into a public route. To run
locally without it, `allow_unauthenticated: true`.

## Differences from Python

- There is no global registry (`default_registry`), no `@permission`
  decorator and no `PermissionMixin`: the registry is a value built at
  startup and shared with `Arc` (D20).
- `@requires` and its machinery (`Guard`, `GuardContractWarning`,
  `TempestPermissionError`, `declared_guards`) do not exist: a guard is a
  function returning `Result`, chained with `?`, and the contract errors
  `@requires` catches at import time do not compile here (D20).
- `make_flag_guard` and `make_value_guard` take a function reading the
  field, not the attribute name: a typo is a compile error.
- `make_jwt_user_dependency` has no `session_dependency` and no
  `bearer_scheme`; the loader receives the claim as a `serde_json::Value`.
- `make_permission_checker` takes `get_user` as a `UserGetter`
  (`JwtUser::getter()`), and the extractor hands over the user.
- `TokenAuth` answers `401` to a non-ASCII header; Python answers `500`,
  because `hmac.compare_digest` refuses non-ASCII text.
- `TokenAuth` also marks `no-store` when the handler returns a hand-built
  response; in Python the header only lands when the handler returns data.

## Recap

- `JwtUser<U>` loads the user with your loader; `Option<JwtUser<U>>` is soft
  mode.
- `RoleToken` and `PermissionToken` gate on the token's claim: `401` without
  a token, `403` without the role.
- The guards check the loaded user and accept your exception.
- `PermissionRegistry` decides per object; `Permitted<U>` takes the decision
  to the route.
- `TokenAuth` guards an internal route with a secret and `no-store`.
