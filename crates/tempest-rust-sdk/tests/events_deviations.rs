//! Where the audit trail, the outbox and the event store differ from the
//! Python SDK on purpose (D11, D39): each test fixes the Rust behavior and
//! names the Python one.
#![cfg(feature = "sqlite")]

mod events_support;

use events_support::{create, database, outbox, py_dumps, thing};
use sea_orm::{ConnectionTrait, DbBackend, Set, Statement};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use tempest_rust_sdk::db::{BaseOutboxModel, BaseRepository, NewEventOptions, diff_snapshots};
use tempest_rust_sdk::eventsourcing::{DomainEvent, EventRegistry, EventStoreError};
use uuid::Uuid;

fn object(value: &Value) -> Map<String, Value> {
    value.as_object().expect("object").clone()
}

#[tokio::test]
async fn a_json_column_holds_compact_utf8_text() {
    let (_manager, connection) = database().await;
    create(&connection, thing::Entity).await;
    create(&connection, outbox::Entity).await;
    let payload: Value = json!({"name": "é", "n": [1, 2.5]});
    let created = chrono::Utc::now();
    let repo: BaseRepository<'_, thing::Entity> = BaseRepository::new(&connection);
    repo.save_with_outbox::<outbox::Entity>(
        thing::ActiveModel {
            id: Set(Uuid::from_u128(1)),
            is_active: Set(true),
            created_at: Set(created),
            updated_at: Set(created),
            name: Set("a".to_owned()),
            secret: Set(None),
            hashed_password: Set(None),
            count: Set(0),
        },
        outbox::Entity::new_event("t", payload.clone(), NewEventOptions::default()),
    )
    .await
    .expect("saves");
    let row = connection
        .query_one_raw(Statement::from_string(
            DbBackend::Sqlite,
            "SELECT payload FROM ev_outbox",
        ))
        .await
        .expect("selects")
        .expect("a row");
    let stored: String = row.try_get("", "payload").expect("text");
    assert_eq!(stored, r#"{"name":"é","n":[1,2.5]}"#);
    assert_eq!(
        py_dumps(&payload),
        "{\"name\": \"\\u00e9\", \"n\": [1, 2.5]}",
        "Python stores json.dumps"
    );
}

#[test]
fn the_update_diff_follows_the_before_snapshot_then_the_new_keys() {
    let before: Map<String, Value> = object(&json!({"b": 1, "a": 1, "c": 1}));
    let after: Map<String, Value> = object(&json!({"z": 2, "c": 2, "a": 2, "b": 1}));
    let keys: Vec<String> = diff_snapshots(&before, &after).keys().cloned().collect();
    assert_eq!(
        keys,
        ["a", "c", "z"],
        "Python iterates a set: the order changes with PYTHONHASHSEED"
    );
}

#[derive(Debug, Serialize, Deserialize)]
struct First {}

impl DomainEvent for First {
    const EVENT_TYPE: &'static str = "dup";
}

#[derive(Debug, Serialize, Deserialize)]
struct Second {}

impl DomainEvent for Second {
    const EVENT_TYPE: &'static str = "dup";
}

#[test]
fn a_second_type_under_one_name_reports_the_rust_type_path() {
    let error: EventStoreError = EventRegistry::new()
        .register::<First>()
        .and_then(EventRegistry::register::<Second>)
        .expect_err("refused");
    assert_eq!(
        error.to_string(),
        "event type 'dup' is already registered to events_deviations::First",
        "Python names the class: 'is already registered to First'"
    );
}
