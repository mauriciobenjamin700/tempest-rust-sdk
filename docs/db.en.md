# Database

The database layer is the port of `tempest_fastapi_sdk.db` on SeaORM. It sits
behind one feature per driver:

```toml
[dependencies]
tempest-rust-sdk = { version = "0.1", features = ["sqlite"] }
sea-orm = { version = "2.0.4", default-features = false, features = ["macros", "with-chrono", "with-json", "with-uuid"] }
```

`postgres` turns on the PostgreSQL driver; both can be on at once. `sea-orm`
goes in your `Cargo.toml` too because `DeriveEntityModel` generates code that
names it directly.

## The connection

`AsyncDatabaseManager` is created once and shared by the application:

```rust
use tempest_rust_sdk::db::{AsyncDatabaseManager, DatabaseOptions};

# #[tokio::main(flavor = "current_thread")]
# async fn main() {
let manager = AsyncDatabaseManager::new("sqlite+aiosqlite:///:memory:", DatabaseOptions::default());
assert!(!manager.is_connected());

manager.connect().await.unwrap();
assert!(manager.health_check().await);

let connection = manager.connection().unwrap();
# let _ = connection;
manager.disconnect().await.unwrap();
# }
```

The Python URL works as it is: `sqlite+aiosqlite:///./app.db` opens
`./app.db`, and `postgresql+asyncpg://...` becomes `postgresql://...`. The
options (`pool_size`, `max_overflow`, `pool_recycle`, `sqlite_wal`,
`sqlite_busy_timeout`, `sqlite_foreign_keys`) have the Python names and
defaults.

!!! tip "In-memory SQLite"
    With `:memory:`, every connection of the pool would open its own empty
    database. The manager swaps the URL for a shared in-memory database, so
    a table created on one connection shows up on all of them.

The manager's `db_url_safe()` and `Debug` hide the password:
`postgresql://app:***@db/app`.

## The model

In Python, every model inherits from `BaseModel` and gets `id`, `is_active`,
`created_at` and `updated_at`. Here the `#[model]` attribute does the same on
a SeaORM model:

```rust
mod product {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "ProductModel")]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "product")]
    pub struct Model {
        pub name: String,
        pub price: Option<i64>,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

use sea_orm::{ActiveModelTrait, ConnectionTrait, DbBackend, Schema, Set};
use tempest_rust_sdk::db::{AsyncDatabaseManager, DatabaseOptions};

# #[tokio::main(flavor = "current_thread")]
# async fn main() {
let manager = AsyncDatabaseManager::new("sqlite::memory:", DatabaseOptions::default());
manager.connect().await.unwrap();
let db = manager.connection().unwrap();
db.execute(&Schema::new(DbBackend::Sqlite).create_table_from_entity(product::Entity))
    .await
    .unwrap();

let created = product::ActiveModel {
    name: Set("Notebook".to_owned()),
    ..Default::default()
}
.insert(&db)
.await
.unwrap();

assert!(!created.id.is_nil());
assert!(created.is_active);
assert_eq!(created.created_at, created.updated_at);
# }
```

The attribute goes **above** `DeriveEntityModel`. On insert, each default
column you left unset gets the Python value: a new UUID, `true` and the
current instant (in microseconds, like `datetime`). On update, `updated_at`
moves forward, like SQLAlchemy's `onupdate`.

| Argument | Effect |
| --- | --- |
| `name = "..."` | **Required.** The Python class name, carried by messages (`"ProductModel not found"`). |
| `integer_pk` | An auto-incremented integer `id`, like `IntegerPrimaryKeyMixin`. |
| `soft_delete` | Adds `deleted_at`. |
| `custom_behavior` | Skips the `ActiveModelBehavior`. Write your own and call `tempest_rust_sdk::db::stamp` in `before_save`. |

## Filters

In Python, the repository takes `filters` as a dictionary. Here it is the
same dictionary, in JSON: `Filters`, which is what a pagination filter's
`get_conditions()` returns. The keys follow the Python conventions:

```rust
# mod product {
#     use sea_orm::entity::prelude::*;
#     #[tempest_rust_sdk::db::model(name = "ProductModel")]
#     #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#     #[sea_orm(table_name = "product")]
#     pub struct Model {
#         pub name: String,
#         pub category: Option<String>,
#         pub price: Option<i64>,
#     }
#     #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
#     pub enum Relation {}
# }
use sea_orm::{DbBackend, EntityTrait, QueryFilter, QueryTrait};
use serde_json::json;
use tempest_rust_sdk::db::filters_condition;

let filters = json!({"category": ["books", "games"], "price__gte": 10, "name": "50%"});
let condition = filters_condition::<product::Entity>(filters.as_object().unwrap()).unwrap();

let sql = product::Entity::find()
    .filter(condition)
    .build(DbBackend::Sqlite)
    .to_string();
assert!(sql.contains(r#""product"."category" IN ('books', 'games')"#));
assert!(sql.contains(r#""product"."price" >= 10"#));
assert!(sql.contains(r#"LOWER("product"."name") LIKE '%50\%%' ESCAPE '\'"#));
```

| Key | Condition |
| --- | --- |
| `column` | equality; `null` is `IS NULL`; an array is `IN`; a boolean is `IS` |
| `name` with text | contains, case-insensitive, with `%` and `_` literal |
| `column` with `YYYY-MM-DD` on a date or timestamp | the whole day, `date(column) = value` |
| `column__gt`, `__gte`, `__lt`, `__lte`, `__ne` | comparison; `__ne` with `null` is `IS NOT NULL` |
| `column__in`, `__notin`, `__not_in` | membership; a lone value becomes a one-item list |
| `column__between` | `[lo, hi]`, in that order |
| `column__iexact` | case-insensitive equality |
| `column__like`, `__ilike` | the client's pattern, unescaped |
| `column__contains`, `__icontains`, `__startswith`, `__endswith` | substring, prefix, suffix; case-insensitive and escaped |
| `column__isnull` | `IS NULL` when truthy, `IS NOT NULL` when falsy |
| `start_in`, `end_in` | the day range of the `date` column, or of `created_at` |

!!! warning "A wrong key is an error, not an ignored filter"
    `{"usr_id": 1}` answers `422 UNKNOWN_FILTER_KEY`. Ignoring the key would
    make the query return **every** row, and a `delete_many` would empty the
    table. For the same reason, `{"price__between": [1]}` answers
    `422 INVALID_FILTER_VALUE`.

`null` on an operator that cannot express it (`{"price__gt": null}`) drops
the condition and logs a `tracing` warning naming the key, like Python's
`DroppedFilterWarning`.

## Q

`Q` combines conditions with `&`, `|` and `!`, as in Python:

```rust
# mod product {
#     use sea_orm::entity::prelude::*;
#     #[tempest_rust_sdk::db::model(name = "ProductModel")]
#     #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#     #[sea_orm(table_name = "product")]
#     pub struct Model {
#         pub status: String,
#         pub role: String,
#     }
#     #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
#     pub enum Relation {}
# }
use serde_json::json;
use tempest_rust_sdk::db::Q;

let open = Q::new(json!({"status": "open"})) | Q::new(json!({"status": "pending"}));
let tree = open & !Q::new(json!({"role": "guest"}));

assert!(tree.resolve::<product::Entity>().unwrap().is_some());
assert!(Q::new(json!({"usr_id": 1})).resolve::<product::Entity>().is_err());
```

A ready SeaORM condition, written with the typed columns, also fits where
the repository takes a `Q`: `Where` accepts both.

## Different from Python

- A value that does not fit the column type (`{"price__between": ["x", 1]}`
  on an integer column) answers `422 INVALID_FILTER_VALUE`. Python sends it
  to the database, which returns no rows on SQLite and a 500 on PostgreSQL.
- `ilike` and friends lowercase the **pattern** in Rust, with Unicode, so
  the search `"CAFÉ"` finds `"café"` on SQLite too. The **column** still
  goes through SQLite's `lower()`, which only knows ASCII: a row stored as
  `"CAFÉ"` is not found by `"café"` on SQLite, here or in Python. On
  PostgreSQL both find it.

!!! note "The repository comes next"
    `BaseRepository`, with `paginate`, `cursor_paginate` and the writes, is
    the next slice. Until then, `filters_condition` and `Q::resolve` hand
    the condition to a SeaORM query.

## Recap

- One feature per driver; the Python URL works.
- `#[model(name = "...")]` adds the `BaseModel` columns and fills the
  defaults.
- `Filters` is the Python dictionary, with the same keys and the same
  errors; `Q` combines conditions.
