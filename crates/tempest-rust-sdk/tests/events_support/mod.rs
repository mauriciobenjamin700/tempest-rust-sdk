//! The tables and helpers the audit, outbox and event store contracts
//! share: the `ev_*` tables of `scripts/python_events_fixtures.py` and
//! `scripts/python_eventsourcing_fixtures.py`, a fresh SQLite database and
//! Python's `json.dumps` / `isoformat`.
#![allow(dead_code)]

use std::fmt::Write as _;

use chrono::{DateTime, Timelike, Utc};
use sea_orm::{ConnectionTrait, DatabaseConnection, DbBackend, EntityTrait, Schema};
use serde_json::Value;
use serde_json::json;
use tempest_rust_sdk::db::{AsyncDatabaseManager, DatabaseOptions};

pub mod thing {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "ThingModel", audit_redact = ["secret"])]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "ev_things")]
    pub struct Model {
        #[sea_orm(column_type = "String(StringLen::N(50))")]
        pub name: String,
        #[sea_orm(column_type = "String(StringLen::N(50))", nullable)]
        pub secret: Option<String>,
        #[sea_orm(column_type = "String(StringLen::N(100))", nullable)]
        pub hashed_password: Option<String>,
        pub count: i32,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

pub mod audit_log {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "AuditLogModel", audit_log)]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "ev_audit_log")]
    pub struct Model {}

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

pub mod request_audit_log {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "RequestAuditLogModel", audit_log, audit_request)]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "ev_request_audit_log")]
    pub struct Model {
        #[sea_orm(nullable)]
        pub actor_id: Option<Uuid>,
        #[sea_orm(column_type = "String(StringLen::N(64))", nullable)]
        pub subject_id: Option<String>,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

pub mod outbox {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "EvOutbox", outbox)]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "ev_outbox")]
    pub struct Model {}

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

pub mod events {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "EvEvent", event_log)]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "ev_events")]
    pub struct Model {}

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

pub mod streams {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "EvStream", event_stream)]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "ev_event_streams")]
    pub struct Model {}

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

pub mod snapshots {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "EvSnapshot", event_snapshot)]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "ev_event_snapshots")]
    pub struct Model {}

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

pub mod checkpoints {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "EvCheckpoint", projection_checkpoint)]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "ev_checkpoints")]
    pub struct Model {}

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

/// A fresh in-memory database.
pub async fn database() -> (AsyncDatabaseManager, DatabaseConnection) {
    let manager =
        AsyncDatabaseManager::new("sqlite+aiosqlite:///:memory:", DatabaseOptions::default());
    manager.connect().await.expect("connects");
    let connection: DatabaseConnection = manager.connection().expect("connected");
    (manager, connection)
}

/// `CREATE TABLE` for `entity`.
pub async fn create<E: EntityTrait>(connection: &DatabaseConnection, entity: E) {
    let schema = Schema::new(DbBackend::Sqlite);
    connection
        .execute(&schema.create_table_from_entity(entity))
        .await
        .expect("creates the table");
}

/// Python's `datetime.isoformat()` of a UTC instant.
pub fn iso(value: DateTime<Utc>) -> String {
    if value.nanosecond() == 0 {
        value.format("%Y-%m-%dT%H:%M:%S+00:00").to_string()
    } else {
        value.format("%Y-%m-%dT%H:%M:%S%.6f+00:00").to_string()
    }
}

/// Python's `datetime.fromisoformat` of a recorded instant.
pub fn instant(text: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(text)
        .expect("an ISO 8601 instant")
        .with_timezone(&Utc)
}

/// Python's `json.dumps(value)`: `", "` / `": "` and `ensure_ascii`.
///
/// Only what the fixtures hold: integers, short floats (`1.5`, whose
/// `repr` and `ryu` agree), strings, arrays and objects.
pub fn py_dumps(value: &Value) -> String {
    match value {
        Value::Null => "null".to_owned(),
        Value::Bool(flag) => flag.to_string(),
        Value::Number(number) => number.to_string(),
        Value::String(text) => py_string(text),
        Value::Array(items) => format!(
            "[{}]",
            items
                .iter()
                .map(py_dumps)
                .collect::<Vec<String>>()
                .join(", ")
        ),
        Value::Object(map) => format!(
            "{{{}}}",
            map.iter()
                .map(|(key, item)| format!("{}: {}", py_string(key), py_dumps(item)))
                .collect::<Vec<String>>()
                .join(", ")
        ),
    }
}

/// A JSON string with every non-ASCII code unit as `\uXXXX`.
fn py_string(text: &str) -> String {
    let mut out: String = String::from("\"");
    for character in text.chars() {
        match character {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            ' '..='~' => out.push(character),
            _ => {
                let mut units: [u16; 2] = [0; 2];
                for unit in character.encode_utf16(&mut units) {
                    write!(out, "\\u{unit:04x}").expect("writes to a String");
                }
            }
        }
    }
    out.push('"');
    out
}

/// The outbox rows as the fixture holds them; the payload text is
/// rebuilt with `json.dumps` and compared byte for byte.
pub async fn outbox_rows(connection: &DatabaseConnection) -> Vec<Value> {
    let mut rows: Vec<outbox::Model> = outbox::Entity::find()
        .all(connection)
        .await
        .expect("outbox");
    rows.sort_by_key(|row| row.id);
    rows.iter()
        .map(|row| {
            json!({
                "id": row.id.to_string(),
                "topic": row.topic,
                "payload": row.payload,
                "payload_text": py_dumps(&row.payload),
                "status": row.status,
                "attempts": row.attempts,
                "max_attempts": row.max_attempts,
                "available_at": iso(row.available_at),
                "sent_at": row.sent_at.map(iso),
                "last_error": row.last_error,
            })
        })
        .collect()
}
