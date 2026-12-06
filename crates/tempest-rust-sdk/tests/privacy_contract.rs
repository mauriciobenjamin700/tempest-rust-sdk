//! Contract tests: `SubjectGraph` derives the closure, exports, counts and
//! erases as Python's.
//!
//! `tests/fixtures/privacy.json` is recorded by
//! `scripts/python_privacy_fixtures.py`: the subject schema, the seed, and
//! for each graph its tables, violations, exported columns and every
//! `export` / `count` / `erase` on SQLite with the rows left after each
//! erase. The storage half is in `privacy_storage_contract.rs`.

#![cfg(feature = "testing")]

mod privacy_support;

use std::collections::{BTreeMap, BTreeSet};

use privacy_support::{dump, fixtures, schema, seeded};
use sea_orm::DatabaseConnection;
use sea_orm::sea_query::ColumnType;
use serde_json::{Value, json};
use tempest_rust_sdk::privacy::{
    ColumnMetadata, ForeignKeyMetadata, OnDeleteAction, SubjectGraph, SubjectGraphError,
    SubjectGraphOptions, SubjectValues, TableMetadata,
};

/// `"CASCADE"` / `"SET NULL"` / ... as recorded, to the Rust action.
fn action(recorded: &Value) -> Option<OnDeleteAction> {
    match recorded.as_str().map(str::to_uppercase).as_deref() {
        None => None,
        Some("CASCADE") => Some(OnDeleteAction::Cascade),
        Some("SET NULL") => Some(OnDeleteAction::SetNull),
        Some("SET DEFAULT") => Some(OnDeleteAction::SetDefault),
        Some("RESTRICT") => Some(OnDeleteAction::Restrict),
        Some("NO ACTION") => Some(OnDeleteAction::NoAction),
        Some(other) => panic!("unknown action {other}"),
    }
}

/// A recorded foreign key as the Rust metadata holds it.
fn foreign_key(recorded: &Value) -> ForeignKeyMetadata {
    let names = |key: &str| -> Vec<String> {
        recorded[key]
            .as_array()
            .expect("names")
            .iter()
            .map(|name| name.as_str().expect("name").to_owned())
            .collect()
    };
    ForeignKeyMetadata {
        columns: names("columns"),
        referred_table: recorded["referred_table"]
            .as_str()
            .expect("table")
            .to_owned(),
        referred_columns: names("referred_columns"),
        on_delete: action(&recorded["on_delete"]),
    }
}

/// A recorded table built by hand, every column an integer.
fn table_by_hand(recorded: &Value) -> TableMetadata {
    TableMetadata {
        name: recorded["name"].as_str().expect("name").to_owned(),
        columns: recorded["columns"]
            .as_array()
            .expect("columns")
            .iter()
            .map(|column| ColumnMetadata {
                name: column["name"].as_str().expect("name").to_owned(),
                column_type: ColumnType::Integer,
                nullable: column["nullable"].as_bool().expect("nullable"),
                primary_key: column["primary_key"].as_bool().expect("pk"),
                secret: column["secret"].as_bool().expect("secret"),
            })
            .collect(),
        foreign_keys: recorded["foreign_keys"]
            .as_array()
            .expect("fks")
            .iter()
            .map(foreign_key)
            .collect(),
    }
}

/// The recorded `SubjectGraph` keyword arguments as options.
fn options_of(recorded: &Value) -> SubjectGraphOptions {
    let map = |key: &str| -> BTreeMap<String, String> {
        recorded
            .get(key)
            .and_then(Value::as_object)
            .map(|entries| {
                entries
                    .iter()
                    .map(|(label, reason)| {
                        (label.clone(), reason.as_str().expect("text").to_owned())
                    })
                    .collect()
            })
            .unwrap_or_default()
    };
    let mut options: SubjectGraphOptions = SubjectGraphOptions {
        retained: map("retained"),
        value_matches: map("value_matches"),
        ..SubjectGraphOptions::default()
    };
    if let Some(secret) = recorded.get("secret_columns").and_then(Value::as_object) {
        options.secret_columns = secret
            .iter()
            .map(|(table, columns)| {
                let names: BTreeSet<String> = columns
                    .as_array()
                    .expect("columns")
                    .iter()
                    .map(|column| column.as_str().expect("column").to_owned())
                    .collect();
                (table.clone(), names)
            })
            .collect();
    }
    if let Some(markers) = recorded.get("secret_markers").and_then(Value::as_array) {
        options.secret_markers = markers
            .iter()
            .map(|marker| marker.as_str().expect("marker").to_owned())
            .collect();
    }
    if let Some(exclude) = recorded.get("exclude_binary").and_then(Value::as_bool) {
        options.exclude_binary = exclude;
    }
    options
}

/// The recorded `values=` mapping.
fn values_of(recorded: &Value) -> SubjectValues {
    recorded.as_object().expect("values").iter().fold(
        SubjectValues::new(),
        |values, (key, value)| match value {
            Value::String(text) => values.with(key, text.clone()),
            Value::Null => values.with(key, Option::<String>::None),
            other => panic!("unexpected value {other}"),
        },
    )
}

/// Python's export with the one D11 deviation applied: on SQLite Python
/// reads a `DateTime(timezone=True)` back naive, Rust keeps the offset
/// PostgreSQL gives.
fn with_utc_offsets(mut python: Value, graph: &SubjectGraph) -> Value {
    for table in graph.metadata() {
        let zoned: Vec<&str> = table
            .columns
            .iter()
            .filter(|column| column.column_type == ColumnType::TimestampWithTimeZone)
            .map(|column| column.name.as_str())
            .collect();
        let Some(rows) = python.get_mut(&table.name).and_then(Value::as_array_mut) else {
            continue;
        };
        for row in rows {
            for column in &zoned {
                if let Some(Value::String(text)) = row.get_mut(*column) {
                    text.push_str("+00:00");
                }
            }
        }
    }
    python
}

#[test]
fn table_metadata_of_reads_the_entity_as_sqlalchemy_reads_the_table() {
    let recorded: Value = fixtures();
    let from_entities: Vec<TableMetadata> = schema();
    let tables: &Vec<Value> = recorded["schema"].as_array().expect("schema");
    assert_eq!(from_entities.len(), tables.len());
    for (table, python) in from_entities.iter().zip(tables) {
        assert_eq!(table.name, python["name"], "{python}");
        let columns: Vec<Value> = table
            .columns
            .iter()
            .map(|column| {
                json!({
                    "name": column.name,
                    "nullable": column.nullable,
                    "primary_key": column.primary_key,
                    "secret": column.secret,
                })
            })
            .collect();
        let python_columns: Vec<Value> = python["columns"]
            .as_array()
            .expect("columns")
            .iter()
            .map(|column| {
                let mut column: Value = column.clone();
                column.as_object_mut().expect("column").remove("type");
                column
            })
            .collect();
        assert_eq!(columns, python_columns, "{}", table.name);
        let mut foreign_keys: Vec<ForeignKeyMetadata> = table.foreign_keys.clone();
        foreign_keys.sort_by(|left, right| left.columns.cmp(&right.columns));
        let python_keys: Vec<ForeignKeyMetadata> = python["foreign_keys"]
            .as_array()
            .expect("fks")
            .iter()
            .map(foreign_key)
            .collect();
        assert_eq!(foreign_keys, python_keys, "{}", table.name);
    }
}

#[tokio::test]
async fn graphs_export_count_and_erase_as_python() {
    let recorded: Value = fixtures();
    for case in recorded["graphs"].as_array().expect("graphs") {
        let graph: SubjectGraph =
            SubjectGraph::new(schema(), "users", options_of(&case["options"])).expect("graph");
        assert_eq!(json!(graph.tables()), case["tables"], "{}", case["name"]);
        assert_eq!(
            json!(graph.violations()),
            case["violations"],
            "{}",
            case["name"]
        );
        for table in graph.tables() {
            assert_eq!(
                json!(graph.exported_columns(&table).expect("member")),
                case["exported_columns"][&table],
                "{} {table}",
                case["name"]
            );
        }
        for scenario in case["scenarios"].as_array().expect("scenarios") {
            let connection: DatabaseConnection = seeded(&recorded["seed"]).await;
            let subject: i32 =
                i32::try_from(scenario["subject"].as_i64().expect("id")).expect("i32");
            let values: SubjectValues = values_of(&scenario["values"]);
            match scenario["op"].as_str().expect("op") {
                "export" => {
                    let exported = graph
                        .export(&connection, subject, &values)
                        .await
                        .expect("export");
                    assert_eq!(
                        json!(exported),
                        with_utc_offsets(scenario["result"].clone(), &graph),
                        "{} {scenario}",
                        case["name"]
                    );
                }
                "count" => {
                    let counts = graph
                        .count(&connection, subject, &values)
                        .await
                        .expect("count");
                    assert_eq!(json!(counts), scenario["result"], "{scenario}");
                }
                _ => {
                    let counts = graph
                        .erase(&connection, subject, &values)
                        .await
                        .expect("erase");
                    assert_eq!(json!(counts), scenario["result"], "{scenario}");
                    assert_eq!(
                        dump(&connection, &recorded["schema"]).await,
                        scenario["rows_after"],
                        "{scenario}"
                    );
                }
            }
        }
    }
}

#[test]
fn violations_match_python_plus_root_value_matches() {
    let recorded: Value = fixtures();
    let tables: Vec<TableMetadata> = recorded["violation_schema"]
        .as_array()
        .expect("schema")
        .iter()
        .map(table_by_hand)
        .collect();
    for case in recorded["violations"].as_array().expect("cases") {
        let graph: SubjectGraph =
            SubjectGraph::new(tables.clone(), "people", options_of(case)).expect("graph");
        assert_eq!(json!(graph.tables()), case["tables"], "{}", case["name"]);
        let mut expected: Vec<String> = case["violations"]
            .as_array()
            .expect("violations")
            .iter()
            .map(|line| line.as_str().expect("line").to_owned())
            .collect();
        if case["value_matches"].get("people.id").is_some() {
            expected.push(
                "people.id: listed in value_matches but 'people' is the root, matched by its primary key only"
                    .to_owned(),
            );
            expected.sort();
        }
        assert_eq!(graph.violations(), expected, "{}", case["name"]);
    }
}

/// The text inside Python's `str(KeyError(message))`, which wraps it in
/// quotes.
fn key_error_text(recorded: &Value) -> String {
    let text: &str = recorded["message"].as_str().expect("message");
    text.trim_matches('"').to_owned()
}

#[test]
fn construction_and_lookup_errors_match_python() {
    let recorded: Value = fixtures();
    let errors: &Value = &recorded["errors"];
    assert_eq!(errors["missing_root"]["error"], "KeyError");
    assert!(matches!(
        SubjectGraph::new(schema(), "nope", SubjectGraphOptions::default()),
        Err(SubjectGraphError::UnknownTable(_))
    ));
    assert_eq!(errors["composite_root"]["error"], "ValueError");
    assert_eq!(
        SubjectGraph::new(schema(), "order_lines", SubjectGraphOptions::default())
            .expect_err("composite")
            .to_string(),
        errors["composite_root"]["message"]
            .as_str()
            .expect("message")
    );
    let graph: SubjectGraph =
        SubjectGraph::new(schema(), "users", SubjectGraphOptions::default()).expect("graph");
    for (case, table) in [
        ("exported_columns_outside", "audit"),
        ("exported_columns_unknown", "ghost"),
    ] {
        let error: SubjectGraphError = graph.exported_columns(table).expect_err(case);
        assert!(matches!(error, SubjectGraphError::UnknownTable(_)));
        assert_eq!(error.to_string(), key_error_text(&errors[case]), "{case}");
    }
    let error: SubjectGraphError = graph
        .condition("tags", 1, &SubjectValues::new())
        .expect_err("outside");
    assert_eq!(
        error.to_string(),
        key_error_text(&errors["condition_outside"])
    );
}

#[test]
fn a_duplicate_table_is_refused() {
    let mut tables: Vec<TableMetadata> = schema();
    tables.push(tables[1].clone());
    assert_eq!(
        SubjectGraph::new(tables, "users", SubjectGraphOptions::default())
            .expect_err("duplicate")
            .to_string(),
        "table 'addresses' is declared twice"
    );
}

#[tokio::test]
async fn a_zoned_timestamp_keeps_its_offset_where_python_on_sqlite_drops_it() {
    let recorded: Value = fixtures();
    let python: &Value = &recorded["graphs"][0]["scenarios"][0];
    assert_eq!(python["op"], "export");
    assert_eq!(
        python["result"]["users"][0]["joined_at"],
        "2026-01-02T03:04:05.123456"
    );
    let graph: SubjectGraph =
        SubjectGraph::new(schema(), "users", SubjectGraphOptions::default()).expect("graph");
    let connection: DatabaseConnection = seeded(&recorded["seed"]).await;
    let exported = graph
        .export(&connection, 1, &SubjectValues::new())
        .await
        .expect("export");
    assert_eq!(
        exported["users"][0]["joined_at"],
        "2026-01-02T03:04:05.123456+00:00"
    );
}

#[tokio::test]
async fn a_value_match_on_the_root_never_erases_another_subject() {
    let recorded: Value = fixtures();
    let graph: SubjectGraph = SubjectGraph::new(
        schema(),
        "users",
        SubjectGraphOptions {
            value_matches: BTreeMap::from([("users.email".to_owned(), "email".to_owned())]),
            ..SubjectGraphOptions::default()
        },
    )
    .expect("graph");
    let mut expected: Vec<String> =
        SubjectGraph::new(schema(), "users", SubjectGraphOptions::default())
            .expect("plain graph")
            .violations();
    expected.push(
        "users.email: listed in value_matches but 'users' is the root, matched by its primary key only"
            .to_owned(),
    );
    expected.sort();
    assert_eq!(graph.violations(), expected);
    let connection: DatabaseConnection = seeded(&recorded["seed"]).await;
    let values: SubjectValues = SubjectValues::new().with("email", "bia@example.com");
    let proof = graph.erase(&connection, 1, &values).await.expect("erase");
    assert!(proof.values().all(|count| *count == 0));
    assert_eq!(
        dump(&connection, &recorded["schema"]).await["users"],
        json!([[2], [10]])
    );
}
