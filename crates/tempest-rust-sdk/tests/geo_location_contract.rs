//! Contract tests: where a row is in Brazil, in the database, as the Python
//! SDK has it.
//!
//! `tests/fixtures/geo_location.json` is recorded by
//! `scripts/python_geo_location_fixtures.py`: the mapper order of a model
//! with `BRLocationMixin`, `BRLocationSchema` over valid and invalid
//! inputs, `set_br_location` / `clear_br_location` / `br_municipality` on
//! one row, and `br_location_distribution` over seeded rows on SQLite.

#![cfg(all(feature = "geo", feature = "sqlite"))]

use sea_orm::{
    ActiveModelTrait, ActiveValue, ColumnTrait, Condition, ConnectionTrait, DatabaseConnection,
    DbBackend, Schema as TableSchema,
};
use serde_json::{Value, json};
use tempest_rust_sdk::db::{AsyncDatabaseManager, DatabaseOptions, TempestModel};
use tempest_rust_sdk::geo::{
    BrLocationDistributionOptions, BrLocationMixin, BrLocationSchema, ResolveMunicipalityError,
    br_location_distribution,
};
use tempest_rust_sdk::{Schema, ValidateError};
use uuid::Uuid;

const FIXTURES: &str = include_str!("fixtures/geo_location.json");

mod geo_places {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "GeoPlace", br_location)]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "geo_places")]
    pub struct Model {
        #[sea_orm(column_type = "String(StringLen::N(40))")]
        pub label: String,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

type Place = geo_places::Entity;

fn fixtures() -> Value {
    serde_json::from_str(FIXTURES).expect("fixture is valid JSON")
}

fn text(value: &Value) -> Option<String> {
    value.as_str().map(str::to_owned)
}

#[test]
fn the_mixin_columns_follow_python_mapper_order() {
    assert_eq!(json!(Place::COLUMN_ORDER), fixtures()["columns"]);
}

#[test]
fn every_schema_case_matches_pydantic() {
    for case in fixtures()["schema"].as_array().expect("schema") {
        let actual: Value = match BrLocationSchema::model_validate(&case["input"]) {
            Ok(place) => json!({"ok": place}),
            Err(ValidateError::Fields(items)) => json!({"errors": items}),
            Err(ValidateError::App(error)) => panic!("unexpected app error {error:?}"),
        };
        let expected: Value = case
            .get("ok")
            .map_or_else(|| json!({"errors": case["errors"]}), |ok| json!({"ok": ok}));
        assert_eq!(actual, expected, "{}", case["input"]);
    }
}

fn stored(value: Option<sea_orm::Value>) -> Value {
    match value {
        Some(sea_orm::Value::String(Some(text))) => Value::from(text),
        Some(sea_orm::Value::Int(Some(number))) => Value::from(number),
        _ => Value::Null,
    }
}

#[test]
fn the_mixin_writes_as_python() {
    let mut row = <geo_places::ActiveModel as Default>::default();
    for step in fixtures()["mixin"].as_array().expect("mixin") {
        let call: &Vec<Value> = step["step"].as_array().expect("step");
        if call[0] == "clear" {
            Place::clear_br_location(&mut row);
        } else {
            let outcome = Place::set_br_location(
                &mut row,
                call[1].as_str().expect("city"),
                call[2].as_str().expect("state"),
                call[3].as_f64(),
            );
            match outcome {
                Ok(found) => assert_eq!(json!(found.ibge_code), step["ibge_code"], "{call:?}"),
                Err(ResolveMunicipalityError::Unknown(error)) => {
                    assert_eq!(json!(error.to_string()), step["error"], "{call:?}");
                }
                Err(ResolveMunicipalityError::Cutoff(error)) => {
                    assert_eq!(json!(error.to_string()), step["cutoff_error"], "{call:?}");
                }
            }
        }
        let columns: Value = json!({
            "city": stored(row.city.clone().into_value()),
            "state": stored(row.state.clone().into_value()),
            "city_ibge_code": stored(row.city_ibge_code.clone().into_value()),
        });
        assert_eq!(columns, step["columns"], "{call:?}");
        let model = geo_places::Model {
            id: Uuid::nil(),
            is_active: true,
            created_at: chrono::DateTime::UNIX_EPOCH,
            updated_at: chrono::DateTime::UNIX_EPOCH,
            city: text(&columns["city"]),
            state: text(&columns["state"]),
            city_ibge_code: columns["city_ibge_code"]
                .as_i64()
                .map(|code| i32::try_from(code).expect("code")),
            label: "x".to_owned(),
        };
        let municipality: Value = Place::br_municipality(&model)
            .map_or(Value::Null, |municipality| json!(municipality.ibge_code));
        assert_eq!(municipality, step["municipality"], "{call:?}");
    }
}

async fn seeded(seed: &Value) -> DatabaseConnection {
    let manager = AsyncDatabaseManager::new("sqlite::memory:", DatabaseOptions::default());
    manager.connect().await.expect("connects");
    let db: DatabaseConnection = manager.connection().expect("connected");
    db.execute(&TableSchema::new(DbBackend::Sqlite).create_table_from_entity(Place::default()))
        .await
        .expect("table");
    for (index, row) in seed.as_array().expect("seed").iter().enumerate() {
        geo_places::ActiveModel {
            id: ActiveValue::Set(Uuid::from_u128(u128::try_from(index + 1).expect("index"))),
            label: ActiveValue::Set(text(&row["label"]).expect("label")),
            city: ActiveValue::Set(text(&row["city"])),
            state: ActiveValue::Set(text(&row["state"])),
            city_ibge_code: ActiveValue::Set(
                row["city_ibge_code"]
                    .as_i64()
                    .map(|code| i32::try_from(code).expect("code")),
            ),
            is_active: ActiveValue::Set(row["is_active"].as_bool().expect("is_active")),
            ..<geo_places::ActiveModel as Default>::default()
        }
        .insert(&db)
        .await
        .expect("seeds");
    }
    db
}

#[tokio::test]
async fn the_distribution_counts_as_python() {
    let fixture: Value = fixtures();
    let db: DatabaseConnection = seeded(&fixture["seed"]).await;
    for call in fixture["distribution"].as_array().expect("distribution") {
        let options = BrLocationDistributionOptions {
            where_: (call["active_only"] == true)
                .then(|| Condition::all().add(geo_places::Column::IsActive.eq(true))),
            city_limit: call["city_limit"]
                .as_u64()
                .map(|limit| usize::try_from(limit).expect("limit")),
        };
        let distribution = br_location_distribution::<Place, _>(&db, options)
            .await
            .expect("counts");
        assert_eq!(json!(distribution), call["expected"], "{call}");
    }
}
