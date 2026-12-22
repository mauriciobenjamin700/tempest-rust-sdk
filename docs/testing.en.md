# Testing

The `testing` module (the `testing` feature, which includes `sqlite`) holds
what every service test repeats: a database with the tables created, private
to that test, and a row factory with default values. It depends on no test
framework; call it from `#[tokio::test]`.

```toml
[dev-dependencies]
tempest-rust-sdk = { version = "0.0.0", features = ["testing"] }
tokio = { version = "1", features = ["macros", "rt"] }
```

## One database per test

`make_test_database` opens the database and creates the tables you register
on SeaORM's `SchemaBuilder`, in foreign-key order. In-memory SQLite is
**private** to each call, so tests run in parallel without seeing each
other's rows, and the database goes away when the manager goes out of scope.

```rust
use sea_orm::entity::prelude::*;
use tempest_rust_sdk::testing::{TestDatabaseOptions, make_test_database};

mod product {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "ProductModel")]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "product")]
    pub struct Model {
        pub name: String,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

# tokio::runtime::Runtime::new().unwrap().block_on(async {
let database = make_test_database(&TestDatabaseOptions::default(), |schema| {
    schema.register(product::Entity)
})
.await
.expect("database");
let connection = database.connection().expect("connected");
assert_eq!(product::Entity::find().count(&connection).await.expect("count"), 0);
# });
```

`TestDatabaseOptions` changes the URL (a file, a test PostgreSQL), turns on
`echo` and turns off SQLite foreign keys (`foreign_keys: false`). A SQLite
file is never in WAL mode, as in Python.

## Row factory

`ModelFactory` takes the default values as a **function of the row index**, a
counter of the factory. That is how a unique column gets a different value
per row. Each call takes a closure that overrides fields of that row.

```rust
use sea_orm::Set;
use sea_orm::entity::prelude::*;
use tempest_rust_sdk::testing::{ModelFactory, TestDatabaseOptions, make_test_database, seq};

mod user {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "UserModel")]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "user")]
    pub struct Model {
        #[sea_orm(unique)]
        pub email: String,
        pub is_admin: bool,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

# tokio::runtime::Runtime::new().unwrap().block_on(async {
let database = make_test_database(&TestDatabaseOptions::default(), |schema| {
    schema.register(user::Entity)
})
.await
.expect("database");
let connection = database.connection().expect("connected");

let email = seq("user{n}@example.com", 0);
let users = ModelFactory::new(move |n| user::ActiveModel {
    email: Set(email(n)),
    is_admin: Set(false),
    ..Default::default()
});

let alice: user::Model = users
    .create(&connection, |row| row.is_admin = Set(true))
    .await
    .expect("alice");
let batch: Vec<user::Model> = users.create_many(&connection, 3, |_| {}).await.expect("batch");
let draft: user::ActiveModel = users.build(|_| {});

assert_eq!(alice.email, "user0@example.com");
assert_eq!(batch[2].email, "user3@example.com");
# let _ = draft;
# });
```

- `build`: the next row, not inserted.
- `create`: builds and inserts. Inside a transaction, the row goes away on
  rollback, as Python's `flush`.
- `create_many`: `count` rows, each with its own index.

The factory invents no value: a required column without a default fails at
insert.

!!! note "`seq` only replaces `{n}`"
    Python's `seq` uses `str.format`, which also reads `{{`. Here only `{n}`
    is replaced, and the rest of the text stays as it is.

## Recap

- `make_test_database` gives each test a database with the tables created.
- `ModelFactory` builds rows from per-index defaults plus per-call overrides.
- `seq("user{n}@x.com", 0)` makes the most common unique value.

To stand in for third parties (WhatsApp, e-mail, storage) and to test the
panel, go on to [Fakes and test checks](testing-fakes.md).
