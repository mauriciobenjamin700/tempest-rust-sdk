# Privacy: exporting and erasing a data subject

The LGPD (art. 18) and the GDPR (art. 15 and 17) give a data subject the
right to ask for **everything** the service holds about them and to ask that
**everything** be erased. The `privacy` module is the port of
`tempest_fastapi_sdk.privacy`, in two halves, one per place personal data
lives:

- `SubjectGraph` (feature `db`) reads from the schema the tables the
  `DELETE` of the subject's root row reaches through `ON DELETE CASCADE`,
  exports their rows without the secret columns, erases them with proof and
  lists the foreign keys that would break erasure;
- `SubjectObjectStorage` (feature `storage`) keeps every file of a subject
  under one prefix and erases the prefix in batch.

```toml
[dependencies]
tempest-rust-sdk = { version = "0.0.0", features = ["sqlite", "storage"] }
```

Python has no extra for the module: the graph comes with SQLAlchemy and the
storage with the client. In Rust, each half comes with the feature it needs.

## The schema becomes a graph

Erasure is cheap when the database does the work: every table holding the
subject's rows declares a foreign key with `ON DELETE CASCADE` toward the
root row (the user), and deleting that row removes the rest. `SubjectGraph`
reads that design back.

SQLAlchemy has a `MetaData` with every table; `SeaORM` does not. Here the
schema is a list of `TableMetadata`, one per table, read from the entity with
`TableMetadata::of::<Entity>()`: the columns (type, nullability, primary key)
and every `belongs_to` relation that emits a foreign key, with its
`on_delete`.

```rust
use sea_orm::entity::prelude::*;
use tempest_rust_sdk::privacy::{SubjectGraph, SubjectGraphOptions, TableMetadata};

mod user {
    use sea_orm::entity::prelude::*;

    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "users")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i32,
        pub email: String,
        pub password_hash: String,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    impl ActiveModelBehavior for ActiveModel {}
}

mod order {
    use sea_orm::entity::prelude::*;

    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "orders")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i32,
        pub user_id: i32,
        pub total: f64,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {
        #[sea_orm(
            belongs_to = "super::user::Entity",
            from = "Column::UserId",
            to = "super::user::Column::Id",
            on_delete = "Cascade"
        )]
        User,
    }

    impl ActiveModelBehavior for ActiveModel {}
}

# fn main() {
let graph: SubjectGraph = SubjectGraph::new(
    [TableMetadata::of::<user::Entity>(), TableMetadata::of::<order::Entity>()],
    "users",
    SubjectGraphOptions::default(),
)
.unwrap();

assert_eq!(graph.tables(), ["users", "orders"]);
assert!(graph.violations().is_empty());
assert_eq!(graph.exported_columns("users").unwrap(), ["id", "email"]);
# }
```

`tables()` is the closure: the root first, then, breadth-first, every table
that reaches the previous ones through a cascading key (ties broken by
name). A new table with a cascade up to the root joins the closure, and
therefore the export, without configuration.

!!! tip "The key that lives in the migration"
    The SDK tables (`user_token_model` and friends) declare no relation: the
    foreign key lives in the migration, so they do not depend on the
    service's user entity. For those, add the key by hand with
    `TableMetadata::of::<E>().with_foreign_key(ForeignKeyMetadata::new("user_id", "users", "id", Some(OnDeleteAction::Cascade)))`.

## What the export leaves out

A secret column is not exported. It is secret when:

- its name contains one of the `secret_markers` (default
  `DEFAULT_SECRET_MARKERS`: `hash`, `secret`, `password`, case-insensitive);
- it is marked with `TableMetadata::with_secret("column")`, Python's
  `info={"secret": True}`;
- it is listed in `SubjectGraphOptions::secret_columns` for its table;
- it is binary (`Vec<u8>`) and `exclude_binary` is on (the default): a blob
  is not data the subject reads, and in base64 it is only volume.

Values come out as Python's `_jsonable` writes them: dates and times in ISO
8601, UUIDs and decimals as text (`"19.90"`, with the column's scale), bytes
in base64, JSON as JSON.

## Export and erase

`export`, `count` and `erase` take any `ConnectionTrait`: the pool or a
transaction.

```rust
# use sea_orm::entity::prelude::*;
# use sea_orm::{ActiveValue::Set, TransactionTrait};
# use tempest_rust_sdk::privacy::{SubjectGraph, SubjectGraphOptions, SubjectValues, TableMetadata};
# use tempest_rust_sdk::testing::{TestDatabaseOptions, make_test_database};
# mod user {
#     use sea_orm::entity::prelude::*;
#     #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#     #[sea_orm(table_name = "users")]
#     pub struct Model {
#         #[sea_orm(primary_key)]
#         pub id: i32,
#         pub email: String,
#     }
#     #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
#     pub enum Relation {}
#     impl ActiveModelBehavior for ActiveModel {}
# }
# mod order {
#     use sea_orm::entity::prelude::*;
#     #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#     #[sea_orm(table_name = "orders")]
#     pub struct Model {
#         #[sea_orm(primary_key)]
#         pub id: i32,
#         pub user_id: i32,
#     }
#     #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
#     pub enum Relation {
#         #[sea_orm(belongs_to = "super::user::Entity", from = "Column::UserId", to = "super::user::Column::Id", on_delete = "Cascade")]
#         User,
#     }
#     impl ActiveModelBehavior for ActiveModel {}
# }
# fn main() {
# tokio::runtime::Runtime::new().unwrap().block_on(async {
# let database = make_test_database(&TestDatabaseOptions::default(), |schema| {
#     schema.register(user::Entity).register(order::Entity)
# })
# .await
# .unwrap();
# let connection = database.connection().unwrap();
# user::ActiveModel { id: Set(1), email: Set("ana@example.com".to_owned()) }.insert(&connection).await.unwrap();
# order::ActiveModel { id: Set(7), user_id: Set(1) }.insert(&connection).await.unwrap();
let graph: SubjectGraph = SubjectGraph::new(
    [TableMetadata::of::<user::Entity>(), TableMetadata::of::<order::Entity>()],
    "users",
    SubjectGraphOptions::default(),
)
.unwrap();

let exported = graph.export(&connection, 1, &SubjectValues::new()).await.unwrap();
assert_eq!(exported["orders"][0]["id"], 7);

let transaction = connection.begin().await.unwrap();
let proof = graph.erase(&transaction, 1, &SubjectValues::new()).await.unwrap();
assert!(proof.values().all(|count| *count == 0));
transaction.commit().await.unwrap();
# });
# }
```

`erase` deletes the root row (the database cascades the rest) and returns
`count`, which must be `0` in every table. It does **not** commit: run it in
a transaction and roll back when the proof is not clean. On SQLite, foreign
keys must be on, as the SDK's connections turn them on.

### A subject identified by value

An invite sent **to** the subject keeps their e-mail in `invites.to_email`,
while the key points at the sender. `value_matches` declares those columns,
and `SubjectValues` carries the values:

```rust
use std::collections::BTreeMap;
use tempest_rust_sdk::privacy::{SubjectGraphOptions, SubjectValues};

let options = SubjectGraphOptions {
    value_matches: BTreeMap::from([("invites.to_email".to_owned(), "email".to_owned())]),
    ..SubjectGraphOptions::default()
};
let values = SubjectValues::new().with("email", "ana@example.com");
assert!(values.get("email").is_some());
# let _ = options;
```

Pass the same `values` to `export`, `count` and `erase`: without them, a row
the subject owns only by value is not counted, and the proof says `0` with
it still stored.

## What breaks erasure

`violations()` lists, sorted, every foreign key pointing into the closure
without cascading: `NO ACTION` and `RESTRICT` make the root `DELETE` fail,
and a `SET NULL` leaves an ownerless row. A `SET NULL` is accepted only when
it is listed in `retained` with its reason (an invoice the law requires
keeping) and the column accepts `NULL`. A `retained` or `value_matches`
entry that points at nothing is reported too, so the list cannot rot. Make
it a test:

```rust
# use tempest_rust_sdk::privacy::{SubjectGraph, SubjectGraphOptions, TableMetadata, ColumnMetadata};
# use sea_orm::sea_query::ColumnType;
# let users = TableMetadata { name: "users".into(), columns: vec![ColumnMetadata { name: "id".into(), column_type: ColumnType::Integer, nullable: false, primary_key: true, secret: false }], foreign_keys: vec![] };
let graph = SubjectGraph::new([users], "users", SubjectGraphOptions::default()).unwrap();
assert_eq!(graph.violations(), Vec::<String>::new());
```

## The subject's files

`SubjectObjectStorage` keeps each object at `<prefix>/<subject>/<name>`, over
any `SubjectStorageClient` (`LocalObjectStorageClient` or, with `minio`,
`AsyncMinioClient`). The subject prefix ends in `/`: subject `1` never
matches the objects of `10`. A name with `..`, an empty segment or a leading
`/` is refused before it reaches the store.

```rust
use std::sync::Arc;
use tempest_rust_sdk::privacy::{
    SubjectObjectStorage, SubjectObjectStorageOptions, SubjectPutOptions, SubjectReadOptions,
};
use tempest_rust_sdk::storage::{LocalObjectStorageClient, LocalStorageOptions};

# tokio::runtime::Runtime::new().unwrap().block_on(async {
# let directory = std::env::temp_dir().join(format!("privacy-doc-en-{}", std::process::id()));
let client = LocalObjectStorageClient::new(
    &directory,
    "https://api.example.com",
    "secret",
    LocalStorageOptions::default(),
)
.unwrap();
let storage = SubjectObjectStorage::new(
    Arc::new(client),
    SubjectObjectStorageOptions { prefix: "users".to_owned(), ..Default::default() },
)
.unwrap();

let key = storage.put(42, "avatar.png", &b"PNG"[..], SubjectPutOptions::default()).await.unwrap();
assert_eq!(key, "users/42/avatar.png");
assert_eq!(storage.names(42).await.unwrap(), ["avatar.png"]);
let head = storage.read(42, "avatar.png", SubjectReadOptions { max_bytes: Some(2) }).await.unwrap();
assert_eq!(head, b"PN");
assert_eq!(storage.delete_all(42).await.unwrap(), 1);
assert!(storage.key(42, "../other").is_err());
# std::fs::remove_dir_all(&directory).ok();
# });
```

`presign`, `presign_put` and `presign_post` sign links to one of the
subject's objects, with the prefix fixed by the server. `delete_all` lists
the prefix and deletes in batch; when the store refuses some keys, it returns
`StorageError::SubjectErasure` with every refused key (the others are
already deleted).

## Different from Python

- On SQLite, Python reads a `DateTime(timezone=True)` column back without a
  zone and exports `"2026-01-02T03:04:05.123456"`; Rust exports
  `"2026-01-02T03:04:05.123456+00:00"`, as both do on PostgreSQL.
- A `value_matches` entry on the root table is reported by `violations()`
  and skipped by `erase`; in Python it passes silently and `erase` deletes
  **another** subject whose value matches (D11).
- `presign*` are synchronous (signing does no I/O); `put` takes bytes, not
  a file; `SECRET_INFO_KEY` becomes `ColumnMetadata::secret`.

## Recap

- `TableMetadata::of::<E>()` reads the entity; `with_foreign_key` adds the
  migration's key.
- `SubjectGraph::tables` is the cascade closure; `violations` is the CI
  guard.
- `export` comes out without secrets; `erase` deletes and returns the proof,
  without committing.
- `SubjectObjectStorage` keeps a subject's files under one prefix and erases
  them in batch.
