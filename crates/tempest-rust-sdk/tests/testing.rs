//! `make_test_database` isolates each test; `ModelFactory` numbers rows.
#![cfg(feature = "testing")]

use sea_orm::{ActiveValue, EntityTrait, PaginatorTrait, Set, TransactionTrait};
use tempest_rust_sdk::db::AsyncDatabaseManager;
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

async fn database() -> AsyncDatabaseManager {
    make_test_database(&TestDatabaseOptions::default(), |schema| {
        schema.register(user::Entity)
    })
    .await
    .expect("database")
}

fn users() -> ModelFactory<user::ActiveModel> {
    let email = seq("user{n}@example.com", 0);
    ModelFactory::new(move |n| user::ActiveModel {
        email: Set(email(n)),
        is_admin: Set(false),
        ..Default::default()
    })
}

#[test]
fn seq_formats_the_index_plus_start() {
    assert_eq!(seq("u{n}", 0)(0), "u0");
    assert_eq!(seq("u{n}-{n}", 10)(2), "u12-12");
}

#[tokio::test]
async fn each_database_is_private() {
    let first: AsyncDatabaseManager = database().await;
    let second: AsyncDatabaseManager = database().await;
    let factory = users();
    factory
        .create(&first.connection().expect("first"), |_| {})
        .await
        .expect("row");
    let count = |manager: &AsyncDatabaseManager| {
        let connection = manager.connection().expect("connected");
        async move {
            user::Entity::find()
                .count(&connection)
                .await
                .expect("count")
        }
    };
    assert_eq!((count(&first).await, count(&second).await), (1, 0));
}

#[tokio::test]
async fn the_index_counts_every_row_the_factory_made() {
    let manager: AsyncDatabaseManager = database().await;
    let connection = manager.connection().expect("connected");
    let factory = users();
    let draft: user::ActiveModel = factory.build(|row| row.is_admin = Set(true));
    assert_eq!(
        draft.email,
        ActiveValue::Set("user0@example.com".to_owned())
    );
    let alice: user::Model = factory
        .create(&connection, |row| {
            row.email = Set("alice@example.com".to_owned());
        })
        .await
        .expect("alice");
    let batch: Vec<user::Model> = factory
        .create_many(&connection, 2, |row| row.is_admin = Set(true))
        .await
        .expect("batch");
    assert_eq!(alice.email, "alice@example.com");
    assert_eq!(
        batch
            .iter()
            .map(|row| row.email.as_str())
            .collect::<Vec<_>>(),
        ["user2@example.com", "user3@example.com"]
    );
    assert!(batch.iter().all(|row| row.is_admin));
}

#[tokio::test]
async fn a_row_created_in_a_transaction_rolls_back_with_it() {
    let manager: AsyncDatabaseManager = database().await;
    let connection = manager.connection().expect("connected");
    let transaction = connection.begin().await.expect("begin");
    users().create(&transaction, |_| {}).await.expect("row");
    assert_eq!(
        user::Entity::find()
            .count(&transaction)
            .await
            .expect("count"),
        1
    );
    transaction.rollback().await.expect("rollback");
    assert_eq!(
        user::Entity::find()
            .count(&connection)
            .await
            .expect("count"),
        0
    );
}

#[tokio::test]
async fn a_unique_column_without_a_sequence_fails_on_the_second_row() {
    let manager: AsyncDatabaseManager = database().await;
    let connection = manager.connection().expect("connected");
    let factory = ModelFactory::new(|_| user::ActiveModel {
        email: Set("same@example.com".to_owned()),
        is_admin: Set(false),
        ..Default::default()
    });
    factory.create(&connection, |_| {}).await.expect("first");
    assert!(factory.create(&connection, |_| {}).await.is_err());
}
