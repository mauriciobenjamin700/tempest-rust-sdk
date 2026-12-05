//! `#[model]` adds the `BaseModel` columns and fills their defaults;
//! `AsyncDatabaseManager` opens a pool that every connection shares.
#![cfg(feature = "sqlite")]

use sea_orm::{
    ActiveModelTrait, ConnectionTrait, DbBackend, EntityTrait, PaginatorTrait, Schema, Set,
    TransactionTrait,
};
use tempest_rust_sdk::db::{AsyncDatabaseManager, DatabaseOptions, PrimaryKeyKind, TempestModel};

mod note {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "NoteModel", soft_delete)]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "note")]
    pub struct Model {
        pub body: String,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

mod counter {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "CounterModel", integer_pk)]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "counter")]
    pub struct Model {
        pub value: i64,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

async fn manager() -> AsyncDatabaseManager {
    let manager = AsyncDatabaseManager::new("sqlite::memory:", DatabaseOptions::default());
    manager.connect().await.expect("connects");
    let connection = manager.connection().expect("connected");
    let schema = Schema::new(DbBackend::Sqlite);
    for statement in [
        schema.create_table_from_entity(note::Entity),
        schema.create_table_from_entity(counter::Entity),
    ] {
        connection.execute(&statement).await.expect("creates");
    }
    manager
}

#[test]
fn the_model_declares_the_python_columns() {
    assert_eq!(<note::Entity as TempestModel>::MODEL_NAME, "NoteModel");
    assert_eq!(
        <note::Entity as TempestModel>::PRIMARY_KEY,
        PrimaryKeyKind::Uuid
    );
    assert!(matches!(
        note::Entity::deleted_at_column(),
        Some(note::Column::DeletedAt)
    ));
    assert_eq!(
        <counter::Entity as TempestModel>::PRIMARY_KEY,
        PrimaryKeyKind::Integer
    );
    assert!(counter::Entity::deleted_at_column().is_none());
}

#[tokio::test]
async fn insert_fills_the_defaults_and_update_moves_updated_at() {
    let manager = manager().await;
    let connection = manager.connection().expect("connected");
    let created = note::ActiveModel {
        body: Set("first".to_owned()),
        ..Default::default()
    }
    .insert(&connection)
    .await
    .expect("inserts");
    assert!(!created.id.is_nil());
    assert!(created.is_active);
    assert_eq!(created.created_at, created.updated_at);
    assert_eq!(created.created_at.timestamp_subsec_nanos() % 1_000, 0);
    assert_eq!(created.deleted_at, None);

    let mut changed: note::ActiveModel = created.clone().into();
    changed.body = Set("second".to_owned());
    let updated = changed.update(&connection).await.expect("updates");
    assert_eq!(updated.created_at, created.created_at);
    assert!(updated.updated_at >= created.updated_at);

    let counted = counter::ActiveModel {
        value: Set(7),
        ..Default::default()
    }
    .insert(&connection)
    .await
    .expect("inserts");
    assert_eq!(counted.id, 1);
}

#[tokio::test]
async fn an_explicit_value_wins_over_the_default() {
    let manager = manager().await;
    let connection = manager.connection().expect("connected");
    let id = uuid::Uuid::nil();
    let created = note::ActiveModel {
        id: Set(id),
        is_active: Set(false),
        body: Set("kept".to_owned()),
        ..Default::default()
    }
    .insert(&connection)
    .await
    .expect("inserts");
    assert_eq!(created.id, id);
    assert!(!created.is_active);
}

#[tokio::test]
async fn the_memory_database_is_shared_by_every_connection() {
    let manager = manager().await;
    let transaction = manager.transaction().await.expect("begins");
    note::ActiveModel {
        body: Set("inside".to_owned()),
        ..Default::default()
    }
    .insert(&transaction)
    .await
    .expect("inserts");
    transaction.commit().await.expect("commits");
    let other = manager
        .connection()
        .expect("connected")
        .begin()
        .await
        .expect("begins");
    assert_eq!(note::Entity::find().count(&other).await.expect("counts"), 1);
}

#[tokio::test]
async fn the_manager_reports_its_state_without_the_password() {
    let manager =
        AsyncDatabaseManager::new("postgresql://app:s3cr3t@db/app", DatabaseOptions::default());
    assert!(!manager.is_connected());
    assert!(manager.connection().is_err());
    assert_eq!(manager.db_url_safe(), "postgresql://app:***@db/app");
    assert!(!format!("{manager:?}").contains("s3cr3t"));

    let sqlite =
        AsyncDatabaseManager::new("sqlite+aiosqlite:///:memory:", DatabaseOptions::default());
    assert!(sqlite.is_memory_sqlite);
    assert!(sqlite.health_check().await);
    assert!(sqlite.is_connected());
    sqlite.disconnect().await.expect("disconnects");
    assert!(!sqlite.is_connected());
}
