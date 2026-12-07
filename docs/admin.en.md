# Admin panel

`admin` is the server-rendered panel of Python's `make_admin_router`:
password sign-in (plus TOTP when the account has MFA), a dashboard, a global
search and, for each registered model, the list with search, filters,
sorting, pagination and bulk actions, the detail, create, edit and delete
pages. The pages are Python's Jinja templates, rendered byte for byte by
`minijinja`, with the same stylesheet and the same session cookie.

This is the module's first slice (D51). What has not landed yet is listed at
the end of the page.

```toml
[dependencies]
tempest-rust-sdk = { version = "0.0.0", features = ["admin", "sqlite"] }
```

The `admin` feature turns on `api`, `auth`, `mfa`, `db` and `settings`.

## Registering models

Each table enters the panel through an `AdminModel`, built over the
`#[model]` entity with the options of Python's `AdminModel(...)`. An
`AdminSite` gathers the models, the title, the theme and the language:

```rust
mod product {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "ProductModel")]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "products")]
    pub struct Model {
        #[sea_orm(column_type = "String(StringLen::N(120))")]
        pub name: String,
        #[sea_orm(column_type = "String(StringLen::N(32))", unique)]
        pub sku: String,
        #[sea_orm(default_value = 0.0)]
        pub price: f64,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

use tempest_rust_sdk::admin::{AdminModel, AdminModelOptions, AdminSite, AdminSiteOptions};

let products = AdminModel::new::<product::Entity>(AdminModelOptions {
    search_fields: vec!["name".to_owned(), "sku".to_owned()],
    list_filter: vec!["sku".to_owned()],
    ordering: Some("-price".to_owned()),
    page_size: 50,
    ..AdminModelOptions::default()
})
.expect("valid options");
let mut site = AdminSite::new("Shop", AdminSiteOptions::default()).expect("valid site");
site.register(products).expect("registered once");
assert_eq!(site.get("products").expect("slug").get_verbose_name_plural(), "Products");
```

- The URL slug is the table name (`/admin/m/products/`); the label comes
  from the model name (`ProductModel` becomes `Product`), or from
  `verbose_name`.
- `list_display` picks the list's columns; without it, every visible column
  is listed, as in Python.
- `search_fields` and `list_filter` are checked at construction: a column
  that does not exist is an `AdminConfigError`.
- `readonly_fields` leave the form; `exclude_fields` leave the panel.
- `can_create`, `can_edit`, `can_delete` and `can_toggle_active` turn off
  the action, its route and its button.
- `count_strategy: AdminCountStrategy::None` skips the `COUNT(*)` of a large
  table: pagination becomes "is there a next page?".
- `hashed_password` and the `#[model]`'s `secret_columns` (MFA's
  `totp_secret` among them) never show.

## Mounting the router

`make_admin_router` returns an `axum::Router` with the routes under
`/admin`. Sign-in goes through an `AdminAuthBackend`; `UserModelAuthBackend`
is Python's: an active account with `is_admin` signs in with its
`PasswordUtils` password, and the second step asks for the TOTP code when the
account has MFA on.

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

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode};
use sea_orm::{ConnectionTrait, DbBackend, Schema};
use tempest_rust_sdk::admin::{
    AdminModel, AdminModelOptions, AdminRouterOptions, AdminSite, AdminSiteOptions,
    UserModelAuthBackend, make_admin_router,
};
use tempest_rust_sdk::db::{AsyncDatabaseManager, DatabaseOptions};
use tower::ServiceExt;

let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
runtime.block_on(async {
    let manager = AsyncDatabaseManager::new("sqlite::memory:", DatabaseOptions::default());
    manager.connect().await.expect("connects");
    let db = manager.connection().expect("connected");
    let table = Schema::new(DbBackend::Sqlite).create_table_from_entity(user::Entity);
    db.execute(&table).await.expect("creates the table");

    let mut site = AdminSite::new("Shop", AdminSiteOptions::default()).expect("valid site");
    site.register(AdminModel::new::<user::Entity>(AdminModelOptions::default()).expect("valid"))
        .expect("registered");
    let options = AdminRouterOptions::new(
        db,
        UserModelAuthBackend::<user::Entity>::new("Shop"),
        "admin-secret-with-at-least-32-bytes!!",
    );
    let app = make_admin_router(site, options).expect("valid router");

    let login = app
        .clone()
        .oneshot(Request::get("/admin/login").header("host", "shop.example").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(login.status(), StatusCode::OK);
    let page = to_bytes(login.into_body(), usize::MAX).await.unwrap();
    assert!(String::from_utf8_lossy(&page).contains("name=\"csrf_token\""));

    let anonymous = app
        .oneshot(Request::get("/admin/").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(anonymous.status(), StatusCode::SEE_OTHER);
    assert_eq!(anonymous.headers()["location"], "/admin/login");
});
```

- `secret_key` signs the session cookie and the login CSRF; fewer than 32
  bytes is an `AdminRouterError`. The cookie is Python's `itsdangerous` one:
  a Rust and a Python panel with the same key accept each other's session.
- A session lasts `ADMIN_SESSION_MAX_AGE_SECONDS` (8 hours). Changing the
  password or the MFA secret ends the account's open sessions; logging out
  revokes the session.
- `prefix` moves `/admin`; `cookie_secure: false` only for local development
  without HTTPS.
- Sign-in has two limits: `login_throttle` (per identifier, 5 in 15 minutes)
  and `login_ip_throttle` (per IP, 20 in 15 minutes, on only with
  `trusted_ip_header`, since behind a proxy everyone has the proxy's IP).
  `AdminThrottle::Custom` swaps the backend (Redis, say);
  `AdminThrottle::Disabled` turns it off. TOTP has `mfa_throttle`.
- Every write checks the session's CSRF token; an edit sends the version
  (`updated_at`) the form was opened at and answers `409` when another save
  landed first.

## Who may do what

Without `access_policy`, every signed-in account may do everything. With
it, each page asks the policy, which gets the principal, the model and the
permission (`View`, `Create`, `Edit`, `Delete`):

```rust
use std::sync::Arc;

use tempest_rust_sdk::admin::{AdminAccessPolicy, AdminModel, AdminPermission};

#[derive(Clone)]
struct Staff {
    superuser: bool,
}

let policy: AdminAccessPolicy<Staff> = Arc::new(|staff: &Staff, admin: &AdminModel, action: AdminPermission| {
    staff.superuser || (admin.get_slug() != "payments" && action != AdminPermission::Delete)
});
assert!(!policy(&Staff { superuser: false }, &sample(), AdminPermission::Delete));
# fn sample() -> AdminModel {
#     mod product {
#         use sea_orm::entity::prelude::*;
#         #[tempest_rust_sdk::db::model(name = "ProductModel")]
#         #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#         #[sea_orm(table_name = "products")]
#         pub struct Model { pub name: String }
#         #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
#         pub enum Relation {}
#     }
#     AdminModel::new::<product::Entity>(Default::default()).unwrap()
# }
```

A model without `View` leaves the menu, the dashboard and the search, and
its URL answers `403`. An action without permission leaves the page and its
route answers `403`.

## Theme and language

`AdminSiteOptions::theme` is Python's `AdminTheme` (accent, header, radius,
font, logo, favicon, footer, dark mode, extra CSS); `AdminTheme::validate`
refuses a value that would break the CSS. `locale` picks the catalog (`en`
or `pt-BR`); `admin_text` and `admin_plural` read the same catalog outside
the pages:

```rust
use tempest_rust_sdk::admin::{admin_plural, admin_text};

assert_eq!(admin_text("pt-BR", "common.delete", &[]), "Excluir");
assert_eq!(admin_plural("en", "list.records", 1, &[]), "1 record");
```

## Tests

`AdminRouterOptions` has three factories a test pins: `clock` (the panel's
`utcnow`), `token_factory` (`secrets.token_urlsafe`) and `uuid_factory` (the
id of a created row). With them pinned every response is deterministic:
that is how `tests/admin_contract.rs` compares the panel with Python byte
for byte.

## Different from Python

- An identity that is not a UUID in a UUID column
  (`/admin/m/products/not-a-uuid`): Python answers `500`, Rust
  `404 record not found` (D11).
- The backend is the `AdminAuthBackend` trait, and the policy is
  synchronous: the principal is already loaded when it is called.
- The dashboard has no metrics, cards or recent activity.

## Not ported yet

Left for the next slice (full map in D51): per-principal row scopes,
inlines, foreign keys and many-to-many, uploads, the audit history and
restore, impersonation, custom actions and bulk edit, CSV/XLSX export and
import, date filters, `display_timezone`, metrics and maps, the SQL shell
and the storage, tasks and logs pages. The export buttons show on the list,
as in Python's template, but their route does not exist yet.
