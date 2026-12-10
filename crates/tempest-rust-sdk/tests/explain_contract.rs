//! Contract tests: `explain_queries` reports the SQLite plans Python's
//! reports, and `SlowQueryLogger` logs the Python line.
//!
//! `tests/fixtures/explain.json` is recorded by
//! `scripts/python_explain_fixtures.py`: one statement per case inside the
//! explain block, with each plan's detail and text. The SQL text itself is
//! the ORM's and differs; the plans are compared.
#![cfg(feature = "sqlite")]

use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use sea_orm::sea_query::{Expr, Index};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, ConnectionTrait, DatabaseConnection, DbBackend, EntityTrait,
    QueryFilter, QueryOrder, Schema, Set, Statement,
};
use serde_json::{Value, json};
use tempest_rust_sdk::db::{
    AsyncDatabaseManager, DatabaseOptions, SlowQueryLogger, SlowQueryOptions, explain_queries,
};
use tracing_subscriber::layer::SubscriberExt;

const FIXTURES: &str = include_str!("fixtures/explain.json");

mod item {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "ExItem")]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "ex_items")]
    pub struct Model {
        #[sea_orm(column_type = "String(StringLen::N(20))")]
        pub sku: String,
        #[sea_orm(column_type = "String(StringLen::N(40))")]
        pub name: String,
        pub stock: i32,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

async fn database() -> (AsyncDatabaseManager, DatabaseConnection) {
    let manager =
        AsyncDatabaseManager::new("sqlite+aiosqlite:///:memory:", DatabaseOptions::default());
    manager.connect().await.expect("connects");
    let db: DatabaseConnection = manager.connection().expect("connected");
    db.execute(&Schema::new(DbBackend::Sqlite).create_table_from_entity(item::Entity))
        .await
        .expect("table");
    db.execute(
        Index::create()
            .name("ix_ex_items_sku")
            .table(item::Entity)
            .col(item::Column::Sku),
    )
    .await
    .expect("index");
    tempest_rust_sdk::db::stamp::<item::Entity, _>(
        item::ActiveModel {
            sku: Set("a1".to_owned()),
            name: Set("Alfa".to_owned()),
            stock: Set(0),
            ..Default::default()
        },
        true,
    )
    .insert(&db)
    .await
    .expect("seed");
    (manager, db)
}

async fn run(db: DatabaseConnection, case: &str) {
    match case {
        "select_by_indexed_sku" => {
            item::Entity::find()
                .filter(item::Column::Sku.eq("a1"))
                .all(&db)
                .await
                .expect("select");
        }
        "select_by_name" => {
            item::Entity::find()
                .filter(item::Column::Name.eq("Alfa"))
                .all(&db)
                .await
                .expect("select");
        }
        "select_ordered_by_sku" => {
            item::Entity::find()
                .order_by_asc(item::Column::Sku)
                .all(&db)
                .await
                .expect("select");
        }
        "update_by_sku" => {
            item::Entity::update_many()
                .filter(item::Column::Sku.eq("a1"))
                .col_expr(item::Column::Stock, Expr::value(2))
                .exec(&db)
                .await
                .expect("update");
        }
        other => panic!("unknown case {other}"),
    }
}

#[tokio::test]
async fn sqlite_plans_match_python() {
    let (_manager, db) = database().await;
    let fixtures: Value = serde_json::from_str(FIXTURES).expect("fixture is valid JSON");
    let cases = fixtures["cases"].as_object().expect("cases");
    assert_eq!(cases.len(), 4);
    for (name, expected) in cases {
        let ((), report) = explain_queries(&db, true, |db| run(db, name)).await;
        assert_eq!(json!(report.backend), fixtures["backend"]);
        let plans: Vec<Value> = report
            .plans
            .iter()
            .map(|plan| json!({"detail": plan.detail.value(), "plan_text": plan.plan_text}))
            .collect();
        assert_eq!(json!(plans), expected["plans"], "case {name}");
        assert_eq!(
            json!(report.slowest().map(|plan| plan.sql.clone())),
            expected["slowest"]
        );
        assert_eq!(
            json!(report.total_duration_ms()),
            expected["total_duration_ms"]
        );
    }
    let ((), empty) = explain_queries(&db, true, |_| async {}).await;
    assert_eq!(json!(empty.report()), fixtures["empty_report"]);
}

#[derive(Clone, Default)]
struct Lines(Arc<Mutex<Vec<String>>>);

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for Lines {
    fn on_event(
        &self,
        event: &tracing::Event<'_>,
        _context: tracing_subscriber::layer::Context<'_, S>,
    ) {
        struct Message(String);
        impl tracing::field::Visit for Message {
            fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
                if field.name() == "message" {
                    self.0 = format!("{value:?}");
                }
            }
        }
        if event.metadata().target() == "tempest_rust_sdk::db::slow_query" {
            let mut message = Message(String::new());
            event.record(&mut message);
            self.0
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(message.0);
        }
    }
}

#[tokio::test]
async fn slow_statements_are_logged_in_the_python_format() {
    let (manager, _) = database().await;
    let lines = Lines::default();
    let _guard =
        tracing::subscriber::set_default(tracing_subscriber::registry().with(lines.clone()));
    SlowQueryLogger::new(SlowQueryOptions {
        threshold_ms: 0.0,
        ..Default::default()
    })
    .attach_to(&manager);
    let db: DatabaseConnection = manager.connection().expect("connected");
    db.query_all_raw(Statement::from_string(
        DbBackend::Sqlite,
        "SELECT  1\n  AS one",
    ))
    .await
    .expect("query");
    let logged: Vec<String> = lines
        .0
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone();
    assert_eq!(logged.len(), 1, "{logged:?}");
    let line: &str = &logged[0];
    assert!(line.starts_with("slow query: "), "{line}");
    assert!(
        line.ends_with("ms >= 0.0ms threshold | SELECT 1 AS one"),
        "{line}"
    );
    SlowQueryLogger::detach(&mut manager.connection().expect("connected"));
}

#[test]
fn parameters_stay_out_unless_asked() {
    let statement = Statement::from_sql_and_values(DbBackend::Sqlite, "SELECT ?", [7.into()]);
    let quiet = SlowQueryLogger::new(SlowQueryOptions::default());
    assert_eq!(
        quiet.message(Duration::from_millis(612), &statement),
        "slow query: 612.0ms >= 500.0ms threshold | SELECT ?"
    );
    let loud = SlowQueryLogger::new(SlowQueryOptions {
        log_parameters: true,
        threshold_ms: -1.0,
        ..Default::default()
    });
    let line: String = loud.message(Duration::from_millis(1), &statement);
    assert!(
        line.starts_with("slow query: 1.0ms >= 0.0ms threshold | SELECT ? | params="),
        "{line}"
    );
}
