//! Contract tests: the audit trail and the transactional outbox write the
//! rows the Python SDK writes.
//!
//! `tests/fixtures/events.json` is recorded by
//! `scripts/python_events_fixtures.py`: audit entries built without a
//! database, then audited writes and outbox drains on SQLite with the rows
//! after every step. Here the same steps run through `SeaORM` and every
//! outcome and row must agree. The JSON columns are compared by value and,
//! for the outbox payload, by `json.dumps` text byte for byte; SQLite holds
//! `serde_json`'s compact text instead of Python's (D11).
#![cfg(feature = "sqlite")]

mod events_support;

use std::num::NonZeroU64;
use std::sync::{Arc, Mutex, PoisonError};

use chrono::{DateTime, Utc};
use events_support::{
    audit_log, create, database, instant, outbox, outbox_rows, request_audit_log, thing,
};
use sea_orm::{
    ActiveModelTrait, DatabaseConnection, EntityTrait, IntoActiveModel, Set, TryIntoModel,
};
use serde_json::{Map, Value, json};
use tempest_rust_sdk::AppError;
use tempest_rust_sdk::core::BoxError;
use tempest_rust_sdk::db::{
    AuditActionEnum, AuditEntryError, AuditEntryOptions, AuditRequestContext, BaseAuditLogModel,
    BaseOutboxModel, BaseRepository, NewEventOptions, OutboxRelay, OutboxRelayOptions,
};
use uuid::Uuid;

const FIXTURES: &str = include_str!("fixtures/events.json");

fn fixtures() -> Value {
    serde_json::from_str(FIXTURES).expect("fixture is valid JSON")
}

fn text(value: &Value) -> Option<String> {
    value.as_str().map(str::to_owned)
}

fn options(value: &Value) -> AuditEntryOptions {
    AuditEntryOptions {
        actor: text(&value["actor"]),
        context: value["context"].as_object().cloned(),
        event: text(&value["event"]),
        ip: text(&value["ip"]),
        user_agent: text(&value["user_agent"]),
        request_context: value["request_context"]
            .as_object()
            .map(|context| AuditRequestContext {
                ip: context.get("ip").and_then(text),
                user_agent: context.get("user_agent").and_then(text),
            }),
        actor_id: value["actor_id"]
            .as_str()
            .map(|id| id.parse().expect("uuid")),
        columns: value["columns"].as_object().cloned().unwrap_or_default(),
    }
}

fn action(name: &str) -> AuditActionEnum {
    match name {
        "create" => AuditActionEnum::Create,
        "update" => AuditActionEnum::Update,
        "delete" => AuditActionEnum::Delete,
        _ => AuditActionEnum::Event,
    }
}

fn plain_row(row: &audit_log::Model) -> Map<String, Value> {
    let mut changes: Value = row.changes.clone();
    if row.action == "update" {
        let mut sorted: Vec<(String, Value)> = changes
            .as_object()
            .expect("diff")
            .clone()
            .into_iter()
            .collect();
        sorted.sort_by(|left, right| left.0.cmp(&right.0));
        changes = Value::Object(sorted.into_iter().collect());
    }
    json!({
        "entity": row.entity,
        "entity_id": row.entity_id,
        "action": row.action,
        "actor": row.actor,
        "changes": changes,
        "context": row.context,
        "id": "<id>",
        "is_active": row.is_active,
        "created_at": "<ts>",
        "updated_at": "<ts>",
    })
    .as_object()
    .expect("object")
    .clone()
}

fn request_row(row: &request_audit_log::Model) -> Map<String, Value> {
    let mut map: Map<String, Value> = plain_row(&audit_log::Model {
        id: row.id,
        is_active: row.is_active,
        created_at: row.created_at,
        updated_at: row.updated_at,
        entity: row.entity.clone(),
        entity_id: row.entity_id.clone(),
        action: row.action.clone(),
        actor: row.actor.clone(),
        changes: row.changes.clone(),
        context: row.context.clone(),
    });
    map.insert("event".into(), json!(row.event));
    map.insert("ip".into(), json!(row.ip));
    map.insert("user_agent".into(), json!(row.user_agent));
    map.insert(
        "actor_id".into(),
        json!(row.actor_id.map(|id| id.to_string())),
    );
    map.insert("subject_id".into(), json!(row.subject_id));
    map
}

async fn audit_rows(connection: &DatabaseConnection) -> Value {
    let mut things: Vec<thing::Model> =
        thing::Entity::find().all(connection).await.expect("things");
    things.sort_by_key(|row| row.id);
    let mut plain: Vec<audit_log::Model> = audit_log::Entity::find()
        .all(connection)
        .await
        .expect("audit");
    plain.sort_by(|left, right| {
        (left.created_at, &left.entity_id, &left.action).cmp(&(
            right.created_at,
            &right.entity_id,
            &right.action,
        ))
    });
    let mut request: Vec<request_audit_log::Model> = request_audit_log::Entity::find()
        .all(connection)
        .await
        .expect("request audit");
    request.sort_by(|left, right| {
        (left.created_at, &left.entity_id, &left.action).cmp(&(
            right.created_at,
            &right.entity_id,
            &right.action,
        ))
    });
    json!({
        "things": things.iter().map(|row| json!({
            "id": row.id.to_string(),
            "name": row.name,
            "secret": row.secret,
            "hashed_password": row.hashed_password,
            "count": row.count,
            "is_active": row.is_active,
        })).collect::<Vec<Value>>(),
        "plain": plain.iter().map(plain_row).collect::<Vec<_>>(),
        "request": request.iter().map(request_row).collect::<Vec<_>>(),
    })
}

fn new_thing(values: &Value) -> thing::ActiveModel {
    let created: DateTime<Utc> = instant("2026-01-02T03:04:05.123456+00:00");
    thing::ActiveModel {
        id: Set(Uuid::from_u128(u128::from(
            values["id"].as_u64().expect("id"),
        ))),
        is_active: Set(true),
        created_at: Set(created),
        updated_at: Set(created),
        name: Set(text(&values["name"]).expect("name")),
        secret: Set(text(&values["secret"])),
        hashed_password: Set(text(&values["hashed_password"])),
        count: Set(i32::try_from(values["count"].as_i64().expect("count")).expect("i32")),
    }
}

fn app_error(error: &AppError) -> Value {
    json!({"status": error.status_code, "code": error.code, "message": error.message})
}

fn entry_result<A: BaseAuditLogModel>(case: &Value) -> Result<A::ActiveModel, AuditEntryError> {
    let changes: Value = case["changes"].clone();
    if case["call"] == "new_entry" {
        A::new_entry(
            case["entity"].as_str().expect("entity"),
            case["entity_id"].as_str().expect("entity_id"),
            action(case["action"].as_str().expect("action")),
            changes,
            options(&case["options"]),
        )
    } else {
        A::for_event(
            case["event"].as_str().expect("event"),
            case["entity"].as_str().expect("entity"),
            case["entity_id"].as_str().expect("entity_id"),
            changes.as_object().cloned(),
            options(&case["options"]),
        )
    }
}

#[tokio::test]
async fn audit_entries_hold_the_python_columns() {
    let (_manager, connection) = database().await;
    create(&connection, audit_log::Entity).await;
    create(&connection, request_audit_log::Entity).await;
    for case in fixture_list("entries") {
        let name: &str = case["name"].as_str().expect("name");
        let actual: Result<Map<String, Value>, AuditEntryError> = if case["table"] == "plain" {
            match entry_result::<audit_log::Entity>(&case) {
                Ok(entry) => Ok(plain_row(&entry.insert(&connection).await.expect("insert"))),
                Err(error) => Err(error),
            }
        } else {
            match entry_result::<request_audit_log::Entity>(&case) {
                Ok(entry) => Ok(request_row(
                    &entry.insert(&connection).await.expect("insert"),
                )),
                Err(error) => Err(error),
            }
        };
        match (actual, case.get("error")) {
            (Err(error), Some(expected)) => {
                assert_eq!(
                    error.to_string(),
                    expected.as_str().expect("message"),
                    "{name}"
                );
            }
            (Ok(mut row), None) => {
                for key in ["id", "is_active", "created_at", "updated_at"] {
                    row.remove(key);
                }
                assert_eq!(Value::Object(row), case["columns"], "{name}");
            }
            (actual, expected) => panic!("{name}: {actual:?} against {expected:?}"),
        }
    }
}

fn fixture_list(key: &str) -> Vec<Value> {
    fixtures()[key].as_array().expect("list").clone()
}

async fn audit_step<A>(
    connection: &DatabaseConnection,
    step: &Value,
) -> Result<(), (AppError, Option<AuditEntryError>)>
where
    A: BaseAuditLogModel,
    A::Model: IntoActiveModel<A::ActiveModel> + Send + Sync,
    A::ActiveModel: ActiveModelTrait<Entity = A> + sea_orm::ActiveModelBehavior + Send,
{
    let repo: BaseRepository<'_, thing::Entity> = BaseRepository::new(connection);
    let opts: AuditEntryOptions = options(&step["options"]);
    let find = |id: &Value| {
        thing::Entity::find_by_id(Uuid::from_u128(u128::from(id.as_u64().expect("id"))))
    };
    let result: Result<(), AppError> = match step["op"].as_str().expect("op") {
        "add_audited" => {
            let model: thing::ActiveModel = new_thing(&step["thing"]);
            let refused: Option<AuditEntryError> = model
                .clone()
                .try_into_model()
                .ok()
                .and_then(|row| A::for_create::<thing::Entity>(&row, opts.clone()).err());
            return repo
                .add_audited::<A>(model, opts)
                .await
                .map(drop)
                .map_err(|error| (error, refused));
        }
        "update_audited" => {
            let row: thing::Model = find(&step["id"])
                .one(connection)
                .await
                .expect("select")
                .expect("row");
            let before: Map<String, Value> = BaseRepository::<thing::Entity>::snapshot(&row);
            let mut active: thing::ActiveModel = row.into_active_model();
            for (key, value) in step["set"].as_object().expect("set") {
                match key.as_str() {
                    "name" => active.name = Set(text(value).expect("name")),
                    "secret" => active.secret = Set(text(value)),
                    "hashed_password" => active.hashed_password = Set(text(value)),
                    "count" => {
                        active.count =
                            Set(i32::try_from(value.as_i64().expect("count")).expect("i32"));
                    }
                    "updated_at" => active.updated_at = Set(instant(value.as_str().expect("at"))),
                    other => panic!("unknown column {other}"),
                }
            }
            repo.update_audited::<A>(active, &before, opts)
                .await
                .map(drop)
        }
        "record_event" => {
            let subject: Option<thing::Model> = match step["subject"].as_u64() {
                Some(_) => find(&step["subject"])
                    .one(connection)
                    .await
                    .expect("select"),
                None => None,
            };
            let event: &str = step["event"].as_str().expect("event");
            let changes: Option<Map<String, Value>> = step["changes"].as_object().cloned();
            let refused: Option<AuditEntryError> =
                A::for_event(event, "ThingModel", "", changes.clone(), opts.clone()).err();
            return repo
                .record_event::<A>(event, subject.as_ref(), changes, opts)
                .await
                .map(drop)
                .map_err(|error| (error, refused));
        }
        _ => {
            let row: thing::Model = find(&step["id"])
                .one(connection)
                .await
                .expect("select")
                .expect("row");
            repo.delete_audited::<A>(&row, opts).await
        }
    };
    result.map_err(|error| (error, None))
}

#[tokio::test]
async fn audited_writes_leave_the_python_rows() {
    let (_manager, connection) = database().await;
    create(&connection, thing::Entity).await;
    create(&connection, audit_log::Entity).await;
    create(&connection, request_audit_log::Entity).await;
    for (index, step) in fixture_list("audit").iter().enumerate() {
        let result = if step["table"] == "plain" {
            audit_step::<audit_log::Entity>(&connection, step).await
        } else {
            audit_step::<request_audit_log::Entity>(&connection, step).await
        };
        let outcome: Value = match result {
            Ok(()) => json!({"ok": true}),
            Err((error, Some(refused))) => {
                assert_eq!(error.status_code, 500, "step {index}");
                json!({"value_error": refused.to_string()})
            }
            Err((error, None)) => app_error(&error),
        };
        assert_eq!(outcome, step["outcome"], "step {index}: {}", step["op"]);
        assert_eq!(
            audit_rows(&connection).await,
            step["rows"],
            "rows after step {index}"
        );
    }
}

type Calls = Arc<Mutex<Vec<Value>>>;

fn publisher(
    calls: Calls,
    failing: Vec<String>,
) -> tempest_rust_sdk::db::OutboxPublish<outbox::Model> {
    Arc::new(move |event: outbox::Model| {
        calls.lock().unwrap_or_else(PoisonError::into_inner).push(
            json!({"id": event.id.to_string(), "topic": event.topic, "attempts": event.attempts}),
        );
        let fails: bool = failing.contains(&event.topic);
        Box::pin(async move {
            if fails {
                return Err::<(), BoxError>(format!("broker down for {}", event.topic).into());
            }
            Ok(())
        })
    })
}

#[tokio::test]
async fn outbox_writes_and_drains_leave_the_python_rows() {
    let (_manager, connection) = database().await;
    create(&connection, thing::Entity).await;
    create(&connection, outbox::Entity).await;
    for (index, step) in fixture_list("outbox").iter().enumerate() {
        let outcome: Value = if step["op"] == "save" {
            let spec: &Value = &step["event"];
            let mut event: outbox::ActiveModel = outbox::Entity::new_event(
                spec["topic"].as_str().expect("topic"),
                spec["payload"].clone(),
                NewEventOptions {
                    max_attempts: i32::try_from(spec["max_attempts"].as_i64().expect("max"))
                        .expect("i32"),
                },
            );
            event.id = Set(Uuid::from_u128(u128::from(
                spec["id"].as_u64().expect("id"),
            )));
            event.available_at = Set(instant(spec["available_at"].as_str().expect("at")));
            let repo: BaseRepository<'_, thing::Entity> = BaseRepository::new(&connection);
            match repo
                .save_with_outbox::<outbox::Entity>(new_thing(&step["thing"]), event)
                .await
            {
                Ok(_) => json!({"ok": true}),
                Err(error) => app_error(&error),
            }
        } else {
            let now: DateTime<Utc> = instant(step["now"].as_str().expect("now"));
            let calls: Calls = Arc::default();
            let failing: Vec<String> = step["fail"]
                .as_array()
                .expect("fail")
                .iter()
                .filter_map(text)
                .collect();
            let relay: OutboxRelay<outbox::Entity> = OutboxRelay::new(
                connection.clone(),
                publisher(Arc::clone(&calls), failing),
                OutboxRelayOptions {
                    batch_size: NonZeroU64::new(step["batch_size"].as_u64().expect("batch"))
                        .expect("non-zero"),
                    backoff_base_seconds: 2.0,
                    clock: Arc::new(move || now),
                },
            );
            let published: u64 = relay.drain_once().await.expect("drains");
            let calls: Vec<Value> = calls.lock().unwrap_or_else(PoisonError::into_inner).clone();
            json!({"published": published, "calls": calls})
        };
        assert_eq!(outcome, step["outcome"], "step {index}: {}", step["op"]);
        let rows: Vec<Value> = outbox_rows(&connection).await;
        assert_eq!(Value::Array(rows), step["rows"], "rows after step {index}");
    }
}
