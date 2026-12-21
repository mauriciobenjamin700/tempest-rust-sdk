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
- A date or timestamp column in `list_filter` becomes a from/to pair
  (`filter_<field>_from` and `filter_<field>_to`, `YYYY-MM-DD`) with five
  shortcuts: today, 7 days, 30 days, this month and last month. On a
  timestamp the "to" bound runs to the next midnight, exclusive; a malformed
  date is ignored. The day is read in the `display_timezone` (UTC without
  one).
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

## Exporting the list

The list's "Export CSV", "Export JSON" and "Export XLSX" buttons call
`GET /admin/m/<slug>/export.csv`, `.../export.json` and `.../export.xlsx`, with the same
search (`q`), filters (`filter_<field>`) and order (`sort`/`dir`) as the
open page. The answer is an attachment
(`content-disposition: attachment; filename="<slug>.csv"`) holding the
`list_display` columns, as `text/csv; charset=utf-8` or
`application/json; charset=utf-8` or the `.xlsx` type.

- It needs a session and the model's `View` permission: no session is a
  `303` to the login, no permission is `403`. An unknown model and a format
  other than `csv`/`json`/`xlsx` answer `404`.
- One export writes at most `export_max_rows` rows
  (`ADMIN_EXPORT_MAX_ROWS`, 5000, as in Python); the rest is cut without
  notice, as in Python too. Zero is an `AdminRouterError`.
- The CSV is Python's `csv` module (`\r\n`, quotes only where needed). A
  text cell starting with `=`, `+`, `-`, `@`, tab or `\r` gets a leading
  `'`, so the spreadsheet shows the text instead of running the formula; a
  negative number stays a number. The JSON is left alone: no spreadsheet
  runs it.
- `None` is an empty CSV cell and JSON `null`; datetimes are ISO 8601
  (`2025-06-01T08:30:00.123456+00:00`); UUIDs, dates and a JSON column
  holding an object or list are text (Python's `str()`); booleans and
  numbers keep their type in the JSON.
- The `.xlsx` needs the `spreadsheet` feature (Python's `[spreadsheet]`
  extra). It is one sheet named after the slug (without the characters
  Excel refuses, at most 31), a frozen header in the `SheetWriter` style,
  and the CSV's cells without the `'` (an `.xlsx` text cell never runs);
  a `Numeric` is a number. Without the feature, the panel answers as
  Python without the extra: a `303` back to the list with the catalog's
  error message, and the list shows no button (D81).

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

## Only each one's rows: `row_scope`

The policy decides what the principal may do with the model; `row_scope`
decides **which rows** it reaches. It is a function of the principal and
the model that returns a `SeaORM` `Condition`, or `None` to leave the
model unrestricted:

```rust
use std::sync::Arc;

use sea_orm::{ColumnTrait, Condition};
use tempest_rust_sdk::admin::{AdminModel, AdminRowScope};

mod ticket {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "TicketModel")]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "tickets")]
    pub struct Model {
        pub title: String,
        pub company_id: Option<Uuid>,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

#[derive(Clone)]
struct Staff {
    superuser: bool,
    company_id: Option<uuid::Uuid>,
}

let scope: AdminRowScope<Staff> = Arc::new(|staff: &Staff, admin: &AdminModel| {
    if admin.get_slug() != "tickets" || staff.superuser {
        return None;
    }
    Some(match staff.company_id {
        Some(company) => Condition::all().add(ticket::Column::CompanyId.eq(company)),
        None => Condition::any(),
    })
});
# let admin = AdminModel::new::<ticket::Entity>(Default::default()).unwrap();
# assert!(scope(&Staff { superuser: true, company_id: None }, &admin).is_none());
```

The condition is joined with `AND` to every query of the model: list,
count, export, global search, dashboard count, detail, edit, delete and
bulk actions. A row outside the scope answers `404`, like one that does
not exist, so the response never confirms it is there. Creating or
editing a row that would leave the scope rolls the write back and shows
`error.out_of_scope` on the form; a bulk activate or deactivate does the
same, with the flash on the list. An empty `Condition::any()` matches
nothing; an empty `Condition::all()` matches everything.

## Foreign keys and autocomplete

Every column whose `Relation` declares `belongs_to` (without `skip_fk`)
exposes its referenced table and column on `AdminColumn::foreign_key`. When
the target table is registered in the `AdminSite` and the principal holds
`View` on it:

- On the create and edit forms, the field renders as a `<select>` with up
  to `FK_OPTION_CAP` (1000) `(id, fk_label)` options in storage order,
  narrowed by the target's `row_scope`. If the current value is not among
  the options (for example, outside the operator's scope), the `<select>`
  appends `(value, value)` so the browser does not silently overwrite the
  reference.
- In `list_filter`, the column becomes a `select` filter with the same
  options.
- Columns named in `AdminModelOptions::autocomplete_fields` render as HTMX
  search boxes calling `GET /admin/m/<slug>/autocomplete/<field>?q=...` (up
  to `ADMIN_AUTOCOMPLETE_LIMIT` = 20 rows, literal `ILIKE` over the target's
  `search_fields` plus `row_scope`, requiring `View` on both models).
- On create and edit submit, when the target has a `row_scope`
  (`Some(cond)`), the submitted value must match a row inside that scope;
  otherwise the form comes back with field error `form.error.fk_missing`,
  without distinguishing missing rows from out-of-scope ones. Keeping the
  existing value on an edit is always allowed.

```rust
mod team {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "TeamModel")]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "teams")]
    pub struct Model {
        pub name: String,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

mod item {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "ItemModel")]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "items")]
    pub struct Model {
        pub title: String,
        pub team_id: Uuid,
        pub reviewer_id: Option<Uuid>,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {
        #[sea_orm(
            belongs_to = "super::team::Entity",
            from = "Column::TeamId",
            to = "super::team::Column::Id"
        )]
        Team,
        #[sea_orm(
            belongs_to = "super::team::Entity",
            from = "Column::ReviewerId",
            to = "super::team::Column::Id"
        )]
        Reviewer,
    }
}

use tempest_rust_sdk::admin::{AdminModel, AdminModelOptions, fk_fields};

fn main() {
    let items = AdminModel::new::<item::Entity>(AdminModelOptions {
        list_filter: vec!["team_id".to_owned()],
        autocomplete_fields: vec!["reviewer_id".to_owned()],
        ..AdminModelOptions::default()
    })
    .expect("valid options");
    let fks = fk_fields(&items);
    assert_eq!(fks.get("team_id").map(String::as_str), Some("teams"));
    assert_eq!(fks.get("reviewer_id").map(String::as_str), Some("teams"));
}
```

## Fixed values: `choices`

A text column holding an enum, or a vocabulary the panel should restrict,
goes in `AdminModelOptions::choices` with its `(value, label)` pairs, in
order:

- the form shows a `<select>` of the pairs (a foreign key keeps its own
  options);
- a submitted value outside the list comes back as the field error
  `form.error.choice`; an empty one follows the usual rule (required or
  `None`);
- when the column is also in `list_filter`, the filter is the same
  `<select>`.

A column the model lacks, or an empty list, is an `AdminConfigError`.

```rust
mod ticket {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "TicketModel")]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "tickets")]
    pub struct Model {
        pub title: String,
        pub status: String,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

use tempest_rust_sdk::admin::{AdminModel, AdminModelOptions};

fn main() {
    let tickets = AdminModel::new::<ticket::Entity>(AdminModelOptions {
        list_filter: vec!["status".to_owned()],
        choices: vec![(
            "status".to_owned(),
            vec![
                ("open".to_owned(), "Aberto".to_owned()),
                ("closed".to_owned(), "Fechado".to_owned()),
            ],
        )],
        ..AdminModelOptions::default()
    })
    .expect("valid options");
    assert_eq!(tickets.choices_for("status").map(<[_]>::len), Some(2));
}
```

## Row locks: `readonly_fields_for` and `validate_edit`

A rule that depends on the row's state does not fit `readonly_fields`:

- `readonly_fields_for` gets the stored row when the edit form is drawn
  and when it is submitted; the columns it returns are locked for that row
  like `readonly_fields` (out of the form, a posted value ignored,
  many-to-many included). It covers the row's own form, not an inline
  formset.
- `validate_edit` gets the stored row and the posted form; a non-empty
  `{field: message}` map refuses the save with those errors.

```rust
mod payout {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "PayoutModel")]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "payouts")]
    pub struct Model {
        pub status: String,
        pub reason: Option<String>,
        pub receipt: Option<String>,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

use indexmap::IndexMap;
use tempest_rust_sdk::admin::{
    AdminEditValidator, AdminModel, AdminModelOptions, AdminReadonlyFieldsFor, AdminRow,
    AdminValue,
};

fn is_final(row: &AdminRow) -> bool {
    row.get("status") != Some(&AdminValue::Text("pending".to_owned()))
}

fn main() {
    let payouts = AdminModel::new::<payout::Entity>(AdminModelOptions {
        readonly_fields_for: Some(AdminReadonlyFieldsFor::new(|row| {
            if is_final(row) { vec!["reason".to_owned()] } else { Vec::new() }
        })),
        validate_edit: Some(AdminEditValidator::new(|row, form| {
            let mut errors = IndexMap::new();
            if is_final(row) && form.get("receipt").is_some_and(|value| !value.is_empty()) {
                errors.insert("receipt".to_owned(), "O comprovante não muda mais.".to_owned());
            }
            errors
        })),
        ..AdminModelOptions::default()
    })
    .expect("valid options");
    let mut row = AdminRow::new();
    row.insert("status".to_owned(), AdminValue::Text("completed".to_owned()));
    assert!(!payouts.editable_field_names_for(&row).contains(&"reason".to_owned()));
}
```

## Duplicating a row

With `can_duplicate: true` (and `can_create`), the detail page shows the
"Duplicate" button to whoever has `Create`, which opens
`GET /admin/m/<slug>/<id>/duplicate`: the create form filled with the
row's values (`duplicate_values`), without the identity, the `unique`,
secret and audit columns, plus the many-to-many links the principal
reaches. The submission is an ordinary create, with every check. A row
outside the scope or missing is a `404`, as is a model without the
option. `can_duplicate` without `can_create` is an `AdminConfigError`.

## Child counts on the list: `related_counts`

`AdminRelatedCount::new::<Child>("fk")` on the **parent** admin adds a
list column with how many child rows point at each row. The counts of a
page come from **one** `SELECT fk, COUNT(*) ... WHERE fk IN (...) GROUP BY fk`
per column, with the child's `row_scope`: the number covers only the
children the principal reaches.

- Child with a registered admin: the count links to its list filtered by
  the parent (`?filter_<fk>=<id>`), which the child's list honours even
  outside `list_filter`, with a "Filtered by" chip and a clear link. The
  export honours the same filter.
- Child without an admin: the count shows without a link, judged through
  a throwaway admin, as with `AdminInline`.
- Principal without `View` on the child: the column is dropped.
- Heading: `with_label`, else the child model's plural.

```rust
mod owner {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "Owner")]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "owners")]
    pub struct Model {
        pub name: String,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

mod task {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "Task")]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "tasks")]
    pub struct Model {
        pub title: String,
        pub owner_id: Uuid,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {
        #[sea_orm(
            belongs_to = "super::owner::Entity",
            from = "Column::OwnerId",
            to = "super::owner::Column::Id"
        )]
        Owner,
    }
}

use tempest_rust_sdk::admin::{AdminModel, AdminModelOptions, AdminRelatedCount};

fn main() {
    let owners = AdminModel::new::<owner::Entity>(AdminModelOptions {
        related_counts: vec![
            AdminRelatedCount::new::<task::Entity>("owner_id")
                .expect("owner_id references owners")
                .with_label("Tasks"),
        ],
        ..AdminModelOptions::default()
    })
    .expect("valid options");
    assert_eq!(owners.options.related_counts[0].key(), "tasks.owner_id");
}
```

A column without a foreign key, one pointing at another table, or the
same column twice is an `AdminConfigError`.

## Saved filter tabs: `lenses`

An `AdminLens` bundles filters and an ordering under a name and becomes
a tab above the list (`?lens=<slug>`), with the "All" tab first:

```rust
use serde_json::json;
use tempest_rust_sdk::admin::AdminLens;

let triage = AdminLens::new("Support queue")
    .with_filter("status", json!("open"))
    .with_filter("priority__gte", json!(3))
    .with_order_by("-priority")
    .with_label("Triage");
assert_eq!(triage.slug(), "support-queue");
```

- The filters follow the `BaseRepository` conventions (a list is `IN`,
  `null` is `IS NULL`, `<column>__<op>` applies an operator) and add up
  with the user's search and filters; on the same key, the user's filter
  wins.
- The lens ordering holds until the user clicks a column.
- An unknown `?lens=` shows the plain list.
- A filter key with an unknown column or operator is an
  `AdminConfigError` at construction.

## Bulk edit: `bulk_edit_fields`

With `bulk_edit_fields: vec!["status".into(), "owner_id".into()]` (and
`can_edit`), the list's "Edit field" bulk action writes one value on
every checked row, in three steps on the same `POST .../bulk`: which
column (skipped when there is only one), the value in the column's own
widget (foreign-key select and autocomplete included) and the write.

- The value goes through the edit form's rules (`choices`, required),
  the foreign key through the target's scope, and a column that
  `readonly_fields_for` locks on any checked row refuses the whole edit;
  `validate_edit` is asked row by row.
- The write is one `UPDATE ... WHERE id IN (...)` on the rows in scope,
  in a transaction rolled back when the value takes a row out of the
  scope or the database refuses it (unique key, foreign key).
  `updated_at` moves, so an edit form opened before reports the
  conflict.
- The value step carries a single-use nonce: posting the same form again
  does not write again.
- A column outside the edit form, or `bulk_edit_fields` without
  `can_edit`, is an `AdminConfigError`.

## Passwords: `password_fields`

A column in `password_fields` becomes a password box on the forms: it
takes the plaintext and stores the bcrypt hash. Without it no user
(`hashed_password` is `NOT NULL`) could be created through the panel.

```rust
mod operator {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "Operator")]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "operators")]
    pub struct Model {
        pub email: String,
        pub hashed_password: String,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

use tempest_rust_sdk::admin::{AdminModel, AdminModelOptions};
use tempest_rust_sdk::auth::PasswordPolicy;

fn main() {
    let operators = AdminModel::new::<operator::Entity>(AdminModelOptions {
        password_fields: vec!["hashed_password".to_owned()],
        password_policy: Some(PasswordPolicy {
            min_length: 12,
            ..PasswordPolicy::default()
        }),
        ..AdminModelOptions::default()
    })
    .expect("valid options");
    assert!(operators.hidden_field_names().contains("hashed_password"));
    assert!(operators.editable_field_names(true).contains(&"hashed_password".to_owned()));
}
```

- On create, a blank `NOT NULL` column is "required"; on edit, blank
  keeps the stored hash.
- The plaintext goes through `password_policy`
  (`PasswordPolicy::default()` when `None`) and a violation shows the
  policy's message.
- The hash runs off the async runtime (`spawn_blocking`), at
  `PasswordUtils`' default cost.
- The column leaves every read surface (list, export, detail, inline),
  even an explicit `list_display`; the label drops the `hashed_` prefix.
- An unknown column is an `AdminConfigError`, and `bulk_edit_fields`
  refuses a password column.

## Log in as: `impersonate`

`AdminRouterOptions::impersonate` ties a handler to a slug: the row's
detail page gains a "Log in as" button, which opens a confirmation and, on
submit, redirects to the URL the handler returns.

```rust
use std::sync::Arc;

use tempest_rust_sdk::admin::{
    ADMIN_IMPERSONATION_TTL, AdminImpersonateHandlers, make_jwt_impersonation_handler,
};
use tempest_rust_sdk::auth::{JwtOptions, JwtUtils};

let jwt = Arc::new(JwtUtils::new(
    "the-secret-your-app-verifies-tokens-with",
    JwtOptions::default(),
));
let mut impersonate: AdminImpersonateHandlers<String> = AdminImpersonateHandlers::new();
impersonate.insert(
    "customers".to_owned(),
    make_jwt_impersonation_handler(
        jwt,
        "https://app.example.com/enter#token={token}",
        ADMIN_IMPERSONATION_TTL,
    )
    .expect("valid template"),
);
assert!(impersonate.contains_key("customers"));
```

- It needs the `AdminPermission::Impersonate` permission, which no admin
  has without an `access_policy`.
- A row with a truthy `is_admin`, or whose `id` is an admin's
  (`AdminAuthBackend::is_admin_identity`), is refused with `403`.
- The form carries a single-use nonce: reloading the submit does not call
  the handler again.
- An `Err(AppError)` from the handler re-renders the confirmation with its
  message (`400`). The URL is never logged: it usually carries a
  credential.
- `make_jwt_impersonation_handler` signs a 15-minute access token with
  `sub` (the row's `id`), `email` and `act = {"sub": <operator>}`.

!!! note "Different from Python"
    The handler lives in `AdminRouterOptions`, per slug, not in
    `AdminModel`: that is where the principal's type is known. Without
    `impersonate_account` the account is always the row itself; without
    `audit_model` nothing is written to an audit table (the log goes to
    `tracing`).

## Who changed it: `created_by` and `updated_by`

A model with the `created_by` and `updated_by` columns (Python's
`AuditMixin`: two nullable `Uuid` columns) gets the operator stamped on
every panel write: create sets both, edit, bulk edit and the inline
formset set `updated_by` (a new formset row, both). A principal whose id
is not a UUID stamps nothing.

The detail page's "Audit" panel shows the author's name
(`AdminAuthBackend::display_name`), or the id when:

- the backend no longer loads that principal (inactive, no admin
  access);
- the principals' model is registered and the `row_scope` hides that
  author from the operator (or the policy denies `View`), so the panel
  does not leak another tenant's user.

The principals' model comes from `AdminAuthBackend::principal_model_name`,
which `UserModelAuthBackend` answers with the entity's `MODEL_NAME`.

## History: `audit_model`

With `audit_model`, the detail page gains the row's timeline, read from
the audit table (`#[model(..., audit_log)]`) by `entity` = model name and
`entity_id` = row id, newest first, up to `ADMIN_AUDIT_HISTORY_LIMIT`
(50). The service writes it, through its own audited repository, as in
Python.

```rust
mod item {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "ItemModel", audit_redact = ["secret"])]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "items")]
    pub struct Model {
        pub title: String,
        pub secret: Option<String>,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

mod audit_log {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "AuditLogModel", audit_log)]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "audit_log")]
    pub struct Model {}

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

use tempest_rust_sdk::admin::{AdminAuditLog, AdminModel, AdminModelOptions};

fn main() {
    let items = AdminModel::new::<item::Entity>(AdminModelOptions {
        exclude_fields: vec!["secret".to_owned()],
        audit_model: Some(AdminAuditLog::new::<audit_log::Entity>()),
        ..AdminModelOptions::default()
    })
    .expect("secret is redacted, so hiding it is fine");
    assert!(items.options.audit_model.is_some());
}
```

- Each entry shows the action (create, update, delete, "logged in as" or
  the event name), the time, the author (as in [Who changed it](#who-changed-it-created_by-and-updated_by))
  and the before/after table, without the hidden columns.
- An update that changed columns the edit form takes gains "Restore": it
  opens the edit form filled with the previous values. A redacted value
  (`[redacted]`) does not come back; nothing changes until you save.
- `exclude_fields` on an audited model only takes columns in
  `audit_redact`: otherwise the audit would store the value the panel
  hides (`AdminConfigError`).

The panel writes the audit itself in two cases, as Python does:

- a **bulk edit** writes one `update` entry per row, in the same
  transaction as the write, with the diff (a column in `audit_redact`
  becomes `[redacted]`);
- **"log in as"** writes the `admin.impersonate` event before calling the
  handler (no record, no credential) and, when the handler refuses,
  `admin.impersonate.failed` with the reason in `context["reason"]`.

## Inlines: children on the detail page

`AdminModelOptions::inlines` is Python's `Inline` (Django's
`TabularInline`): the parent's detail page lists, as a table, the child rows
whose `fk_field` holds the parent's `id`.

- The rows honor the child's `row_scope`; the heading shows the total and
  the table stops at the first `ADMIN_INLINE_ROW_LIMIT` (50), saying how many
  there are.
- The columns are the inline's `list_display`, else the child admin's (or
  every column), always without the hidden ones (`hashed_password`, secrets,
  `exclude_fields`).
- Child registered on the `AdminSite`: each row gets a "View" link and the
  block an "Add" link (`/m/<child>/new?<fk_field>=<parent id>`) when its
  admin has `can_create` and the principal has `Create`.
- Child with no registered admin: rows render without link or "Add",
  judged through a throwaway `AdminModel` of the child.
- A principal without `View` on the child does not see the block.
- An `fk_field` that is not a child column is refused at construction, with
  `AdminConfigError`.

```rust
mod author {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "AuthorModel")]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "authors")]
    pub struct Model {
        pub name: String,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

mod book {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "BookModel")]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "books")]
    pub struct Model {
        pub title: String,
        pub author_id: Uuid,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

use tempest_rust_sdk::admin::{ADMIN_INLINE_ROW_LIMIT, AdminInline, AdminModel, AdminModelOptions};

fn main() {
    let books = AdminInline::new::<book::Entity>("author_id")
        .expect("books has author_id")
        .with_list_display(["title", "is_active"])
        .with_label("Books");
    assert_eq!(books.get_slug(), "books");
    let authors = AdminModel::new::<author::Entity>(AdminModelOptions {
        inlines: vec![books],
        ..AdminModelOptions::default()
    })
    .expect("valid options");
    assert_eq!(authors.options.inlines[0].get_label(), "Books");
    assert_eq!(ADMIN_INLINE_ROW_LIMIT, 50);
    assert!(AdminInline::new::<book::Entity>("writer_id").is_err());
}
```

### Editing on the detail page

`with_editable(true)` swaps the table for a formset: one row of inputs per
child, a blank row to add one and, with `with_can_delete(true)`, a "Delete"
box per row. The button posts to
`POST /admin/m/<parent>/<identity>/inlines/<child>`.

- It needs the child's admin registered with `can_edit` and `Edit` on it;
  otherwise the block stays read-only.
- The fields are the child's editable ones, minus the parent key (taken
  from the URL, never from the form) and the `autocomplete_fields`, which
  stay on the child's own form.
- The blank row only shows with `can_create` and `Create` on the child; a
  filled new row without them answers `403`. The delete box needs the
  inline's and the child admin's `can_delete`, and `Delete`.
- A row of another parent, or outside the child's `row_scope`, is ignored;
  so is an all-blank new row.
- Each row commits on its own, as in Python: when some fail, the others
  stay saved and the detail page comes back with `400`, showing what was
  typed with each field's error.

## Many-to-many

`AdminModelOptions::m2m_fields` is Python's `m2m_fields`
(`relationship(..., secondary=...)`). `SeaORM` keeps no `secondary` the
panel could read from a type-erased model, so the junction is named:
`AdminManyToMany::new::<Target>(name, junction_table, model_column,
target_column)`. The junction needs no model of its own.

- The create and edit forms get a `<select multiple>` of up to
  `FK_OPTION_CAP` target rows, by `created_at` and `id`, inside the
  target's `row_scope`. Without `View` on the target the field is left out
  and its links stay as they are.
- Saving replaces the whole set in the same transaction as the row. A link
  the operator cannot see (outside the scope) is kept; an id outside the
  options is refused with `form.error.fk_missing`.
- The detail page lists the links inside the scope, linked when the target
  has a registered admin.
- A field in `readonly_fields` is neither drawn nor written.

```rust
mod post {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "PostModel")]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "posts")]
    pub struct Model {
        pub title: String,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

mod tag {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "TagModel")]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "tags")]
    pub struct Model {
        pub name: String,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

use tempest_rust_sdk::admin::{AdminManyToMany, AdminModel, AdminModelOptions};

fn main() {
    let tags = AdminManyToMany::new::<tag::Entity>("tags", "post_tags", "post_id", "tag_id")
        .expect("valid relation");
    let posts = AdminModel::new::<post::Entity>(AdminModelOptions {
        m2m_fields: vec![tags],
        ..AdminModelOptions::default()
    })
    .expect("valid options");
    assert_eq!(posts.options.m2m_fields[0].junction(), "post_tags");
}
```

## Custom actions

`AdminModelOptions::actions` is Python's `actions=[...]`: each
`AdminAction` becomes a `custom:<name>` entry of the bulk-action menu,
after the built-in ones. The handler gets an `AdminActionContext` with the
selected ids (only those the `row_scope` reaches, in POST order), the
transaction (`ctx.txn`), the `principal_id` and `now`, the panel's
clock to stamp `updated_at` with.

- `Ok(..)` commits; `Err(AppError)` rolls back and answers the `AppError`.
- An `AdminActionResult` without secrets is flashed on the list; with
  `secrets`, the POST's own response shows each value once, with
  `Cache-Control: no-store` and `Referrer-Policy: no-referrer`.
- `.dangerous()` asks for the strong confirmation.
- The list form carries a single-use nonce: resubmitting the same POST
  comes back with "already submitted" instead of running again.
- Without an `action_policy` on `AdminRouterOptions`, an action needs
  `Edit` on the model; with one, `View` and the policy's approval
  (`AdminActionPolicy`).
- A repeated name on one model is an `AdminConfigError`.

```rust
mod order {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "OrderModel")]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "orders")]
    pub struct Model {
        pub status: String,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

use sea_orm::sea_query::Expr;
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};
use tempest_rust_sdk::admin::{
    AdminAction, AdminActionResult, AdminModel, AdminModelOptions, AdminSecret, AdminValue,
};
use tempest_rust_sdk::exceptions::AppError;

fn main() {
    let ship = AdminAction::new("mark_shipped", "Mark shipped", |ctx| async move {
        let ids: Vec<uuid::Uuid> = ctx
            .ids
            .iter()
            .filter_map(|id| match id {
                AdminValue::Uuid(id) => Some(*id),
                _ => None,
            })
            .collect();
        order::Entity::update_many()
            .col_expr(order::Column::Status, Expr::value("shipped"))
            .filter(order::Column::Id.is_in(ids))
            .exec(ctx.txn.as_ref())
            .await
            .map_err(AppError::from)?;
        Ok(Some(AdminActionResult::new(format!("Shipped {} order(s).", ctx.ids.len()))))
    });
    let issue = AdminAction::new("issue_key", "Issue key", |_ctx| async move {
        let secret = AdminSecret {
            label: "API key".to_owned(),
            value: "sk-123".to_owned(),
        };
        Ok(Some(AdminActionResult::new("Key issued.").with_secrets(vec![secret])))
    })
    .dangerous();
    let orders = AdminModel::new::<order::Entity>(AdminModelOptions {
        actions: vec![ship, issue],
        ..AdminModelOptions::default()
    })
    .expect("unique action names");
    assert!(orders.get_action("issue_key").is_some());
}
```

### Action with an input form

`AdminAction::with_schema` is `admin_action(schema=...)`: picking the
action on the list opens a form generated from a struct with
`#[derive(Schema)]`, carrying the selected ids, and the handler gets the
validated struct.

- Each field becomes a control by its type: `bool` is a checkbox,
  integers and floats are number boxes, `SecretStr` is a password (never
  echoed), dates are pickers, the rest is text. `#[schema(title = "...")]`
  is the label; a field without a default is required; the default
  pre-fills.
- An invalid submission comes back with `400` and Pydantic's message
  under each field; an `Err` from the handler rolls back and comes back
  with the message on top.
- The form carries a single-use nonce: without it the answer is `400`;
  resubmitted, it comes back as "already submitted".
- String enum: implement `FromInput::input_kind` returning
  `InputKind::Choice` to get a select.

```rust
use tempest_rust_sdk::Schema;
use tempest_rust_sdk::admin::{AdminAction, AdminActionResult};

#[derive(Schema)]
struct Refund {
    #[schema(title = "Why", min_length = 3)]
    reason: String,
    #[schema(default = 1, ge = 1)]
    amount: i64,
}

fn main() {
    let refund = AdminAction::with_schema("refund", "Refund", |input: Refund, ctx| async move {
        Ok(Some(AdminActionResult::new(format!(
            "Refunded {} order(s) by {}: {}.",
            ctx.ids.len(),
            input.amount,
            input.reason
        ))))
    });
    assert!(refund.input_fields().is_some());
}
```

!!! note "Different from Python"
    The handler gets the transaction, not a repository (D79).

## Create through a handler: `create_handler`

A row born from a service rather than typed in (an API key generated and
shown once) uses `AdminModelOptions::create_handler`: "+ New" opens a
form generated from the schema, and a valid submission calls the handler
with an `AdminActionContext` whose `ids` is empty. It answers as an action
does: the flash on the list, or the secrets once.

- It replaces the column form: `can_create` becomes `false`, and
  `can_duplicate` with it is an `AdminConfigError`.
- `with_label` changes the button text and the form heading.
- A schema field named like a foreign-key column goes through the same
  target `row_scope` check (`form.error.fk_missing`).
- With a `row_scope`, a row of the model written outside it rolls
  everything back and comes back with `error.out_of_scope`.
- An `Err` from the handler comes back to the form with its message;
  single-use nonce, as on an action.
- `ctx.uuid_factory` mints the `id` the way the panel does.

```rust
mod api_key {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "ApiKeyModel")]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "api_keys")]
    pub struct Model {
        pub name: String,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

use tempest_rust_sdk::Schema;
use tempest_rust_sdk::admin::{
    AdminActionResult, AdminCreateHandler, AdminModel, AdminModelOptions, AdminSecret,
};

#[derive(Schema)]
struct NewKey {
    #[schema(min_length = 2)]
    name: String,
}

fn main() {
    let handler = AdminCreateHandler::new(|input: NewKey, _ctx| async move {
        let secret = AdminSecret {
            label: input.name,
            value: "sk-123".to_owned(),
        };
        Ok(Some(AdminActionResult::new("Key created.").with_secrets(vec![secret])))
    })
    .with_label("New key");
    let keys = AdminModel::new::<api_key::Entity>(AdminModelOptions {
        create_handler: Some(handler),
        ..AdminModelOptions::default()
    })
    .expect("valid options");
    assert!(keys.creates());
}
```

!!! note "Different from Python"
    Python checks each row the session flushes (`before_flush`); here the
    panel counts the model's rows outside the scope before and after the
    handler, in the same transaction (D95).

## Import CSV: `can_import`

`can_import: true` (together with `can_create`) puts "Import" on the list
and opens `/m/{slug}/import`. Importing takes two steps:

1. The upload reads the CSV (UTF-8, BOM accepted, up to
   `ADMIN_IMPORT_MAX_BYTES` = 512 KiB) and validates each row with the
   create form's rules, the `row_scope` check on foreign keys and an
   insert in a transaction that is **rolled back**. The preview shows the
   first `ADMIN_IMPORT_PREVIEW_ROWS` accepted rows and the errors per row
   (the header counts as row 1).
2. Without errors, the preview carries a confirm button with the file in a
   signed token (valid for an hour, bound to the model and the operator).
   Confirming runs the pass again and saves **all or nothing**.

```rust
use tempest_rust_sdk::admin::AdminModelOptions;

fn main() {
    let options = AdminModelOptions {
        can_import: true,
        ..AdminModelOptions::default()
    };
    assert!(options.can_import && options.can_create);
}
```

!!! note "Passwords are not imported"
    `can_import` together with `password_fields` is refused at `register`:
    the file would carry the password in plain text, and the import would
    save the row with no password at all.

### Import `.xlsx`

With the `spreadsheet` feature the same upload takes an `.xlsx` (by its
name or its ZIP signature). The first sheet becomes the CSV the two steps
above already validate, preview and sign, so a workbook goes through the
same rules:

- row 1 is the header; blank rows are skipped;
- an empty cell becomes `""`, a boolean `true`/`false`, a date or time ISO
  8601 (`2026-01-15T00:00:00`), a whole number stored as a float loses its
  `.0` (`3.0` is `3`), a duration is Python's `str()` (`1 day, 2:00:00`);
- reading stops at 32 768 rows and 16 MiB decompressed (the message asks
  to split the file), and the resulting CSV must also fit the 512 KiB;
- a formula **with no calculated value** (what openpyxl and pandas write)
  refuses the file naming the cells, instead of silently importing
  `NULL`; open and save it in Excel or LibreOffice first.

Without the feature an `.xlsx` is refused with the spreadsheet extra's
message, as Python does without `openpyxl`. The reader is the
`spreadsheet` module's own `read_xlsx`:

```rust
use tempest_rust_sdk::spreadsheet::{read_xlsx, Workbook, XlsxCellValue, XlsxLimits, XlsxSource};

fn main() {
    let mut workbook = Workbook::new();
    let sheet = workbook.add_worksheet();
    sheet.write_string(0, 0, "title").expect("cell");
    sheet.write_string(0, 1, "qty").expect("cell");
    sheet.write_string(1, 0, "Alpha").expect("cell");
    sheet.write_number(1, 1, 3.0).expect("cell");
    let bytes: Vec<u8> = workbook.save_to_buffer().expect("xlsx");
    let rows = read_xlsx(&XlsxSource::Bytes(bytes), 0, &XlsxLimits::default()).expect("rows");
    assert_eq!(rows[0]["title"], XlsxCellValue::Text("Alpha".to_owned()));
    assert_eq!(rows[0]["qty"], XlsxCellValue::Int(3));
}
```

## Files: `upload_fields`

`upload_fields` draws the text columns it names as `<input type="file">`
and the form switches to `multipart/form-data`. The file goes to
`upload_storage`, and the column stores the returned key,
`{slug}/{field}/{uuid hex}{extension}`. `upload_accept` restricts a
field's types: the declared type must be listed and, when the list holds
a type recognized from the bytes (PDF, JPEG, PNG, GIF, BMP, WebP, HEIC),
the start of the file must match too. A refused file is a field error and
is never stored.

```rust
use std::sync::Arc;

use indexmap::IndexMap;
use tempest_rust_sdk::admin::{AdminModelOptions, LocalUploadStorage, UploadStorage};

fn main() -> std::io::Result<()> {
    let storage: Arc<dyn UploadStorage> =
        Arc::new(LocalUploadStorage::new(std::env::temp_dir().join("uploads"))?);
    let options = AdminModelOptions {
        upload_fields: vec!["receipt_key".to_owned()],
        upload_storage: Some(storage),
        upload_accept: IndexMap::from([(
            "receipt_key".to_owned(),
            vec!["application/pdf".to_owned()],
        )]),
        ..AdminModelOptions::default()
    };
    assert_eq!(options.upload_fields, ["receipt_key"]);
    Ok(())
}
```

- With no file, an edit keeps the stored key; on create, a `NOT NULL`
  column without a file is a required field. The edit form shows the
  current key and does not ask for a new upload.
- A create refused by another field deletes the file it stored; an edit
  stores only once the rest of the form passed. The file an edit
  replaces stays in the storage, as in Python.
- The detail shows "Download" next to the key:
  `GET /m/{slug}/{id}/upload/{field}` answers `303` to the temporary URL
  (`S3UploadStorage`, feature `s3`) or, without one, to the permanent
  link (`web_view_link`); `LocalUploadStorage` serves the file from disk
  as an attachment, with `nosniff`.
- Another backend implements the `UploadStorage` trait (`write_stream`,
  `delete`, `exists`, `presigned_url`).

## Metrics: cards and areas

`AdminSiteOptions::dashboard_cards` puts business cards at the top of the
dashboard: a `MetricCard` computes a `CardData` from the database, which is
a value (`MetricValue`), a comparison with the previous period
(`MetricTrend`, with arrow and percentage), a split into segments
(`MetricPartition`) or a series over time (`MetricSeries`, line or bars in
an inline SVG, no JavaScript). A card that fails is left off the
dashboard, with the error in the log.

`AdminSiteOptions::metrics_areas` generates indicator pages at
`/metrics/{slug}`, listed under "Metrics" in the sidebar. A `MetricsArea`
declares its fields (`MetricField`, one card per field, with title and
description) and the provider that returns a `MetricsRecord` with one
value per field. A plain number becomes a value card with the unit from
`units`; `thresholds` paints the card green, yellow or red. With
`date_range`, the page draws the from/to form in the site's
`display_timezone`, validates `?start=&end=` (an invalid date, an end
before the start or a period above `max_days` answer `400` with the error
on the page) and hands the `DateRange` to the provider. A provider that
fails (or leaves a field out) shows the error banner instead of the cards.

```rust
use tempest_rust_sdk::admin::{
    AdminSite, AdminSiteOptions, AdminValue, DateRangeFilter, MetricCard, MetricField,
    MetricSeries, MetricSeriesKind, MetricTrend, MetricValue, MetricsArea, MetricsAreaOptions,
    MetricsRecord, SeriesLabel, Threshold,
};

fn main() {
    let orders = MetricCard::new("Orders today", |_db| async {
        Ok(MetricValue::new(AdminValue::Int(42)).with_unit("orders").into())
    });
    let revenue = MetricCard::new("Revenue", |_db| async {
        Ok(MetricTrend::new(1250.0, 1000.0).with_unit("BRL").into())
    });
    let rides = MetricsArea::new(
        "Rides",
        vec![
            MetricField::new("created").with_title("Rides created"),
            MetricField::new("per_day").with_title("Per day"),
        ],
        |_db, period| async move {
            let days: i64 = period.map_or(0, |period| period.days());
            let points: Vec<(SeriesLabel, f64)> = vec![(SeriesLabel::from("total"), 3.0)];
            Ok(MetricsRecord::from([
                ("created".to_owned(), days.into()),
                (
                    "per_day".to_owned(),
                    MetricSeries::new(points, MetricSeriesKind::Bar)
                        .expect("finite")
                        .with_total()
                        .into(),
                ),
            ]))
        },
        MetricsAreaOptions {
            thresholds: [(
                "created".to_owned(),
                Threshold::new(100.0, 40.0, false).expect("ordered"),
            )]
            .into_iter()
            .collect(),
            date_range: Some(DateRangeFilter::new(7, 90).expect("lengths")),
            ..MetricsAreaOptions::default()
        },
    )
    .expect("valid area");
    let site = AdminSite::new(
        "Shop",
        AdminSiteOptions {
            dashboard_cards: vec![orders, revenue],
            metrics_areas: vec![rides],
            ..AdminSiteOptions::default()
        },
    )
    .expect("distinct slugs");
    assert_eq!(site.metrics_areas()[0].slug, "rides");
}
```

!!! note "Who opens the areas"
    The areas are the `AdminSurface::Metrics` surface. Without an
    `access_policy`, everyone opens them; with an `access_policy` and no
    `surface_policy`, nobody does (the page answers `403` and leaves the
    sidebar). `AdminRouterOptions::surface_policy` decides per principal.

## Location maps: `location_maps`

With the `geo` feature, `AdminSiteOptions::location_maps` builds one page
per `BrLocationMap` at `/maps/{slug}`, listed under "Maps" in the sidebar:
Brazil with each state shaded by its row count and a bubble per city, the
legend, the state and city tables, and how many rows have no location. The
counts are `br_location_distribution` over a table with
`#[model(..., br_location)]`, Python's `BRLocationMixin` (columns `city`,
`state` and `city_ibge_code`, written by
`BrLocationMixin::set_br_location`); the map is `render_br_map_svg`, with
no network.

`where_` is a closure that builds the condition on every request (Python's
`where`), `city_limit` (50) caps the cities and `value_label` ("users") is
the word after each number. The slug comes from the title, accents dropped
(`"Usuários por estado"` becomes `usuarios-por-estado`), and two maps with
the same slug are refused by `AdminSite::new`.

```rust
use std::sync::Arc;

use sea_orm::{ColumnTrait, Condition};
use tempest_rust_sdk::admin::{AdminSite, AdminSiteOptions, BrLocationMap, BrLocationMapOptions};

mod customers {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "CustomerModel", br_location)]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "customers")]
    pub struct Model {
        pub name: String,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

fn main() {
    let active = BrLocationMap::new::<customers::Entity>(
        "Active customers",
        BrLocationMapOptions {
            where_: Some(Arc::new(|| {
                Condition::all().add(customers::Column::IsActive.eq(true))
            })),
            city_limit: 20,
            value_label: "customers".to_owned(),
        },
    )
    .expect("title with a letter");
    let site = AdminSite::new(
        "Shop",
        AdminSiteOptions {
            location_maps: vec![active],
            ..AdminSiteOptions::default()
        },
    )
    .expect("distinct slugs");
    assert_eq!(site.location_maps()[0].slug, "active-customers");
}
```

!!! note "Who sees the map"
    The map shows the table's data, aggregated, so it asks `View` of the
    `access_policy`: of the table's registered `AdminModel` or, when the
    table is not registered, of a throwaway `AdminModel` over it. Denied,
    the link leaves the sidebar and the page answers `403`. A count that
    fails shows the warning in place of the map, with the error in the log.

## SQL console: `sql_shell`

The `admin-sql` feature (Python's `[admin-sql]` extra) brings the SQL
console: `AdminRouterOptions::sql_shell` with a `SqlShellService` mounts
`GET`/`POST {prefix}/sql` and the "SQL console" sidebar link. Every
statement goes through the analyser (`sqlparser`, where Python uses
`sqlglot`) and the `SqlShellPolicy` before it reaches the database:

- **read-only by default**: `capabilities` is `{Read}`, and under a
  read-only policy the transaction is **rolled back** at the end, so a
  `SELECT` that writes as a side effect leaves nothing behind;
- one statement per submission (`max_statements = 1`), classified by what
  it does inside: a CTE that deletes is `Delete`, not `Read`;
- `allowed_tables` and `denied_tables` (deny wins), `max_rows` (1000) cuts
  the result, `require_where` refuses `UPDATE`/`DELETE` without `WHERE`,
  and `statement_timeout_ms` becomes `SET LOCAL statement_timeout` on
  PostgreSQL (SQLite has no equivalent);
- the POST needs the session's CSRF token, and every attempt, allowed or
  refused, goes to the `auditor`.

Who opens the console is up to `surface_policy`, a
`(principal, AdminSurface) -> bool` function. Without one, the console
opens for everyone when there is no `access_policy` and for **no one**
when there is: a principal who sees only some models would otherwise read
any table through the console. Denied, the page and the POST answer `403`
and the link goes away.

```rust
use std::collections::BTreeSet;
use std::sync::Arc;

use sea_orm::DatabaseConnection;
use tempest_rust_sdk::admin::{
    AdminAuthBackend, AdminRouterOptions, AdminSurface, SqlDialect, SqlShellPolicy,
    SqlShellService, SqlShellServiceOptions, analyze_sql, check_policy,
};

fn mount<B: AdminAuthBackend>(options: &mut AdminRouterOptions<B>, console_db: DatabaseConnection) {
    let policy = SqlShellPolicy {
        max_rows: 500,
        denied_tables: BTreeSet::from(["users".to_owned()]),
        ..SqlShellPolicy::default()
    };
    let shell = SqlShellService::new(
        console_db,
        SqlShellServiceOptions {
            policy,
            dialect: Some(SqlDialect::Postgres),
            ..SqlShellServiceOptions::default()
        },
    )
    .expect("policy");
    options.sql_shell = Some(shell);
    options.surface_policy = Some(Arc::new(|_principal: &B::Principal, surface: AdminSurface| {
        surface == AdminSurface::Sql
    }));
}

fn main() {
    let statements = analyze_sql("DELETE FROM orders", Some(SqlDialect::Postgres)).unwrap();
    assert_eq!(
        check_policy(&statements, &SqlShellPolicy::default()).as_deref(),
        Some("delete is not permitted; this console may: read"),
    );
}
```

!!! warning "The filter is not the boundary"
    The analyser is defence in depth: it catches a `DROP` typed by mistake
    and an `UPDATE` without `WHERE`, but SQL has too many dialects and
    functions for an allowlist to be complete. The boundary that holds is
    the **database user**: point the console at a connection whose role
    has only `SELECT` on the tables it may read.

## Tasks and logs: `tasks` and `show_logs`

Two pages that are not about one model. `show_logs: true` mounts `/logs`
(a paginated list, filtered by source and by message, traceback folded)
and `/logs/export` (markdown or JSON, up to 500 records), reading the JSON
files `configure_logging` writes to `log_dir`. `tasks` mounts `/tasks`
(persisted runs and the declared schedule), `/tasks/{job_id}` and the
cancel action `POST /tasks/{job_id}/cancel`.

The panel reads runs from an `AdminJobStore`, the trait with the three
methods of Python's `JobStore` (`list_recent`, `get`, `cancel`): the crate
does not port `JobStore`, so you implement it over your job table. With
the `tasks` feature, `TaskPanelService::from_queue` (or `with_queue`) also
shows the schedule the `TaskQueue` declares.

```rust
use std::sync::Arc;

use tempest_rust_sdk::admin::{
    AdminJob, AdminJobStore, AdminSurface, AdminSurfacePolicy, TaskPanelService,
};
use tempest_rust_sdk::core::BoxFuture;
use tempest_rust_sdk::exceptions::AppError;
use uuid::Uuid;

struct NoJobs;

impl AdminJobStore for NoJobs {
    fn list_recent<'a>(
        &'a self,
        _status: Option<&'a str>,
        _limit: u64,
    ) -> BoxFuture<'a, Result<Vec<AdminJob>, AppError>> {
        Box::pin(async { Ok(Vec::new()) })
    }

    fn get(&self, _job_id: Uuid) -> BoxFuture<'_, Result<Option<AdminJob>, AppError>> {
        Box::pin(async { Ok(None) })
    }

    fn cancel(&self, _job_id: Uuid) -> BoxFuture<'_, Result<Option<AdminJob>, AppError>> {
        Box::pin(async { Ok(None) })
    }
}

fn main() {
    let panel = TaskPanelService::from_job_store(Arc::new(NoJobs)).with_recent_limit(10);
    assert!(panel.shows_runs());
    let logs_only: AdminSurfacePolicy<String> =
        Arc::new(|_principal: &String, surface| surface == AdminSurface::Logs);
    assert!(logs_only(&"ana".to_owned(), AdminSurface::Logs));
}
```

On `AdminRouterOptions`, set `show_logs`, `log_dir`, `tasks` and, if you
want, `surface_policy`. With no policy both pages open to every admin;
with only an `access_policy` they stay closed (`403`) until a
`surface_policy` opens them, as in Python. The sidebar link shows only to
whoever may open the page.

!!! note "Cancelling is cooperative"
    Cancelling only flips the row's status; the worker notices at its next
    checkpoint. The page the `303` lands on may still say `running` for a
    moment.

## Storage: `storage`

With the `admin` and `storage` features, `storage` mounts a browser over
one bucket: `/storage` lists a "folder" (folders first, paginated),
`/storage/object` shows one object (metadata, preview and, for text, an
editor), `/storage/raw` serves the bytes, and the upload, replace, edit,
rename and delete `POST`s live under `/storage/...`, all behind CSRF.
Folders are not objects: they are the `/` prefixes of the keys.

The service talks to any `AdminStorageClient`;
`LocalObjectStorageClient` and, with `s3`, `AsyncS3Client` implement it.

```rust
use std::sync::Arc;

use tempest_rust_sdk::admin::{StorageBrowserOptions, StorageBrowserService};
use tempest_rust_sdk::storage::{LocalObjectStorageClient, LocalStorageOptions};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let store = LocalObjectStorageClient::new(
        std::env::temp_dir().join("tempest-admin-storage-doc-en"),
        "https://api.example.com",
        "a-signing-secret-of-at-least-32-bytes!",
        LocalStorageOptions::default(),
    )?;
    let browser = StorageBrowserService::new(
        Arc::new(store),
        StorageBrowserOptions {
            label: Some("files".to_owned()),
            page_size: 50,
            ..StorageBrowserOptions::default()
        },
    )?;
    assert!(!browser.read_only());
    Ok(())
}
```

Set `AdminRouterOptions::storage = Some(browser)`. Access follows the
other surfaces: open with no policy, closed (`403`) with only an
`access_policy` until a `surface_policy` grants `AdminSurface::Storage`.
`read_only: true` keeps listing, preview and download and answers `403` to
every write. `max_upload_bytes` (25 MiB) caps upload and replace;
`max_text_bytes` (256 KiB) caps the preview and the text editor.

!!! warning "The preview never renders HTML"
    `/storage/raw` serves `inline` only the `INLINE_SAFE_MEDIA_TYPES`
    (images, audio, video, PDF, plain text), always with `nosniff` and a
    sandboxing CSP. HTML, SVG and JSON show as escaped source in the page
    and download as attachments.

## Display timezone

`display_timezone` (on `AdminSiteOptions` or `AdminModelOptions`) is the
IANA zone the panel shows and reads timestamps in; a model without one
takes the site's at `register`. The database stays UTC.

- The list, the detail page and the created/updated stamps show local time
  with the offset beside it (`-03:00`).
- The edit form fills the `datetime-local` input in local time, with the
  hint "Timezone: … — stored as UTC". A value without an offset is local
  time; one with an offset already names its instant. A time that does not
  exist (the start of daylight saving) moves forward; a repeated one takes
  the first occurrence.
- The date filter and its shortcuts read the day in that zone.
- Exports and inlines stay UTC, as in Python.
- A zone the host's tz database does not know is refused at construction.

```rust
mod event {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "EventModel")]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "events")]
    pub struct Model {
        pub starts_at: DateTimeUtc,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

use tempest_rust_sdk::admin::{AdminModel, AdminModelOptions, AdminSite, AdminSiteOptions};

fn main() {
    let mut site = AdminSite::new(
        "Shop",
        AdminSiteOptions {
            display_timezone: Some("America/Sao_Paulo".to_owned()),
            ..AdminSiteOptions::default()
        },
    )
    .expect("known zone");
    site.register(
        AdminModel::new::<event::Entity>(AdminModelOptions::default()).expect("valid options"),
    )
    .expect("free slug");
    let events = site.get("events").expect("registered");
    assert_eq!(events.options.display_timezone.as_deref(), Some("America/Sao_Paulo"));
}
```

## Manual payout preset (`manual_payout_admin`)

For a manual payout table (`#[model(..., manual_payout)]`),
`manual_payout_admin::<Payout>(storage, options)` returns a configured
`AdminModel`:

- list filtered by `status` (`Pendente` / `Pago` / `Cancelado` /
  `Recusado`), searchable by `correlation_id`, ordered `-created_at`, with
  no create, no delete and no activate/deactivate (`is_active` read-only);
- every financial column read-only;
- `receipt_key` as a PDF-only upload field (`application/pdf` + `%PDF-`
  sniffing), downloadable from the detail page and locked once the row
  leaves `pending` (`validate_edit`);
- `rejection_reason` editable while `pending` and locked once final
  (`readonly_fields_for`);
- the "Marcar como pago" action (`MARK_PAID_ACTION`) and, when
  `ManualPayoutAdminOptions::ledger` carries a
  `ManualPayoutLedger::new::<User, Entry>(...)`, also "Recusar e devolver"
  (`REJECT_ACTION`, marked dangerous).

```rust
use std::sync::Arc;

use tempest_rust_sdk::admin::{
    LocalUploadStorage, MARK_PAID_ACTION, ManualPayoutAdminOptions, ManualPayoutLedger,
    REJECT_ACTION, manual_payout_admin,
};
use tempest_rust_sdk::wallet::WalletLedgerOptions;

mod user {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "PayoutUser", wallet_balance)]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "payout_users")]
    pub struct Model {}

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

mod entry {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "PayoutEntry", wallet_entry)]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "payout_entries")]
    pub struct Model {}

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

mod payout {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "ManualPayout", manual_payout)]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "manual_payouts")]
    pub struct Model {}

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let dir = std::env::temp_dir().join(format!("tempest-doc-payout-{}", uuid::Uuid::new_v4()));
    let storage = Arc::new(LocalUploadStorage::new(&dir)?);
    let admin = manual_payout_admin::<payout::Entity>(
        storage,
        ManualPayoutAdminOptions {
            ledger: Some(ManualPayoutLedger::new::<user::Entity, entry::Entity>(
                WalletLedgerOptions::default(),
            )),
            ..ManualPayoutAdminOptions::default()
        },
    )?;
    assert!(admin.get_action(MARK_PAID_ACTION).is_some());
    assert!(admin.get_action(REJECT_ACTION).is_some());
    assert_eq!(admin.get_verbose_name_plural(), "Saques manuais");
    let _ = std::fs::remove_dir_all(&dir);
    Ok(())
}
```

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
- There is one `row_scope`, on `AdminRouterOptions`, and it picks the
  model from its argument; in Python each `AdminModel` has its own. It is
  synchronous and typed: there is no `AdminRowScopeError` for one that
  returns something that is not a clause (D71). During FK validation, a
  target returning `None` is treated as having no `row_scope` (the database
  constraint handles missing rows); return `Some(Condition::all())` to keep
  the target marked as scoped for a superuser (D72).
- The dashboard has no system panel (CPU, memory, disk) and no recent
  activity.
- `MetricsArea` takes the field list and a provider returning a
  `MetricsRecord`; in Python they are a Pydantic schema, a service class
  and the method name (D99).
- A `Numeric` column reads as `f64`, not `Decimal`: the CSV/JSON export writes `12.5`
  where Python writes `12.50` (and `"12.50"` in the JSON), and a negative
  value stays a number, without the `'` Python puts in front (D11).
- A zero `export_max_rows` is refused when the router is built; Python
  takes it and answers `500` to every export (D11).
- An `AdminInline` whose `fk_field` is not a child column is refused at
  construction; Python takes it and fails when the parent's detail page
  opens (D11).
- `choices` takes `(value, label)` pairs only; Python also takes an
  `Enum` class (labels from the member names) or bare values, written
  here as pairs (D83).
- The `can_duplicate` copy blanks the columns declared `unique` on
  themselves; those of a composite unique index, which Python blanks too,
  are copied (SeaORM does not expose the composite key) (D85).
- The `LocalUploadStorage` download sends no `etag` or `last-modified`,
  which Starlette's `FileResponse` sends (D98).
- `BrLocationMap` takes the table by type (`new::<E>`), bound by
  `BrLocationMixin`: Python's `TypeError` for a model without the columns
  is a compile error. A state written by hand that is not a Brazilian
  acronym answers `500`, as in Python (D104).
- `manual_payout_admin::<E>(upload_storage, options)` takes the optional
  wallet ledger via `ManualPayoutLedger::new::<U, W>(WalletLedgerOptions)`
  instead of Python's `ledger_factory(session)`, and `validate_edit` sees
  uploaded filenames in `FormValues` for `upload_fields` (D106).

## Not ported yet

Nothing from the D51 map: the location maps closed the panel (D104). What
still differs is in the section above.
