//! The product table both database contract tests seed from
//! `fixtures/db.json`.
#![allow(dead_code)]

use sea_orm::{ConnectionTrait, DatabaseConnection, DbBackend, EntityTrait, Schema, Set};
use serde_json::Value;
use tempest_rust_sdk::db::{AsyncDatabaseManager, DatabaseOptions};
use tempest_rust_sdk::parse_utc;

pub mod product {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "ProductModel")]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "product")]
    pub struct Model {
        #[sea_orm(unique)]
        pub sku: String,
        pub name: String,
        pub category: Option<String>,
        pub price: Option<i64>,
        pub rating: Option<f64>,
        pub released_on: Option<Date>,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

const FIXTURES: &str = include_str!("../fixtures/db.json");

/// The recorded fixture.
pub fn fixtures() -> Value {
    serde_json::from_str(FIXTURES).expect("fixture is valid JSON")
}

/// A fresh in-memory database holding `rows`.
pub async fn seeded(rows: &[Value]) -> (AsyncDatabaseManager, DatabaseConnection) {
    let manager =
        AsyncDatabaseManager::new("sqlite+aiosqlite:///:memory:", DatabaseOptions::default());
    manager.connect().await.expect("connects");
    let connection: DatabaseConnection = manager.connection().expect("connected");
    let schema = Schema::new(DbBackend::Sqlite);
    connection
        .execute(&schema.create_table_from_entity(product::Entity))
        .await
        .expect("creates the table");
    for row in rows {
        let text = |key: &str| row[key].as_str().map(str::to_owned);
        let created_at = parse_utc(row["created_at"].as_str().expect("created_at")).expect("utc");
        let model = product::ActiveModel {
            id: Set(text("id").expect("id").parse().expect("uuid")),
            is_active: Set(row["is_active"].as_bool().expect("is_active")),
            created_at: Set(created_at),
            updated_at: Set(created_at),
            sku: Set(text("sku").expect("sku")),
            name: Set(text("name").expect("name")),
            category: Set(text("category")),
            price: Set(row["price"].as_i64()),
            rating: Set(row["rating"].as_f64()),
            released_on: Set(text("released_on").map(|day| day.parse().expect("date"))),
        };
        product::Entity::insert(model)
            .exec(&connection)
            .await
            .expect("inserts");
    }
    (manager, connection)
}
