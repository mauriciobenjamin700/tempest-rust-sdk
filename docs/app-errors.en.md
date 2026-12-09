# Client app errors

`tempest_rust_sdk::app_errors` ports `tempest_fastapi_sdk.app_errors` from
0.385.0: where the mobile app or the SPA sends the error that broke in the
user's hand, and the listing the team investigates in.

```toml
[dependencies]
tempest-rust-sdk = { version = "0.1", features = ["sqlite", "api"] }
```

The schemas and constants are in every build. The table and the service
need `db`; the router needs `api` too.

## Two rules

- **A truncated report beats a lost report.** A field over the column
  limit is shortened with the `…[truncado]` mark, never refused: the sender
  has just crashed and cannot handle a `422`.
- **`user_id` comes from the token, never from the body.** If the client
  said whose error it is, it could attribute the report to somebody else's
  account. `AppErrorReportSchema` is what the client sends;
  `AppErrorCreateSchema` adds the `user_id` the server resolved.

## Cutting instead of refusing

`truncate` counts characters, as Python's `len` does, and cuts again at
the limit when the limit is shorter than the mark:

```rust
use tempest_rust_sdk::app_errors::{APP_ERROR_CODE_MAX_LENGTH, truncate};

assert_eq!(truncate(Some("abcdefghijklmnop"), 12).as_deref(), Some("a…[truncado]"));
assert_eq!(truncate(Some("abcd"), 3).as_deref(), Some("…[t"));
assert_eq!(truncate(Some("PLAN_FAILED"), APP_ERROR_CODE_MAX_LENGTH).as_deref(), Some("PLAN_FAILED"));
```

The limits: `code` 120 characters, `message` 4000 (room for a stack
trace) and the device fields (`os_version`, `app_version`, `device_model`,
`device_id`) 200.

## The table

The table belongs to the service, as in Python (which builds the class
with `make_app_error_model`). `#[model(..., app_error)]` adds `code`,
`message`, `severity` (column default `error`), `platform`, the four device
fields and `user_id`; `code`, `severity`, `platform`, `app_version` and
`user_id` are indexed.

```rust
mod app_error {
    use sea_orm::entity::prelude::*;
    use tempest_rust_sdk::db::model;

    #[model(name = "AppErrorModel", app_error)]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "app_errors")]
    pub struct Model {}

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

use sea_orm::sea_query::SqliteQueryBuilder;
use tempest_rust_sdk::app_errors::app_error_created_at_index;

assert_eq!(
    app_error_created_at_index::<app_error::Entity>().to_string(SqliteQueryBuilder),
    r#"CREATE INDEX "ix_app_errors_created_at" ON "app_errors" ("created_at")"#
);
```

!!! note "Two decisions that live in the migration"
    The `created_at` index goes with the `CREATE TABLE`: the standard read
    is newest first and the table grows with no natural bound. The
    `user_id` foreign key is **`ON DELETE SET NULL`**, not `CASCADE`:
    deleting the account must not delete the evidence of the bug. Declare
    the `Relation` to your user table.

## The router

`make_app_error_router` mounts two routes on `/api/app-errors`:

- `POST`: stores the report and answers `201`. **Public**: an error in the
  login flow happens before a token exists. The caller comes from the
  `current_user_id_optional` resolver (`None` stores every report as
  anonymous).
- `GET`: pages through the reports, newest first, with the `code`,
  `platform`, `app_version`, `severity`, `user_id`, `start_date` and
  `end_date` filters, and `page_size` up to 200. It **only exists** with
  `admin_dependency`: an ungated listing exposes stack traces and device
  ids to anyone.

```rust
# mod app_error {
#     use sea_orm::entity::prelude::*;
#     #[tempest_rust_sdk::db::model(name = "AppErrorModel", app_error)]
#     #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#     #[sea_orm(table_name = "app_errors")]
#     pub struct Model {}
#     #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
#     pub enum Relation {}
# }
use std::sync::Arc;

use sea_orm::DatabaseConnection;
use tempest_rust_sdk::ForbiddenException;
use tempest_rust_sdk::api::route_dependency;
use tempest_rust_sdk::app_errors::{AppErrorRouterOptions, AppErrorService, make_app_error_router};
use tempest_rust_sdk::db::BaseRepository;

fn routes(db: DatabaseConnection) -> axum::Router {
    make_app_error_router::<app_error::Entity, ()>(
        Arc::new(move || AppErrorService::new(BaseRepository::owned(db.clone()))),
        None,
        Some(route_dependency(|parts| {
            let admin: bool = parts.headers.get("x-role").is_some_and(|role| role == "admin");
            async move {
                if admin { Ok(()) } else { Err(ForbiddenException::default().into()) }
            }
        })),
        &AppErrorRouterOptions::default(),
    )
}
```

The dates are **UTC** days and the range is half-open over the column
itself (`created_at >= start` and `< end + 1 day`): a function on the
column would discard its index. `start_date` after `end_date` is a `422`
with `"end_date must not be earlier than start_date."`. The admin gate runs
before the query is validated, like a FastAPI route dependency.

!!! warning "The hourly ceiling is not here"
    The write is public and needs a rate limit, but it belongs to the rate
    limit middleware configured for the prefix, and its store must **fail
    open**: losing an error report is worse than accepting traffic above
    the ceiling, and the moment the store is unwell is the moment errors
    spike.

## Alerting the team

With an `AlertNotifier`, the service tells the admins when a report
reaches the minimum severity (`fatal` by default). The alert goes out
through `dispatch`, so the app gets its `201` without waiting for the
e-mail, and it is built from the **stored** report (truncated, with its
id), without `user_id` or `device_id`.

```rust
# mod app_error {
#     use sea_orm::entity::prelude::*;
#     #[tempest_rust_sdk::db::model(name = "AppErrorModel", app_error)]
#     #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#     #[sea_orm(table_name = "app_errors")]
#     pub struct Model {}
#     #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
#     pub enum Relation {}
# }
# mod user {
#     use sea_orm::entity::prelude::*;
#     #[tempest_rust_sdk::db::model(name = "UserModel", user)]
#     #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#     #[sea_orm(table_name = "users")]
#     pub struct Model {}
#     #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
#     pub enum Relation {}
# }
use sea_orm::DatabaseConnection;
use tempest_rust_sdk::alerts::{AlertNotifier, AlertRecipientsProvider, admin_recipients};
use tempest_rust_sdk::app_errors::{AppErrorService, AppErrorServiceOptions, AppErrorSeverityEnum};
use tempest_rust_sdk::db::BaseRepository;

fn recipients(db: DatabaseConnection) -> AlertRecipientsProvider {
    admin_recipients::<user::Entity, &str>(db, &["oncall@example.com"])
}

fn service(db: DatabaseConnection, notifier: AlertNotifier) -> AppErrorService<'static, app_error::Entity> {
    AppErrorService::with_options(
        BaseRepository::owned(db),
        AppErrorServiceOptions {
            notifier: Some(notifier),
            alert_min_severity: AppErrorSeverityEnum::Error,
        },
    )
}
```

`app_error_alert` groups by platform + code + app version (one defect in
one build) and runs the message through the `RedactionPolicy`. The
recipients can come from `admin_recipients`: every active admin of the user
table, queried on each delivery (a promoted admin starts receiving without
a restart), followed by the fixed addresses (`ALERT_EMAILS`), without
repeats. See [Alerts](alerts.md).

## What differs

- `tags` and `docs_locale` do not exist: the routes are not in the OpenAPI
  document yet.
- `make_app_error_model` does not exist: the entity is a type, declared
  with `#[model(..., app_error)]`, and the `created_at` index and the
  foreign key go in the migration.

## Recap

- `POST /api/app-errors` is public, truncates instead of refusing and
  takes `user_id` from the token.
- `GET` only exists with `admin_dependency`; UTC dates, half-open range.
- The alert goes out at the minimum severity, without user data, to the
  active admins and the fixed addresses.
