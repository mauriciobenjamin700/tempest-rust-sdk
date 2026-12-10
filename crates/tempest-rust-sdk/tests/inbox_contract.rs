//! Contract tests: the webhook inbox and the integrity-error parser answer
//! what the Python SDK answers.
//!
//! `tests/fixtures/inbox.json` is recorded by
//! `scripts/python_inbox_fixtures.py`: inbox steps over SQLite with the
//! table after each, the parse of captured driver messages, and real SQLite
//! violations with their description. Here the same steps run through
//! `SeaORM`.
#![cfg(feature = "sqlite")]

use std::collections::HashMap;
use std::num::NonZeroU32;
use std::sync::Arc;

use chrono::{TimeDelta, Utc};
use sea_orm::sea_query::Expr;
use sea_orm::{
    ColumnTrait, ConnectionTrait, DatabaseConnection, DbBackend, DbErr, EntityTrait, QueryFilter,
    QueryOrder, Schema, Statement,
};
use serde_json::{Value, json};
use tempest_rust_sdk::AppError;
use tempest_rust_sdk::core::BoxError;
use tempest_rust_sdk::db::{
    AsyncDatabaseManager, DatabaseOptions, InboxDrainReport, IntegrityFailure, WITHHELD_NOTICE,
    WebhookEventStatusEnum, WebhookHandler, WebhookInbox, WebhookInboxOptions,
    describe_database_error, parse_integrity_error, parse_integrity_message, webhook_event_indexes,
};
use uuid::Uuid;

const FIXTURES: &str = include_str!("fixtures/inbox.json");

mod event {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "WhEventModel", webhook_event)]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "wh_events")]
    pub struct Model {}

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

type Inbox = WebhookInbox<event::Entity>;

fn fixtures() -> Value {
    serde_json::from_str(FIXTURES).expect("fixture is valid JSON")
}

fn failure_json(failure: &IntegrityFailure) -> Value {
    json!({
        "kind": failure.kind.value(),
        "constraint": failure.constraint,
        "table": failure.table,
        "columns": failure.columns,
        "column": failure.column(),
        "message": failure.message,
    })
}

#[test]
fn captured_messages_parse_like_python() {
    let fixtures: Value = fixtures();
    let cases = fixtures["messages"].as_object().expect("messages");
    assert_eq!(cases.len(), 12);
    for (name, expected) in cases {
        let message: &str = expected["message"].as_str().expect("message");
        let failure: IntegrityFailure = parse_integrity_message(message);
        assert_eq!(failure_json(&failure), *expected, "message {name}");
    }
}

async fn database(path: &str) -> DatabaseConnection {
    let manager = AsyncDatabaseManager::new(
        &format!("sqlite+aiosqlite:///{path}"),
        DatabaseOptions::default(),
    );
    manager.connect().await.expect("connects");
    manager.connection().expect("connected")
}

fn scratch(name: &str) -> String {
    let directory = std::env::temp_dir().join(format!("tempest-inbox-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&directory).expect("scratch dir");
    directory.join(name).to_string_lossy().into_owned()
}

#[tokio::test]
async fn sqlite_violations_parse_like_python() {
    let fixtures: Value = fixtures();
    let connection: DatabaseConnection = database(&scratch("integrity.db")).await;
    let schema = [
        "CREATE TABLE it_users (id INTEGER PRIMARY KEY, email VARCHAR(60) NOT NULL UNIQUE, nickname VARCHAR(30), age INTEGER CHECK (age >= 18), score INTEGER CONSTRAINT score_positive CHECK (score > 0), UNIQUE (nickname, age))",
        "CREATE TABLE it_orders (id INTEGER PRIMARY KEY, user_id INTEGER NOT NULL REFERENCES it_users(id))",
        "INSERT INTO it_users (id, email, nickname, age, score) VALUES (1, 'a@x.com', 'ann', 30, 1)",
    ];
    for statement in schema {
        connection
            .execute_unprepared(statement)
            .await
            .expect("schema");
    }
    let cases = fixtures["sqlite"].as_object().expect("sqlite");
    assert_eq!(cases.len(), 6);
    for (name, case) in cases {
        let statement: &str = case["statement"].as_str().expect("statement");
        let error: DbErr = connection
            .execute_raw(Statement::from_string(DbBackend::Sqlite, statement))
            .await
            .expect_err("violation");
        assert_eq!(
            failure_json(&parse_integrity_error(&error)),
            case["failure"],
            "violation {name}"
        );
        let python: &str = case["describe"].as_str().expect("describe");
        let without_driver: String = python
            .split("; ")
            .filter(|part| !part.starts_with("driver="))
            .collect::<Vec<_>>()
            .join("; ");
        assert_eq!(
            describe_database_error(&error),
            without_driver,
            "describe {name}"
        );
    }
}

#[test]
fn a_non_integrity_error_describes_only_the_notice() {
    let error: DbErr = DbErr::Custom("boom".to_owned());
    assert_eq!(describe_database_error(&error), WITHHELD_NOTICE);
}

struct Run {
    db: DatabaseConnection,
    inbox: Inbox,
    ids: HashMap<String, Uuid>,
}

impl Run {
    fn keep(&mut self, external_id: &str, id: Option<Uuid>) -> Value {
        id.map_or(Value::Null, |id| {
            self.ids.insert(external_id.to_owned(), id);
            json!(external_id)
        })
    }

    fn id(&self, external_id: &str) -> Uuid {
        self.ids[external_id]
    }

    fn name(&self, id: Uuid) -> String {
        self.ids
            .iter()
            .find(|(_, value)| **value == id)
            .map(|(key, _)| key.clone())
            .expect("known id")
    }

    fn report(&self, report: &InboxDrainReport) -> Value {
        let names = |ids: &[Uuid]| -> Vec<String> { ids.iter().map(|id| self.name(*id)).collect() };
        json!({
            "processed": names(&report.processed),
            "retrying": names(&report.retrying),
            "failed": names(&report.failed),
            "skipped": names(&report.skipped),
        })
    }

    async fn age_claim(&self, external_id: &str) {
        event::Entity::update_many()
            .filter(event::Column::Id.eq(self.id(external_id)))
            .col_expr(
                event::Column::StartedAt,
                Expr::value(Utc::now() - TimeDelta::hours(1)),
            )
            .exec(&self.db)
            .await
            .expect("aged");
    }

    async fn table(&self) -> Value {
        let rows: Vec<event::Model> = event::Entity::find()
            .order_by_asc(event::Column::ExternalId)
            .all(&self.db)
            .await
            .expect("rows");
        Value::Array(
            rows.into_iter()
                .map(|row| {
                    json!([
                        row.provider,
                        row.external_id,
                        row.event_type,
                        row.payload,
                        row.status,
                        row.attempts,
                        row.max_attempts,
                        row.last_error,
                        row.started_at.is_some(),
                        row.processed_at.is_some(),
                    ])
                })
                .collect(),
        )
    }
}

fn handler(failing: Option<(&'static str, &'static str)>) -> WebhookHandler<event::Model> {
    Arc::new(move |event: event::Model, _transaction| {
        Box::pin(async move {
            match failing {
                Some((external_id, message))
                    if external_id == "*" || external_id == event.external_id =>
                {
                    Err::<(), BoxError>(format!("RuntimeError: {message}").into())
                }
                _ => Ok(()),
            }
        })
    })
}

fn status(status: Option<WebhookEventStatusEnum>) -> Value {
    status.map_or(Value::Null, |status| json!(status.as_str()))
}

async fn records(run: &mut Run, names: [&str; 2]) -> Result<Value, AppError> {
    let mut kept: Vec<Value> = Vec::new();
    for name in names {
        let id: Option<Uuid> = run
            .inbox
            .record("stripe", name, "invoice.paid", json!({"n": name}))
            .await?;
        kept.push(run.keep(name, id));
    }
    Ok(Value::Array(kept))
}

async fn step(run: &mut Run, name: &str) -> Result<Value, AppError> {
    let payload: Value = json!({"amount": 10, "tags": ["a"]});
    Ok(match name {
        "record_a" | "record_a_again" => {
            let id = run
                .inbox
                .record("stripe", "evt-a", "charge.paid", payload)
                .await?;
            run.keep("evt-a", id)
        }
        "record_empty_provider" => {
            json!(
                run.inbox
                    .record("", "evt-z", "charge.paid", payload)
                    .await?
            )
        }
        "record_b_c" => records(run, ["evt-b", "evt-c"]).await?,
        "record_d_e" => records(run, ["evt-d", "evt-e"]).await?,
        "claim_missing" => json!(
            run.inbox
                .claim(Uuid::new_v4())
                .await?
                .map(|row| row.external_id)
        ),
        "process_a_ok" | "process_a_again" => {
            status(run.inbox.process(run.id("evt-a"), &handler(None)).await?)
        }
        "process_b_fails" | "process_b_fails_again" => status(
            run.inbox
                .process(run.id("evt-b"), &handler(Some(("*", "boom"))))
                .await?,
        ),
        "fail_not_processing" => status(run.inbox.fail(run.id("evt-c"), "nope").await?),
        "claim_c" | "claim_c_again" => {
            json!(
                run.inbox
                    .claim(run.id("evt-c"))
                    .await?
                    .map(|row| row.external_id)
            )
        }
        "reclaim_c_readmitted" | "reclaim_c_failed" => {
            run.age_claim("evt-c").await;
            let report: InboxDrainReport = run.inbox.reclaim_stale().await?;
            run.report(&report)
        }
        "drain" => {
            let report: InboxDrainReport = run
                .inbox
                .drain_once(&handler(Some(("evt-e", "bad payload"))), 100)
                .await?;
            run.report(&report)
        }
        "backoff_hides_f" => {
            let slow: Inbox = Inbox::new(
                run.db.clone(),
                WebhookInboxOptions {
                    backoff_base_seconds: 60.0,
                    ..WebhookInboxOptions::default()
                },
            );
            let id = slow.record("stripe", "evt-f", "x", json!({})).await?;
            run.keep("evt-f", id);
            let outcome: Value = status(
                slow.process(run.id("evt-f"), &handler(Some(("*", "boom"))))
                    .await?,
            );
            let due: Vec<String> = slow
                .due(100)
                .await?
                .into_iter()
                .map(|id| run.name(id))
                .collect();
            json!({"outcome": outcome, "due": due})
        }
        "due_limit" => {
            for external_id in ["evt-g", "evt-h"] {
                let id = run
                    .inbox
                    .record("stripe", external_id, "x", json!({}))
                    .await?;
                run.keep(external_id, id);
            }
            let due: Vec<Uuid> = run.inbox.due(1).await?;
            Value::Array(due.into_iter().map(|id| json!(run.name(id))).collect())
        }
        other => panic!("unknown step {other}"),
    })
}

#[tokio::test]
async fn every_inbox_step_matches_python() {
    let path: String = scratch("inbox.db");
    let schema: DatabaseConnection = database(&path).await;
    schema
        .execute(&Schema::new(DbBackend::Sqlite).create_table_from_entity(event::Entity))
        .await
        .expect("table");
    for index in webhook_event_indexes::<event::Entity>() {
        schema.execute(&index).await.expect("index");
    }
    schema.close().await.expect("closed");
    let db: DatabaseConnection = database(&path).await;
    let inbox: Inbox = Inbox::new(
        db.clone(),
        WebhookInboxOptions {
            max_attempts: NonZeroU32::new(2).expect("non-zero"),
            backoff_base_seconds: 0.0,
            ..WebhookInboxOptions::default()
        },
    );
    let mut run = Run {
        db,
        inbox,
        ids: HashMap::new(),
    };
    let fixtures: Value = fixtures();
    let steps = fixtures["inbox"].as_array().expect("inbox");
    assert_eq!(steps.len(), 18);
    for expected in steps {
        let name: &str = expected["step"].as_str().expect("step");
        let outcome: Value = match step(&mut run, name).await {
            Ok(value) => json!({"ok": value}),
            Err(error) => {
                assert_eq!(error.status_code, 500, "step {name}");
                json!({"error": "ValueError"})
            }
        };
        let mut actual: Value = outcome;
        actual["step"] = json!(name);
        actual["table"] = run.table().await;
        assert_eq!(actual, *expected, "step {name}");
    }
}
