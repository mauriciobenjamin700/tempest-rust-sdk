//! A database with the schema applied, private to one test.

use sea_orm::{DatabaseConnection, DbErr, SchemaBuilder};

use crate::db::{AsyncDatabaseManager, DatabaseOptions};

/// How [`make_test_database`] opens the database.
#[derive(Debug, Clone, PartialEq)]
pub struct TestDatabaseOptions {
    /// The database URL, in either the SQLAlchemy or the `SeaORM` spelling.
    /// Defaults to SQLite in memory, private to this call.
    pub database_url: String,
    /// Log every statement.
    pub echo: bool,
    /// Enforce foreign keys on SQLite, as PostgreSQL does.
    pub foreign_keys: bool,
}

impl Default for TestDatabaseOptions {
    fn default() -> Self {
        Self {
            database_url: "sqlite+aiosqlite:///:memory:".to_owned(),
            echo: false,
            foreign_keys: true,
        }
    }
}

/// Open a database and create the tables `schema` registers: Python's
/// `make_test_database`.
///
/// Each in-memory database is private to its call, so tests run in
/// parallel without seeing each other's rows, and it disappears with the
/// last clone of the returned manager. Tables are created in foreign-key
/// order by `SeaORM`'s [`SchemaBuilder`]. A file database is never in WAL
/// mode, as in Python.
///
/// ```
/// use sea_orm::entity::prelude::*;
/// use tempest_rust_sdk::testing::{TestDatabaseOptions, make_test_database};
///
/// mod product {
///     use sea_orm::entity::prelude::*;
///
///     #[tempest_rust_sdk::db::model(name = "ProductModel")]
///     #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
///     #[sea_orm(table_name = "product")]
///     pub struct Model {
///         pub name: String,
///     }
///
///     #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
///     pub enum Relation {}
/// }
///
/// # tokio::runtime::Runtime::new().unwrap().block_on(async {
/// let database = make_test_database(&TestDatabaseOptions::default(), |schema| {
///     schema.register(product::Entity)
/// })
/// .await
/// .expect("database");
/// let connection = database.connection().expect("connected");
/// assert_eq!(product::Entity::find().count(&connection).await.expect("count"), 0);
/// # });
/// ```
///
/// # Errors
///
/// The driver's error when the database cannot be opened or a table
/// cannot be created.
pub async fn make_test_database(
    options: &TestDatabaseOptions,
    schema: impl FnOnce(SchemaBuilder) -> SchemaBuilder,
) -> Result<AsyncDatabaseManager, DbErr> {
    let manager: AsyncDatabaseManager = AsyncDatabaseManager::new(
        &options.database_url,
        DatabaseOptions {
            echo: options.echo,
            sqlite_wal: false,
            sqlite_foreign_keys: options.foreign_keys,
            ..DatabaseOptions::default()
        },
    );
    manager.connect().await?;
    let connection: DatabaseConnection = manager.connection()?;
    schema(connection.get_schema_builder())
        .apply(&connection)
        .await?;
    Ok(manager)
}
