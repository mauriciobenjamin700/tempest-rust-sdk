//! Build and insert rows with shared defaults.

use std::sync::atomic::{AtomicUsize, Ordering};

use sea_orm::{
    ActiveModelBehavior, ActiveModelTrait, ConnectionTrait, DbErr, EntityTrait, IntoActiveModel,
};

/// A function of the row index that formats `template`, replacing every
/// `{n}` with `index + start`: Python's `seq`.
///
/// ```
/// use tempest_rust_sdk::testing::seq;
///
/// let email = seq("user{n}@example.com", 1);
/// assert_eq!(email(0), "user1@example.com");
/// ```
pub fn seq(template: &str, start: usize) -> impl Fn(usize) -> String + Send + Sync + 'static {
    let template: String = template.to_owned();
    move |index: usize| template.replace("{n}", &(index + start).to_string())
}

type Defaults<A> = Box<dyn Fn(usize) -> A + Send + Sync>;

/// Build and insert rows with shared defaults: Python's `ModelFactory`.
///
/// The defaults are a function of the row index, an auto-incrementing
/// counter of this factory, which is how unique columns are made. Each call
/// takes a closure that overrides fields of that row. Nothing is guessed:
/// a required column without a default fails at insert.
///
/// ```
/// use sea_orm::Set;
/// use sea_orm::entity::prelude::*;
/// use tempest_rust_sdk::testing::{ModelFactory, TestDatabaseOptions, make_test_database};
///
/// mod user {
///     use sea_orm::entity::prelude::*;
///
///     #[tempest_rust_sdk::db::model(name = "UserModel")]
///     #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
///     #[sea_orm(table_name = "user")]
///     pub struct Model {
///         #[sea_orm(unique)]
///         pub email: String,
///         pub is_admin: bool,
///     }
///
///     #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
///     pub enum Relation {}
/// }
///
/// # tokio::runtime::Runtime::new().unwrap().block_on(async {
/// let database = make_test_database(&TestDatabaseOptions::default(), |schema| {
///     schema.register(user::Entity)
/// })
/// .await
/// .expect("database");
/// let connection = database.connection().expect("connected");
/// let users = ModelFactory::new(|n| user::ActiveModel {
///     email: Set(format!("user{n}@example.com")),
///     is_admin: Set(false),
///     ..Default::default()
/// });
/// let alice: user::Model = users
///     .create(&connection, |row| row.is_admin = Set(true))
///     .await
///     .expect("alice");
/// let batch: Vec<user::Model> = users.create_many(&connection, 3, |_| {}).await.expect("batch");
/// assert!(alice.is_admin);
/// assert_eq!(batch[2].email, "user3@example.com");
/// # });
/// ```
pub struct ModelFactory<A> {
    defaults: Defaults<A>,
    index: AtomicUsize,
}

impl<A> std::fmt::Debug for ModelFactory<A> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ModelFactory")
            .field("index", &self.index.load(Ordering::Relaxed))
            .finish_non_exhaustive()
    }
}

impl<A> ModelFactory<A>
where
    A: ActiveModelTrait + ActiveModelBehavior + Send,
    <A::Entity as EntityTrait>::Model: IntoActiveModel<A>,
{
    /// A factory whose rows start from `defaults(index)`.
    pub fn new(defaults: impl Fn(usize) -> A + Send + Sync + 'static) -> Self {
        Self {
            defaults: Box::new(defaults),
            index: AtomicUsize::new(0),
        }
    }

    /// The next row, not inserted: the defaults, then `overrides`.
    pub fn build(&self, overrides: impl FnOnce(&mut A)) -> A {
        let index: usize = self.index.fetch_add(1, Ordering::Relaxed);
        let mut row: A = (self.defaults)(index);
        overrides(&mut row);
        row
    }

    /// Build a row and insert it. Inside a transaction, the row is visible
    /// to the test and rolled back with it, as Python's `flush`.
    ///
    /// # Errors
    ///
    /// The driver's error, such as a unique violation.
    pub async fn create<C: ConnectionTrait>(
        &self,
        connection: &C,
        overrides: impl FnOnce(&mut A),
    ) -> Result<<A::Entity as EntityTrait>::Model, DbErr> {
        self.build(overrides).insert(connection).await
    }

    /// Insert `count` rows, each with the same `overrides` and its own index.
    ///
    /// # Errors
    ///
    /// The driver's error on the first row that fails.
    pub async fn create_many<C: ConnectionTrait>(
        &self,
        connection: &C,
        count: usize,
        overrides: impl Fn(&mut A),
    ) -> Result<Vec<<A::Entity as EntityTrait>::Model>, DbErr> {
        let rows: Vec<A> = (0..count).map(|_| self.build(&overrides)).collect();
        let mut models: Vec<<A::Entity as EntityTrait>::Model> = Vec::with_capacity(count);
        for row in rows {
            models.push(row.insert(connection).await?);
        }
        Ok(models)
    }
}
