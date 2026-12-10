//! Capture the query plans of everything a block of code runs: the port of
//! `tempest_fastapi_sdk.db.explain`.
//!
//! A development tool for "why is this endpoint slow?":
//!
//! - **PostgreSQL**: `EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON)` for a
//!   `SELECT` (cost, measured time, real row counts), `EXPLAIN (FORMAT
//!   JSON)` for anything else;
//! - **SQLite**: `EXPLAIN QUERY PLAN`, which index each step uses, with no
//!   cost or time ([`ExplainDetailEnum::PlanOnly`]).
//!
//! **Writes are never re-executed**: `ANALYZE` runs the statement, so only
//! a `SELECT` is analyzed.

use std::fmt;
use std::future::Future;
use std::sync::{Arc, Mutex, PoisonError};

use sea_orm::{ConnectionTrait, DatabaseBackend, DatabaseConnection, QueryResult, Statement};
use serde_json::Value as Json;

/// What a `SELECT` is explained with on PostgreSQL: `ANALYZE` executes it,
/// for measured times and real row counts; `BUFFERS` adds page counts.
pub const POSTGRESQL_ANALYZE_PREFIX: &str = "EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON)";

/// What a non-`SELECT` is explained with on PostgreSQL: planning only.
pub const POSTGRESQL_PLAN_PREFIX: &str = "EXPLAIN (FORMAT JSON)";

/// SQLite's only plan output. Never executes the statement.
pub const SQLITE_PLAN_PREFIX: &str = "EXPLAIN QUERY PLAN";

/// How much a plan knows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ExplainDetailEnum {
    /// `"measured"`: executed, with real times and rows (PostgreSQL
    /// `ANALYZE`).
    Measured,
    /// `"estimated"`: the planner's estimate, not executed.
    Estimated,
    /// `"plan_only"`: the steps, no numbers (SQLite).
    PlanOnly,
}

impl ExplainDetailEnum {
    /// The Python value.
    #[must_use]
    pub const fn value(self) -> &'static str {
        match self {
            Self::Measured => "measured",
            Self::Estimated => "estimated",
            Self::PlanOnly => "plan_only",
        }
    }
}

impl fmt::Display for ExplainDetailEnum {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.value())
    }
}

/// The plan of one statement.
#[derive(Debug, Clone, PartialEq)]
pub struct QueryPlan {
    /// The statement as the driver received it.
    pub sql: String,
    /// How much the plan knows.
    pub detail: ExplainDetailEnum,
    /// The plan as text: indented JSON on PostgreSQL, one step per line on
    /// SQLite.
    pub plan_text: String,
    /// The planner's total cost (PostgreSQL).
    pub total_cost: Option<f64>,
    /// The measured time (PostgreSQL `ANALYZE`).
    pub duration_ms: Option<f64>,
    /// Actual rows, or planned rows without `ANALYZE` (PostgreSQL).
    pub rows: Option<i64>,
    /// The plan as the database returned it.
    pub raw: Json,
}

impl QueryPlan {
    /// One line: time, cost, rows, detail and the statement cut to 120
    /// characters. Python's `summary`.
    #[must_use]
    pub fn summary(&self) -> String {
        let mut parts: Vec<String> = Vec::new();
        if let Some(duration) = self.duration_ms {
            parts.push(format!("{duration:.2}ms"));
        }
        if let Some(cost) = self.total_cost {
            parts.push(format!("cost={cost:.1}"));
        }
        if let Some(rows) = self.rows {
            parts.push(format!("rows={rows}"));
        }
        parts.push(format!("[{}]", self.detail.value()));
        let statement: String = self.sql.split_whitespace().collect::<Vec<_>>().join(" ");
        let statement: String = if statement.chars().count() > 120 {
            format!("{}...", statement.chars().take(117).collect::<String>())
        } else {
            statement
        };
        format!("{} {statement}", parts.join(" "))
    }
}

/// Every plan captured by [`explain_queries`].
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ExplainReport {
    /// One plan per explained statement, in execution order.
    pub plans: Vec<QueryPlan>,
    /// The backend: `"postgresql"` or `"sqlite"`, as SQLAlchemy names it.
    pub backend: String,
}

impl ExplainReport {
    /// How many plans.
    #[must_use]
    pub const fn len(&self) -> usize {
        self.plans.len()
    }

    /// Whether no plan was captured.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.plans.is_empty()
    }

    /// The slowest measured plan, else the costliest; `None` on SQLite.
    #[must_use]
    pub fn slowest(&self) -> Option<&QueryPlan> {
        let by = |key: fn(&QueryPlan) -> Option<f64>| {
            self.plans
                .iter()
                .filter(|plan| key(plan).is_some())
                .max_by(|left, right| {
                    key(left)
                        .unwrap_or_default()
                        .total_cmp(&key(right).unwrap_or_default())
                })
        };
        by(|plan| plan.duration_ms).or_else(|| by(|plan| plan.total_cost))
    }

    /// The summed measured time, `None` when nothing was measured.
    #[must_use]
    pub fn total_duration_ms(&self) -> Option<f64> {
        let timed: Vec<f64> = self
            .plans
            .iter()
            .filter_map(|plan| plan.duration_ms)
            .collect();
        (!timed.is_empty()).then(|| timed.iter().sum())
    }

    /// Every summary, one per line; `"no statements captured"` when empty.
    #[must_use]
    pub fn report(&self) -> String {
        if self.plans.is_empty() {
            return "no statements captured".to_owned();
        }
        self.plans
            .iter()
            .map(QueryPlan::summary)
            .collect::<Vec<_>>()
            .join("\n")
    }
}

/// SQLAlchemy's name of a backend.
const fn backend_name(backend: DatabaseBackend) -> &'static str {
    match backend {
        DatabaseBackend::Postgres => "postgresql",
        DatabaseBackend::Sqlite => "sqlite",
        _ => "mysql",
    }
}

/// Whether `sql` is a `SELECT`.
fn is_select(sql: &str) -> bool {
    sql.trim_start().to_lowercase().starts_with("select")
}

/// The `EXPLAIN` prefix and detail of a statement, `None` for a backend
/// with no plan support. Python's `_prefix_for`.
fn prefix_for(
    sql: &str,
    backend: DatabaseBackend,
    analyze: bool,
) -> Option<(&'static str, ExplainDetailEnum)> {
    match backend {
        DatabaseBackend::Sqlite => Some((SQLITE_PLAN_PREFIX, ExplainDetailEnum::PlanOnly)),
        DatabaseBackend::Postgres if analyze && is_select(sql) => {
            Some((POSTGRESQL_ANALYZE_PREFIX, ExplainDetailEnum::Measured))
        }
        DatabaseBackend::Postgres => Some((POSTGRESQL_PLAN_PREFIX, ExplainDetailEnum::Estimated)),
        _ => None,
    }
}

/// The plan of a PostgreSQL `EXPLAIN (FORMAT JSON)`.
fn postgresql_plan(sql: &str, rows: &[QueryResult], detail: ExplainDetailEnum) -> QueryPlan {
    let mut payload: Json = rows
        .first()
        .and_then(|row| row.try_get_by_index::<Json>(0).ok())
        .unwrap_or_else(|| Json::Array(Vec::new()));
    if let Json::String(text) = &payload {
        payload = serde_json::from_str(text).unwrap_or(Json::Null);
    }
    let root: &Json = &payload[0]["Plan"];
    QueryPlan {
        sql: sql.to_owned(),
        detail,
        plan_text: crate::python::dumps_indent(&payload, 2, false),
        total_cost: root["Total Cost"].as_f64(),
        duration_ms: root["Actual Total Time"].as_f64(),
        rows: root["Actual Rows"]
            .as_i64()
            .or_else(|| root["Plan Rows"].as_i64()),
        raw: payload,
    }
}

/// The plan of a SQLite `EXPLAIN QUERY PLAN`: each row's `detail`.
fn sqlite_plan(sql: &str, rows: &[QueryResult]) -> QueryPlan {
    let steps: Vec<String> = rows
        .iter()
        .filter_map(|row| row.try_get::<String>("", "detail").ok())
        .collect();
    QueryPlan {
        sql: sql.to_owned(),
        detail: ExplainDetailEnum::PlanOnly,
        plan_text: steps.join("\n"),
        total_cost: None,
        duration_ms: None,
        rows: None,
        raw: Json::from(steps),
    }
}

/// The plan of one captured statement, `None` when it cannot be
/// explained (logged and omitted, as in Python).
async fn explain_one(
    db: &DatabaseConnection,
    statement: &Statement,
    analyze: bool,
) -> Option<QueryPlan> {
    let backend: DatabaseBackend = db.get_database_backend();
    let (prefix, detail) = prefix_for(&statement.sql, backend, analyze)?;
    let explain: Statement = Statement {
        sql: format!("{prefix} {}", statement.sql),
        values: statement.values.clone(),
        db_backend: backend,
    };
    let rows: Vec<QueryResult> = match db.query_all_raw(explain).await {
        Ok(rows) => rows,
        Err(error) => {
            let shown: String = statement.sql.replace('\n', " ").chars().take(200).collect();
            tracing::warn!(%error, statement = shown, "Could not explain a captured statement; it is omitted from the report.");
            return None;
        }
    };
    Some(match backend {
        DatabaseBackend::Postgres => postgresql_plan(&statement.sql, &rows, detail),
        _ => sqlite_plan(&statement.sql, &rows),
    })
}

/// Run `body` on a copy of `db` that records every statement, then explain
/// each one on `db`: Python's `explain_queries` context manager.
///
/// `analyze: false` never executes a statement on PostgreSQL. The plans
/// run after `body` returns, so a plan reflects the data as `body` left it.
pub async fn explain_queries<T, F, Fut>(
    db: &DatabaseConnection,
    analyze: bool,
    body: F,
) -> (T, ExplainReport)
where
    F: FnOnce(DatabaseConnection) -> Fut,
    Fut: Future<Output = T>,
{
    let captured: Arc<Mutex<Vec<Statement>>> = Arc::new(Mutex::new(Vec::new()));
    let mut recording: DatabaseConnection = db.clone();
    let sink: Arc<Mutex<Vec<Statement>>> = Arc::clone(&captured);
    recording.set_metric_callback(move |info| {
        sink.lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(info.statement.clone());
    });
    let output: T = body(recording).await;
    let statements: Vec<Statement> =
        std::mem::take(&mut *captured.lock().unwrap_or_else(PoisonError::into_inner));
    let mut report: ExplainReport = ExplainReport {
        plans: Vec::with_capacity(statements.len()),
        backend: backend_name(db.get_database_backend()).to_owned(),
    };
    for statement in &statements {
        if let Some(plan) = explain_one(db, statement, analyze).await {
            report.plans.push(plan);
        }
    }
    (output, report)
}
