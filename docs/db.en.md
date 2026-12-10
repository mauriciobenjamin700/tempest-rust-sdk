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

## The repository

`BaseRepository` is the Python generic repository. It takes a SeaORM
connection and the model, and already knows how to read, paginate, search
and write:

```rust
# mod product {
#     use sea_orm::entity::prelude::*;
#     #[tempest_rust_sdk::db::model(name = "ProductModel")]
#     #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#     #[sea_orm(table_name = "product")]
#     pub struct Model {
#         #[sea_orm(unique)]
#         pub sku: String,
#         pub name: String,
#     }
#     #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
#     pub enum Relation {}
# }
use sea_orm::{ConnectionTrait, DbBackend, Schema, Set};
use serde_json::json;
use tempest_rust_sdk::db::{
    AsyncDatabaseManager, BaseRepository, DatabaseOptions, GetOptions, PaginateOptions,
};

# #[tokio::main(flavor = "current_thread")]
# async fn main() {
# let manager = AsyncDatabaseManager::new("sqlite::memory:", DatabaseOptions::default());
# manager.connect().await.unwrap();
let db = manager.connection().unwrap();
# db.execute(&Schema::new(DbBackend::Sqlite).create_table_from_entity(product::Entity)).await.unwrap();
let products = BaseRepository::<product::Entity>::new(&db);

let created = products
    .add(product::ActiveModel {
        sku: Set("A1".to_owned()),
        name: Set("Notebook".to_owned()),
        ..Default::default()
    })
    .await
    .unwrap();

let page = products
    .paginate(json!({"name": "note"}).as_object().unwrap(), PaginateOptions::default())
    .await
    .unwrap();
assert_eq!((page.total, page.pages), (1, 1));

let duplicate = products
    .add(product::ActiveModel {
        sku: Set("A1".to_owned()),
        name: Set("Outro".to_owned()),
        ..Default::default()
    })
    .await
    .unwrap_err();
assert_eq!((duplicate.status_code, duplicate.message.as_str()), (409, "Conflict creating ProductModel"));

products.delete(created.id).await.unwrap();
let missing = products.get_by_id(created.id, GetOptions::default()).await.unwrap_err();
assert_eq!(missing.message, "ProductModel not found");
# }
```

The Python optional arguments become options structs with the same names
and `Default`: `GetOptions`, `ListOptions`, `PaginateOptions`,
`CursorPaginateOptions`, `SearchOptions` and `WhereOptions`. Python's
`where=` is `where_`, because `where` is a keyword.

| Method | Returns | Error |
| --- | --- | --- |
| `get`, `get_by_id` | the record | 404 with the configured message |
| `get_or_none`, `first` | `Option` | — |
| `exists`, `count` | `bool`, `u64` | — |
| `list`, `search` | `Vec` (empty is success) | search with no column or a secret one: 422 |
| `paginate` | `BasePaginationSchema` | `PAGE_SIZE_TOO_LARGE`, `ORDER_BY_NOT_ALLOWED` |
| `cursor_paginate` | `CursorPaginationSchema` | the same, and 422 for an invalid cursor |
| `add`, `add_all`, `update` | the record as stored | 409 on a constraint violation |
| `delete`, `soft_delete`, `restore` | `()`, the record | 404 |
| `delete_many` | how many rows | — |

The cursor comes out as Python's, byte for byte: a client can start
scrolling on one backend and carry on with the other.

### Limits and messages

`RepositoryOptions` holds the Python constructor arguments:
`orderable_columns`, `max_page_size`, `searchable_columns`, the exception
factories (`not_found_exception`, `conflict_exception` and the per-operation
ones) and the messages. Use `BaseRepository::with_options`, which refuses a
column the model does not have: a typo in the list would block the column on
every request.

### Transactions

A repository on the pool commits each write at once. For several writes in
one block, open a transaction and build the repository on it:

```rust
# mod product {
#     use sea_orm::entity::prelude::*;
#     #[tempest_rust_sdk::db::model(name = "ProductModel")]
#     #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#     #[sea_orm(table_name = "product")]
#     pub struct Model {
#         pub name: String,
#     }
#     #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
#     pub enum Relation {}
# }
# use sea_orm::{ConnectionTrait, DbBackend, Schema, Set};
# use tempest_rust_sdk::db::{AsyncDatabaseManager, BaseRepository, DatabaseOptions, Filters, WhereOptions};
# fn named(name: &str) -> product::ActiveModel {
#     product::ActiveModel { name: Set(name.to_owned()), ..Default::default() }
# }
# #[tokio::main(flavor = "current_thread")]
# async fn main() -> Result<(), tempest_rust_sdk::AppError> {
# let manager = AsyncDatabaseManager::new("sqlite::memory:", DatabaseOptions::default());
# manager.connect().await.unwrap();
# let db = manager.connection().unwrap();
# db.execute(&Schema::new(DbBackend::Sqlite).create_table_from_entity(product::Entity)).await.unwrap();
let products = BaseRepository::<product::Entity>::new(&db);

let transaction = products.transaction().await?;
let inside = BaseRepository::<product::Entity, _>::new(&transaction);
inside.add(named("Caneta")).await?;
inside.add(named("Lápis")).await?;
transaction.commit().await.unwrap();

assert_eq!(products.count(&Filters::new(), WhereOptions::default()).await?, 2);
# Ok(())
# }
```

Inside a transaction, `savepoint()` opens a return point: rolling the
savepoint back undoes only what came after it. `add_all` already runs in its
own transaction: all or nothing.

!!! note "What did not come over from Python"
    `commit`, `flush`, `rollback` and `autocommit`: in SeaORM each write on
    the pool is already committed, and a transaction commits or rolls back
    through its own object. `with_` (loading relationships) comes with
    relations. Bulk writes (`bulk_update`, `bulk_upsert`) are on the
    roadmap of later versions. Audit and outbox have their own page:
    [Audit, outbox and event sourcing](events.md).

### Batch writes

Besides `add_all`, the repository has Python's writes that run one
statement and never load the rows:

| Method | What it does |
| --- | --- |
| `update_many(models)` | saves several records in one transaction, with the signals |
| `bulk_update(filters, values)` | `UPDATE ... WHERE`, returns how many rows changed |
| `update_returning(filters, values, returning, where_)` | the same, returning the asked columns of each row |
| `bulk_create_values(rows)` | `INSERT` of several rows, returns how many |
| `bulk_upsert(rows, conflict_columns, conflict)` | `INSERT ... ON CONFLICT`, returns the rows written |
| `delete_batch(ids)` | deletes by id, returns how many |

The values are a `Values`, with `F` for arithmetic the database does:
`F::new("stock") - 1` loses no concurrent update. In the upsert,
`UpsertConflict` says what to do with the row that exists: update every
column, only some, write expressions (`F::excluded` is the incoming value)
or keep it.

### Signals

`connect::<E>(signal, handler)` registers a handler for `PreSave`,
`PostSave`, `PreDelete` or `PostDelete` of every write of `E` the
repository makes one record at a time (`add`, `add_all`, `update`,
`update_many`, `soft_delete`, `restore`, `delete`). An `Err` from
`PreSave` cancels the write. The batch writes fire no signal, as in Python.

```rust
# mod product {
#     use sea_orm::entity::prelude::*;
#     #[tempest_rust_sdk::db::model(name = "ProductModel")]
#     #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#     #[sea_orm(table_name = "product")]
#     pub struct Model {
#         #[sea_orm(unique)]
#         pub sku: String,
#         pub stock: i32,
#     }
#     #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
#     pub enum Relation {}
# }
use std::sync::Arc;

use sea_orm::{ConnectionTrait, DbBackend, Schema};
use serde_json::{Map, Value, json};
use tempest_rust_sdk::db::{
    AsyncDatabaseManager, BaseRepository, DatabaseOptions, F, RepositorySignalEnum, SignalInstance,
    UpsertConflict, Values, connect,
};

fn row(value: Value) -> Map<String, Value> {
    value.as_object().unwrap().clone()
}

# #[tokio::main(flavor = "current_thread")]
# async fn main() -> Result<(), tempest_rust_sdk::AppError> {
# let manager = AsyncDatabaseManager::new("sqlite::memory:", DatabaseOptions::default());
# manager.connect().await.unwrap();
# let db = manager.connection().unwrap();
# db.execute(&Schema::new(DbBackend::Sqlite).create_table_from_entity(product::Entity)).await.unwrap();
connect::<product::Entity>(
    RepositorySignalEnum::PostSave,
    Arc::new(|instance| {
        Box::pin(async move {
            if let SignalInstance::Stored(row) = instance {
                tracing::info!(sku = row.sku, "saved");
            }
            Ok(())
        })
    }),
);

let repo: BaseRepository<'_, product::Entity> = BaseRepository::new(&db);
repo.bulk_create_values(&[row(json!({"sku": "a", "stock": 5})), row(json!({"sku": "b", "stock": 1}))])
    .await?;

let changed = repo
    .bulk_update(&row(json!({"sku": "a"})), &Values::new().set("stock", F::new("stock") - 1))
    .await?;
assert_eq!(changed, 1);

let written = repo
    .bulk_upsert(
        &[row(json!({"sku": "b", "stock": 3}))],
        &["sku"],
        &UpsertConflict::Set(Values::new().set("stock", F::new("stock") + F::excluded("stock"))),
    )
    .await?;
assert_eq!(written[0].stock, 4);
# Ok(())
# }
```

### Sync reads and search

- `resolve(ModelRef::Id(..) | ModelRef::Model(..))` returns the row: looked
  up by id, or the one passed in.
- `exists_excluding(filters, Some(id))` says whether **another** row
  matches: the unique-field check on update.
- `changes_since(since, options)` is the delta-sync pull of an
  offline-first client: rows with `updated_at > since`, oldest first,
  cursor-paginated. Store the response's `server_time` (not the newest
  `updated_at`) as the next `since`. It sits `DEFAULT_SYNC_WATERMARK_LAG`
  (5 s) behind the query start, so a row can arrive twice: apply by `id`.
  With `soft_delete`, deleted rows come as tombstones unless
  `include_deleted: false`.
- `full_text_search` uses `to_tsvector`/`websearch_to_tsquery`/`ts_rank`
  on PostgreSQL (`comprou` finds `comprar`, `"exact phrase"` and
  `-excluded`) and orders by relevance; on another database it is `search`,
  unranked. `supports_full_text()` says which.

```rust
# mod note {
#     use sea_orm::entity::prelude::*;
#     #[tempest_rust_sdk::db::model(name = "NoteModel", soft_delete)]
#     #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#     #[sea_orm(table_name = "note")]
#     pub struct Model {
#         #[sea_orm(unique)]
#         pub slug: String,
#         pub title: String,
#     }
#     #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
#     pub enum Relation {}
# }
# use sea_orm::{ConnectionTrait, DbBackend, Schema, Set};
use serde_json::json;
use tempest_rust_sdk::db::{
    AsyncDatabaseManager, BaseRepository, ChangesSinceOptions, DatabaseOptions,
    FullTextSearchOptions,
};
# #[tokio::main(flavor = "current_thread")]
# async fn main() -> Result<(), tempest_rust_sdk::AppError> {
# let manager = AsyncDatabaseManager::new("sqlite::memory:", DatabaseOptions::default());
# manager.connect().await.unwrap();
# let db = manager.connection().unwrap();
# db.execute(&Schema::new(DbBackend::Sqlite).create_table_from_entity(note::Entity)).await.unwrap();
let repo: BaseRepository<'_, note::Entity> = BaseRepository::new(&db);
let saved = repo
    .add(note::ActiveModel {
        slug: Set("cafe".to_owned()),
        title: Set("Café com leite".to_owned()),
        ..Default::default()
    })
    .await?;

let filters = json!({"slug": "cafe"}).as_object().unwrap().clone();
assert!(!repo.exists_excluding(&filters, Some(json!(saved.id.to_string()))).await?);

let first = repo.changes_since(None, ChangesSinceOptions::default()).await?;
assert_eq!(first.items.len(), 1);
let next = repo.changes_since(Some(first.server_time), ChangesSinceOptions::default()).await?;
assert!(next.items.len() <= 1);

let found = repo
    .full_text_search("café", &["title"], FullTextSearchOptions::default())
    .await?;
assert_eq!(found.len(), 1);
# Ok(())
# }
```

### Multi-tenant

In a database shared by many customers each row carries a `tenant_id`, and
one forgotten `WHERE tenant_id = ?` leaks another customer's data.
`for_tenant(tenant_id)` binds the repository to one tenant: every read gets
the filter, every insert writes the tenant (over whatever came in), an
upsert only updates this tenant's rows, and updating or deleting another
tenant's row answers 404. Moving a row to another tenant is refused with a
500. Another column: `for_tenant_field("company_id", id)`.

```rust
# mod item {
#     use sea_orm::entity::prelude::*;
#     #[tempest_rust_sdk::db::model(name = "ItemModel")]
#     #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#     #[sea_orm(table_name = "item")]
#     pub struct Model {
#         pub tenant_id: Uuid,
#         pub name: String,
#     }
#     #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
#     pub enum Relation {}
# }
# use sea_orm::{ConnectionTrait, DbBackend, Schema, Set};
use serde_json::Map;
use tempest_rust_sdk::db::{
    AsyncDatabaseManager, BaseRepository, DatabaseOptions, ListOptions, TenantScopedRepository,
};
use uuid::Uuid;
# #[tokio::main(flavor = "current_thread")]
# async fn main() -> Result<(), tempest_rust_sdk::AppError> {
# let manager = AsyncDatabaseManager::new("sqlite::memory:", DatabaseOptions::default());
# manager.connect().await.unwrap();
# let db = manager.connection().unwrap();
# db.execute(&Schema::new(DbBackend::Sqlite).create_table_from_entity(item::Entity)).await.unwrap();
let (acme, globex) = (Uuid::new_v4(), Uuid::new_v4());
let mine: TenantScopedRepository<'_, item::Entity> =
    BaseRepository::new(&db).for_tenant(acme).expect("tenant_id column");
let theirs: TenantScopedRepository<'_, item::Entity> =
    BaseRepository::new(&db).for_tenant(globex).expect("tenant_id column");

let row = mine
    .add(item::ActiveModel { tenant_id: Set(globex), name: Set("Pedido".to_owned()), ..Default::default() })
    .await?;
assert_eq!(row.tenant_id, acme);
assert!(theirs.list(&Map::new(), ListOptions::default()).await?.is_empty());
assert!(theirs.delete(row.id).await.is_err());
# Ok(())
# }
```

!!! warning "A hand-built query is not scoped"
    The filter lives in the repository methods. A query built straight on
    the connection needs the `tenant_id` in its `WHERE` on its own.

## Query diagnostics

`SlowQueryLogger` logs every statement over the threshold (500 ms by
default), in the Python format: `slow query: 612.3ms >= 500.0ms threshold |
SELECT ...`. Parameters stay out of the log unless `log_parameters: true`
(development only: they carry personal data); `explain: true` appends the
plan. Use `attach_to(&manager)` before handing out connections: only
connections taken after the `attach` are timed.

`explain_queries(&db, analyze, |db| async { ... })` runs the block and
returns the plan of each statement it ran. On PostgreSQL a `SELECT` gets
`EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON)` (real time and rows) and a write
only `EXPLAIN`, never re-executed; on SQLite, `EXPLAIN QUERY PLAN`, which
says the index used and nothing more (`ExplainDetailEnum::PlanOnly`).

```rust
# mod item {
#     use sea_orm::entity::prelude::*;
#     #[tempest_rust_sdk::db::model(name = "ItemModel")]
#     #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#     #[sea_orm(table_name = "item")]
#     pub struct Model {
#         pub name: String,
#     }
#     #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
#     pub enum Relation {}
# }
# use sea_orm::{ColumnTrait, ConnectionTrait, DbBackend, EntityTrait, QueryFilter, Schema};
use tempest_rust_sdk::db::{
    AsyncDatabaseManager, DatabaseOptions, SlowQueryLogger, SlowQueryOptions, explain_queries,
};
# #[tokio::main(flavor = "current_thread")]
# async fn main() {
let manager = AsyncDatabaseManager::new("sqlite::memory:", DatabaseOptions::default());
manager.connect().await.unwrap();
SlowQueryLogger::new(SlowQueryOptions { threshold_ms: 200.0, ..Default::default() })
    .attach_to(&manager);
let db = manager.connection().unwrap();
# db.execute(&Schema::new(DbBackend::Sqlite).create_table_from_entity(item::Entity)).await.unwrap();

let (rows, report) = explain_queries(&db, true, |db| async move {
    item::Entity::find().filter(item::Column::Name.eq("x")).all(&db).await
})
.await;
assert!(rows.unwrap().is_empty());
assert_eq!(report.plans[0].plan_text, "SCAN item");
println!("{}", report.report());
# }
```

## PostgreSQL enums

`SeaORM`'s schema sync creates an `ENUM` type once and never touches it
again: change the member list and the sync tries `CREATE TYPE` again,
which PostgreSQL refuses. `EnumSync` runs first. It reads the members from
`pg_enum`, compares them with the entities and, for each type that
differs, swaps the type: renames the old one to `<name>__old`, creates the
new one, casts each column through text (the `DEFAULT` is dropped before
and restored after) and drops the old one. It is plain DDL, so it all runs
in one transaction, and it can remove and reorder members, which
`ALTER TYPE ... ADD VALUE` cannot. A type renamed in the entities, with
the columns still on the old name, becomes `ALTER TYPE ... RENAME TO`.

The `register` of the project `tempest new` generates serves both:
`models::register(EnumSync::new()).sync(db)`, then
`models::register(db.get_schema_builder()).sync(db)`. Off PostgreSQL
`EnumSync` does nothing: `SeaORM` writes no enum to a SQLite schema.

```rust
# mod ticket {
#     use sea_orm::entity::prelude::*;
#     #[derive(Clone, Debug, PartialEq, Eq, EnumIter, DeriveActiveEnum)]
#     #[sea_orm(rs_type = "String", db_type = "Enum", enum_name = "ticket_status_enum")]
#     pub enum Status {
#         #[sea_orm(string_value = "open")]
#         Open,
#         #[sea_orm(string_value = "done")]
#         Done,
#     }
#     #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#     #[sea_orm(table_name = "ticket")]
#     pub struct Model {
#         #[sea_orm(primary_key)]
#         pub id: i32,
#         pub state: Status,
#     }
#     #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
#     pub enum Relation {}
#     impl ActiveModelBehavior for ActiveModel {}
# }
use std::collections::BTreeMap;
use tempest_rust_sdk::db::{
    EnumColumnRef, EnumSync, RegisterEntity, postgresql_replace_statements,
};

let sync = EnumSync::new().register(ticket::Entity);
assert_eq!(sync.declared()[0].name, "ticket_status_enum");
assert_eq!(sync.declared()[0].values, ["open", "done"]);

let statements = postgresql_replace_statements(
    "ticket_status_enum",
    &["open".to_owned(), "in_progress".to_owned(), "done".to_owned()],
    &[EnumColumnRef::new("ticket", "state")],
    &[],
    &BTreeMap::new(),
);
assert_eq!(statements[0], "ALTER TYPE ticket_status_enum RENAME TO ticket_status_enum__old");
assert_eq!(statements.last().unwrap(), "DROP TYPE ticket_status_enum__old");
```

!!! warning "Removed member in use"
    Removing a member some row still holds makes the cast fail. The
    whole transaction rolls back and `sync` returns the database error. To
    rename a member, apply the change with `apply_enum_change` and a
    `value_map` (`old → new`).

## Backup and restore

`DatabaseBackup` does what `tempest db backup` and `tempest db restore`
do in Python. On PostgreSQL it calls `pg_dump`, `pg_restore` or `psql`;
the format comes from the extension (`.dump` is the custom `-Fc`, `.sql`
is plain text). With `Some("container")` the tools run inside the
container through `docker exec -i`. On SQLite it copies the file.

The password goes in `PGPASSWORD`, never on the command line. The dump is
written with mode `0o600` in a `0o700` directory: it carries password
hashes and TOTP secrets. Without `output` the file goes to
`backups/<database>_<YYYYMMDD-HHMMSS>.<ext>`. `restore` cleans first by
default (`--clean --if-exists`, or recreates the `public` schema for a
`.sql`); `clean: false` applies on top.

```rust
use std::path::Path;
use tempest_rust_sdk::db::{BackupError, DatabaseBackup};

# fn main() -> Result<(), BackupError> {
let dir = std::env::temp_dir().join(format!("tempest-doc-backup-{}", std::process::id()));
std::fs::create_dir_all(&dir)?;
std::fs::write(dir.join("app.db"), b"sqlite bytes")?;
let url = format!("sqlite+aiosqlite:///{}", dir.join("app.db").display());

let backup = DatabaseBackup::new(&url, None);
let written = backup.backup(Some(&dir.join("backups/app.sqlite")), None)?;
backup.restore(&written, true)?;

let missing = DatabaseBackup::new("postgresql://app@db/shop", None)
    .restore(Path::new("nope.dump"), true)
    .unwrap_err();
assert_eq!(missing.to_string(), "backup file not found: nope.dump");
# std::fs::remove_dir_all(&dir)?;
# Ok(())
# }
```

!!! warning "Blocking call"
    `backup` and `restore` wait for the child process and the copy. In
    async code, run them inside `tokio::task::spawn_blocking`.

## Webhook inbox

A provider retries a webhook until it sees a `2xx`, and the same event can
arrive more than once. `WebhookInbox` mirrors the outbox on the receiving
side: the route records the raw event and answers `200`; a worker handles
it later, once.

1. `record` writes by `(provider, external_id)`. A repeated delivery writes
   nothing and returns `None`; answer `200` anyway.
2. `claim` moves the row from `received` to `processing` with one
   conditional `UPDATE`: two workers cannot win the same row.
3. `process` runs the handler in a transaction that also marks the row
   `processed`. An error puts it back with exponential backoff; once
   `max_attempts` is spent, it is `failed` for good.

The table comes from `#[model(..., webhook_event)]`; create the indexes of
`webhook_event_indexes` with it, they carry `UNIQUE (provider, external_id)`.

```rust
# mod event {
#     use sea_orm::entity::prelude::*;
#     #[tempest_rust_sdk::db::model(name = "WebhookEventModel", webhook_event)]
#     #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#     #[sea_orm(table_name = "webhook_events")]
#     pub struct Model {}
#     #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
#     pub enum Relation {}
# }
# use std::sync::Arc;
# use sea_orm::{ConnectionTrait, DbBackend, Schema};
use serde_json::json;
use tempest_rust_sdk::db::{
    AsyncDatabaseManager, DatabaseOptions, WebhookEventStatusEnum, WebhookHandler, WebhookInbox,
    WebhookInboxOptions, webhook_event_indexes,
};
# #[tokio::main(flavor = "current_thread")]
# async fn main() -> Result<(), tempest_rust_sdk::AppError> {
# let manager = AsyncDatabaseManager::new("sqlite::memory:", DatabaseOptions::default());
# manager.connect().await.unwrap();
# let db = manager.connection().unwrap();
# db.execute(&Schema::new(DbBackend::Sqlite).create_table_from_entity(event::Entity)).await.unwrap();
for index in webhook_event_indexes::<event::Entity>() {
    db.execute(&index).await.unwrap();
}
let inbox: WebhookInbox<event::Entity> =
    WebhookInbox::new(db.clone(), WebhookInboxOptions::default());

let first = inbox.record("stripe", "evt_1", "charge.paid", json!({"amount": 10})).await?;
let again = inbox.record("stripe", "evt_1", "charge.paid", json!({"amount": 10})).await?;
assert!(first.is_some());
assert_eq!(again, None);

let handler: WebhookHandler<event::Model> = Arc::new(|event, _transaction| {
    Box::pin(async move {
        println!("{} {}", event.event_type, event.payload);
        Ok(())
    })
});
let report = inbox.drain_once(&handler, 100).await?;
assert_eq!(report.processed, vec![first.unwrap()]);
let stored = inbox.get(first.unwrap()).await?.unwrap();
assert_eq!(stored.status, WebhookEventStatusEnum::Processed.as_str());
# Ok(())
# }
```

`drain_once` is the sweep: it puts back rows stuck in `processing` for longer
than `stale_after` (their worker died) and handles the due ones.

!!! tip "Create the table before opening the pool"
    SQLite resolves `ON CONFLICT` against the schema a connection already
    read. A pool connection opened before the `CREATE INDEX` answers `ON
    CONFLICT clause does not match`. Run the migration before starting the
    service.

## Integrity errors

`parse_integrity_error` reads a database error and says which constraint
refused the write: kind, name, table and columns. It answers `409
{"code": "EMAIL_TAKEN"}` without a regex of your own per dialect. On
PostgreSQL the server's structured fields (SQLSTATE, detail, constraint)
win over the sentence, so a translated message still classifies.

```rust
use tempest_rust_sdk::db::{IntegrityViolationEnum, parse_integrity_message};

let failure = parse_integrity_message("UNIQUE constraint failed: users.email");
assert_eq!(failure.kind, IntegrityViolationEnum::Unique);
assert_eq!(failure.table.as_deref(), Some("users"));
assert_eq!(failure.column(), Some("email"));
```

`describe_database_error` builds a log line with the constraint, table and
columns, without the server's text, which can carry the row's values.

## Different from Python

- A value that does not fit the column type (`{"price__between": ["x", 1]}`
  on an integer column) answers `422 INVALID_FILTER_VALUE`. Python sends it
  to the database, which returns no rows on SQLite and a 500 on PostgreSQL.
- `ilike` and friends lowercase the **pattern** in Rust, with Unicode, so
  the search `"CAFÉ"` finds `"café"` on SQLite too. The **column** still
  goes through SQLite's `lower()`, which only knows ASCII: a row stored as
  `"CAFÉ"` is not found by `"café"` on SQLite, here or in Python. On
  PostgreSQL both find it.

- A cursor that does not decode answers `422 VALIDATION_ERROR`
  (`"Invalid cursor"`). In Python it is a `ValueError`, which becomes a 500
  ([tempest-fastapi-sdk#946](https://github.com/mauriciobenjamin700/tempest-fastapi-sdk/issues/946)).

!!! warning "A cursor on a nullable column loses rows"
    With `order_by` on a column that accepts `NULL`, the rows holding
    `NULL` drop out of the following pages. The defect is in the keyset and
    sits in both SDKs, which generate the same SQL
    ([tempest-fastapi-sdk#947](https://github.com/mauriciobenjamin700/tempest-fastapi-sdk/issues/947)).
    Until the fix, cursor-paginate only on a `NOT NULL` column.
- `bulk_upsert` returns the rows written; Python's `returning="count"`/`"ids"` is their `len()` and `id`. Rows that set different columns become more than one `INSERT`, in the same transaction.
- There is no `dialect_insert`: SeaORM's `OnConflict` writes the dialect.
- A signal handler is always `async` and gets a `SignalInstance` (the active model on `PreSave`, the model otherwise); there is no model inheritance to spread a registration.
- `WebhookInbox::new` takes `NonZeroU32` and `Duration`: `max_attempts < 1` and `stale_after <= 0` do not compile. The handler gets the `DatabaseTransaction`; its error becomes `last_error` through `Display`, without the exception type name.
- `describe_database_error` has no `driver=`: the Rust driver type is not Python's.
- `SlowQueryLogger` times through `SeaORM`'s metric callback, per connection handle: a handle cloned before `attach` is not timed. `params=` is the values' `Debug`, not Python's `repr`. `QueryPlan.sql` is `SeaORM`'s SQL, not SQLAlchemy's.
- `DatabaseBackup` is the library only: the CLI's `tempest db` group is not ported (D45). The calls are synchronous, as in Python.
- `EnumSync` ports only the type detection and swap of `enum_migrations`; the Alembic half (rendering, `CHECK` operations, autogenerate hooks) has no counterpart, the schema comes from the schema sync. `sync` applies without a `value_map`, as `sync_enum_types` does.

## Recap

- One feature per driver; the Python URL works.
- `#[model(name = "...")]` adds the `BaseModel` columns and fills the
  defaults.
- `Filters` is the Python dictionary, with the same keys and the same
  errors; `Q` combines conditions.
- `BaseRepository` reads, paginates, searches and writes with the Python
  messages and errors; the cursor is the same byte for byte.
- `bulk_update`, `bulk_upsert` and the like write in batch with `Values` and `F`; `connect` registers signals.
- `WebhookInbox` takes each webhook once; `parse_integrity_error` says which constraint refused a write.
- `changes_since` is the delta-sync pull; `full_text_search` ranks on PostgreSQL.
- `for_tenant` binds the repository to one tenant on every read and write.
- `SlowQueryLogger` finds slow queries; `explain_queries` shows the plan.
- `DatabaseBackup` backs up and restores with the database's own tools.
- `EnumSync` updates PostgreSQL `ENUM` types before the schema sync.
