//! Contract tests: `EnumSync` plans and applies the enum changes Python's
//! `sync_enum_types` does, on a real PostgreSQL, and
//! `postgresql_replace_statements` emits the same DDL.
//!
//! `tests/fixtures/enum_sync.json` is recorded by
//! `scripts/python_enum_sync_fixtures.py` against the disposable PostgreSQL
//! of `scripts/with_postgres.sh`; `make test` starts the same one and sets
//! `TEMPEST_TEST_POSTGRES_URL`.
#![cfg(feature = "postgres")]

use std::collections::BTreeMap;

use sea_orm::{ConnectionTrait, Database, DatabaseConnection, DbBackend, QueryResult, Statement};
use serde_json::{Map, Value, json};
use tempest_rust_sdk::db::{
    EnumChange, EnumColumnRef, EnumSync, EnumTypeState, RegisterEntity,
    postgresql_replace_statements,
};

const FIXTURES: &str = include_str!("fixtures/enum_sync.json");

fn fixtures() -> Value {
    serde_json::from_str(FIXTURES).expect("fixture is valid JSON")
}

fn strings(value: &Value) -> Vec<String> {
    value
        .as_array()
        .expect("array")
        .iter()
        .map(|item| item.as_str().expect("string").to_owned())
        .collect()
}

fn columns(value: &Value) -> Vec<EnumColumnRef> {
    value
        .as_array()
        .expect("columns")
        .iter()
        .map(|pair| {
            EnumColumnRef::new(
                pair[0].as_str().expect("table"),
                pair[1].as_str().expect("column"),
            )
        })
        .collect()
}

fn pairs(columns: &[EnumColumnRef]) -> Value {
    json!(
        columns
            .iter()
            .map(|reference| [&reference.table, &reference.column])
            .collect::<Vec<_>>()
    )
}

fn describe(change: &EnumChange) -> Value {
    match change {
        EnumChange::Rename {
            old_name,
            new_name,
            columns,
        } => {
            json!({"op": "rename_enum_type", "old_name": old_name, "new_name": new_name, "columns": pairs(columns)})
        }
        EnumChange::Replace {
            name,
            new_values,
            old_values,
            columns,
        } => {
            json!({"op": "replace_enum", "name": name, "new_values": new_values, "old_values": old_values, "columns": pairs(columns)})
        }
    }
}

#[test]
fn replace_statements_match_python() {
    let fixtures: Value = fixtures();
    let cases = fixtures["statement_cases"].as_array().expect("cases");
    assert_eq!(cases.len(), 4);
    for (case, expected) in cases
        .iter()
        .zip(fixtures["statements"].as_array().expect("statements"))
    {
        let columns: Vec<EnumColumnRef> = columns(&case["columns"]);
        let value_map: Vec<(String, String)> = case["value_map"]
            .as_object()
            .expect("map")
            .iter()
            .map(|(old, new)| (old.clone(), new.as_str().expect("new").to_owned()))
            .collect();
        let defaults: BTreeMap<EnumColumnRef, Option<String>> = columns
            .iter()
            .map(|reference| {
                let key: String = format!("{}.{}", reference.table, reference.column);
                (
                    reference.clone(),
                    case["defaults"][key].as_str().map(str::to_owned),
                )
            })
            .collect();
        let got: Vec<String> = postgresql_replace_statements(
            case["name"].as_str().expect("name"),
            &strings(&case["new_values"]),
            &columns,
            &value_map,
            &defaults,
        );
        assert_eq!(json!(got), *expected);
    }
}

async fn query(
    db: &DatabaseConnection,
    sql: &str,
    values: Vec<sea_orm::Value>,
) -> Vec<QueryResult> {
    db.query_all_raw(Statement::from_sql_and_values(
        DbBackend::Postgres,
        sql,
        values,
    ))
    .await
    .expect("query")
}

async fn state(db: &DatabaseConnection, declared: &[EnumTypeState]) -> Value {
    let mut types: Map<String, Value> = Map::new();
    for row in query(
        db,
        "SELECT t.typname, e.enumlabel FROM pg_type t JOIN pg_enum e ON e.enumtypid = t.oid \
         ORDER BY t.typname, e.enumsortorder",
        Vec::new(),
    )
    .await
    {
        let name: String = row.try_get_by_index(0).expect("name");
        let label: String = row.try_get_by_index(1).expect("label");
        types
            .entry(name)
            .or_insert_with(|| json!([]))
            .as_array_mut()
            .expect("labels")
            .push(json!(label));
    }
    let mut found_columns: Map<String, Value> = Map::new();
    let mut values: Map<String, Value> = Map::new();
    for kind in declared {
        for reference in &kind.columns {
            let key: String = format!("{}.{}", reference.table, reference.column);
            let rows: Vec<QueryResult> = query(
                db,
                "SELECT udt_name, column_default FROM information_schema.columns \
                 WHERE table_name = $1 AND column_name = $2",
                vec![
                    reference.table.clone().into(),
                    reference.column.clone().into(),
                ],
            )
            .await;
            let Some(row) = rows.first() else {
                found_columns.insert(key, Value::Null);
                continue;
            };
            let kind_name: String = row.try_get_by_index(0).expect("type");
            let default: Option<String> = row.try_get_by_index(1).expect("default");
            found_columns.insert(key.clone(), json!({"type": kind_name, "default": default}));
            let sql: String = format!(
                "SELECT {}::text FROM {} ORDER BY id",
                tempest_rust_sdk::db::quote_identifier(&reference.column),
                tempest_rust_sdk::db::quote_identifier(&reference.table)
            );
            let cells: Vec<Option<String>> = query(db, &sql, Vec::new())
                .await
                .iter()
                .map(|row| row.try_get_by_index(0).expect("cell"))
                .collect();
            values.insert(key, json!(cells));
        }
    }
    json!({"types": types, "columns": found_columns, "values": values})
}

#[tokio::test]
async fn sync_matches_python_on_postgres() {
    let url: String = std::env::var("TEMPEST_TEST_POSTGRES_URL")
        .expect("TEMPEST_TEST_POSTGRES_URL: run through make test (scripts/with_postgres.sh)");
    let database: String = format!("trs_enum_sync_{}", std::process::id());
    let admin: DatabaseConnection = Database::connect(&url).await.expect("admin connects");
    let base: &str = url.rsplit_once('/').expect("database in URL").0;
    let fixtures: Value = fixtures();
    let scenarios = fixtures["scenarios"].as_array().expect("scenarios");
    assert_eq!(scenarios.len(), 11);
    for scenario in scenarios {
        let name: &str = scenario["name"].as_str().expect("name");
        admin
            .execute_unprepared(&format!("DROP DATABASE IF EXISTS {database}"))
            .await
            .expect("drop");
        admin
            .execute_unprepared(&format!("CREATE DATABASE {database}"))
            .await
            .expect("create");
        let db: DatabaseConnection = Database::connect(format!("{base}/{database}"))
            .await
            .expect("connects");
        for statement in scenario["setup"].as_array().expect("setup") {
            db.execute_unprepared(statement.as_str().expect("sql"))
                .await
                .expect("setup");
        }
        let mut sync: EnumSync = EnumSync::new();
        let mut declared: Vec<EnumTypeState> = Vec::new();
        for kind in scenario["declared"].as_array().expect("declared") {
            let values: Vec<String> = strings(&kind["values"]);
            let refs: Vec<EnumColumnRef> = columns(&kind["columns"]);
            for reference in &refs {
                sync = sync.declare(
                    kind["name"].as_str().expect("type"),
                    &values,
                    reference.clone(),
                );
            }
            declared.push(EnumTypeState {
                name: kind["name"].as_str().expect("type").to_owned(),
                values,
                columns: refs,
            });
        }
        assert_eq!(sync.declared(), declared.as_slice(), "scenario {name}");
        let outcome = sync.sync(&db).await;
        assert_eq!(
            json!(outcome.is_err()),
            scenario["failed"],
            "scenario {name}: {outcome:?}"
        );
        if let Ok(changes) = &outcome {
            let described: Vec<Value> = changes.iter().map(describe).collect();
            assert_eq!(json!(described), scenario["changes"], "scenario {name}");
        }
        assert_eq!(
            state(&db, &declared).await,
            scenario["state"],
            "scenario {name}"
        );
        db.close().await.expect("close");
    }
    admin
        .execute_unprepared(&format!("DROP DATABASE IF EXISTS {database}"))
        .await
        .expect("drop");
}

mod ticket {
    use sea_orm::entity::prelude::*;

    #[derive(Clone, Debug, PartialEq, Eq, EnumIter, DeriveActiveEnum)]
    #[sea_orm(rs_type = "String", db_type = "Enum", enum_name = "ticket_status_enum")]
    pub enum Status {
        #[sea_orm(string_value = "open")]
        Open,
        #[sea_orm(string_value = "in_progress")]
        InProgress,
        #[sea_orm(string_value = "done")]
        Done,
    }

    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "ticket")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i32,
        pub state: Status,
        pub previous: Option<Status>,
        pub title: String,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    impl ActiveModelBehavior for ActiveModel {}
}

#[test]
fn entities_declare_their_enum_columns() {
    let sync: EnumSync = EnumSync::new().register(ticket::Entity);
    let values: Vec<String> = ["open", "in_progress", "done"].map(str::to_owned).to_vec();
    assert_eq!(
        sync.declared(),
        [EnumTypeState {
            name: "ticket_status_enum".to_owned(),
            values,
            columns: vec![
                EnumColumnRef::new("ticket", "state"),
                EnumColumnRef::new("ticket", "previous"),
            ],
        }]
    );
}
