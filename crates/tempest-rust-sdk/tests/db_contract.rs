//! Contract tests: filters and `Q` select the rows the Python repository
//! selects.
//!
//! `tests/fixtures/db.json` is recorded by `scripts/python_fixtures.py`: the
//! rows, and for every filter dictionary and `Q` tree the SKUs a
//! `BaseRepository.list` on SQLite returns, or the error it raises. Here the
//! same rows go into SQLite through `SeaORM`, and every case must agree.
#![cfg(feature = "sqlite")]

use sea_orm::{
    ConnectionTrait, DatabaseConnection, DbBackend, EntityTrait, QueryFilter, Schema, Set,
};
use serde_json::{Map, Value};
use tempest_rust_sdk::db::{AsyncDatabaseManager, DatabaseOptions, Filters, Q, filters_condition};
use tempest_rust_sdk::{AppError, parse_utc};

mod product {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "ProductModel")]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "product")]
    pub struct Model {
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

const FIXTURES: &str = include_str!("fixtures/db.json");

fn fixtures() -> Value {
    serde_json::from_str(FIXTURES).expect("fixture is valid JSON")
}

async fn seeded(rows: &[Value]) -> (AsyncDatabaseManager, DatabaseConnection) {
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

async fn skus(connection: &DatabaseConnection, condition: sea_orm::Condition) -> Value {
    let mut found: Vec<String> = product::Entity::find()
        .filter(condition)
        .all(connection)
        .await
        .expect("query runs")
        .into_iter()
        .map(|row| row.sku)
        .collect();
    found.sort();
    serde_json::json!({ "skus": found })
}

fn error_value(error: &AppError) -> Value {
    serde_json::json!({"error": {"code": error.code, "details": error.details}})
}

fn tree(node: &Value) -> Q {
    if let Some(leaf) = node.get("leaf") {
        return Q::new(leaf.clone());
    }
    if let Some(inner) = node.get("not") {
        return !tree(inner);
    }
    let (children, and) = node.get("and").map_or_else(
        || (node["or"].as_array().expect("or"), false),
        |children| (children.as_array().expect("and"), true),
    );
    let left: Q = tree(&children[0]);
    let right: Q = tree(&children[1]);
    if and { left & right } else { left | right }
}

fn is_deviation(case: &Map<String, Value>) -> bool {
    case.get("price__between")
        .and_then(Value::as_array)
        .is_some_and(|pair| pair.first().is_some_and(Value::is_string))
}

#[tokio::test]
async fn filters_select_the_python_rows() {
    let fixture: Value = fixtures();
    let (manager, connection) = seeded(fixture["rows"].as_array().expect("rows")).await;
    for case in fixture["filters"].as_array().expect("cases") {
        let filters: &Filters = case["filters"].as_object().expect("filters");
        let actual: Value = match filters_condition::<product::Entity>(filters) {
            Ok(condition) => skus(&connection, condition).await,
            Err(error) => error_value(&error),
        };
        if is_deviation(filters) {
            assert_eq!(
                actual["error"]["code"], "INVALID_FILTER_VALUE",
                "D11: {filters:?}"
            );
            assert_eq!(
                case["result"],
                serde_json::json!({"skus": []}),
                "Python {filters:?}"
            );
            continue;
        }
        assert_eq!(actual, case["result"], "filters {filters:?}");
    }
    manager.disconnect().await.expect("disconnects");
}

#[tokio::test]
async fn q_trees_select_the_python_rows() {
    let fixture: Value = fixtures();
    let (_manager, connection) = seeded(fixture["rows"].as_array().expect("rows")).await;
    for case in fixture["q"].as_array().expect("cases") {
        let actual: Value = match tree(&case["q"]).resolve::<product::Entity>() {
            Ok(Some(condition)) => skus(&connection, condition).await,
            Ok(None) => skus(&connection, sea_orm::Condition::all()).await,
            Err(error) => error_value(&error),
        };
        assert_eq!(actual, case["result"], "q {}", case["q"]);
    }
}

#[tokio::test]
async fn ilike_folds_the_pattern_but_not_the_sqlite_column() {
    let fixture: Value = fixtures();
    let mut rows: Vec<Value> = fixture["rows"].as_array().expect("rows").clone();
    let mut shouted: Value = rows[4].clone();
    shouted["id"] = Value::from("00000000-0000-4000-8000-000000000006");
    shouted["sku"] = Value::from("C2");
    shouted["name"] = Value::from("CAFÉ");
    rows.push(shouted);
    let (_manager, connection) = seeded(&rows).await;
    let search = |term: &str| -> Filters {
        serde_json::json!({ "name__icontains": term })
            .as_object()
            .expect("object")
            .clone()
    };
    let upper = filters_condition::<product::Entity>(&search("CAFÉ")).expect("condition");
    assert_eq!(
        skus(&connection, upper).await,
        serde_json::json!({"skus": ["C1"]}),
        "D11: Python finds nothing here (tempest-fastapi-sdk#945)",
    );
    let lower = filters_condition::<product::Entity>(&search("café")).expect("condition");
    assert_eq!(
        skus(&connection, lower).await,
        serde_json::json!({"skus": ["C1"]}),
        "SQLite lower() is ASCII-only: the row CAFÉ stays out, as in Python (#945)",
    );
}
