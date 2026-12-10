//! Log slow SQL statements: the port of
//! `tempest_fastapi_sdk.db.slow_query.SlowQueryLogger`.
//!
//! Hooks the connection's metric callback, which `SeaORM` calls after every
//! statement with its elapsed time, and emits one `tracing` event when a
//! statement takes at least the threshold. The cheapest way to find the
//! N+1 query or the missing index behind a slow p99, without an APM agent.
//!
//! - **Parameters are never logged by default**: they often carry secrets
//!   or personal data; `log_parameters` is for development only.
//! - **Optional `EXPLAIN`**: `explain` runs `EXPLAIN <statement>` for each
//!   slow statement, on a task, and logs the line with the plan. One extra
//!   round trip per slow query.
//! - **Per connection handle**: the callback lives on the
//!   `DatabaseConnection` it is attached to and on the transactions it
//!   begins; a handle cloned before [`attach`](SlowQueryLogger::attach)
//!   is not instrumented. Attach to the manager before handing out
//!   connections.

use std::sync::Arc;
use std::time::Duration;

use sea_orm::{ConnectionTrait, DatabaseConnection, QueryResult, Statement};
use tracing::Level;

use crate::db::connection::AsyncDatabaseManager;

/// How a [`SlowQueryLogger`] reports.
#[derive(Debug, Clone)]
pub struct SlowQueryOptions {
    /// The threshold, in milliseconds: a statement at or above it is
    /// logged. Default 500. Negative counts as zero (Python's
    /// `ValueError`).
    pub threshold_ms: f64,
    /// The `tracing` level of the event. Default `WARN`.
    pub level: Level,
    /// Whether the bind parameters are logged. Default `false`.
    pub log_parameters: bool,
    /// Whether `EXPLAIN` runs for each slow statement. Default `false`.
    pub explain: bool,
}

impl Default for SlowQueryOptions {
    fn default() -> Self {
        Self {
            threshold_ms: 500.0,
            level: Level::WARN,
            log_parameters: false,
            explain: false,
        }
    }
}

/// Logs every statement slower than a threshold.
#[derive(Debug, Clone, Default)]
pub struct SlowQueryLogger {
    options: SlowQueryOptions,
}

/// `statement` on one line.
fn collapse(statement: &str) -> String {
    statement.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Emit `message` at `level`.
fn emit(level: Level, message: &str) {
    match level {
        Level::ERROR => tracing::error!(target: "tempest_rust_sdk::db::slow_query", "{message}"),
        Level::WARN => tracing::warn!(target: "tempest_rust_sdk::db::slow_query", "{message}"),
        Level::INFO => tracing::info!(target: "tempest_rust_sdk::db::slow_query", "{message}"),
        Level::DEBUG => tracing::debug!(target: "tempest_rust_sdk::db::slow_query", "{message}"),
        Level::TRACE => tracing::trace!(target: "tempest_rust_sdk::db::slow_query", "{message}"),
    }
}

/// The plan of `statement`, each row's columns joined, on one line.
async fn run_explain(db: &DatabaseConnection, statement: &Statement) -> Option<String> {
    let explain: Statement = Statement {
        sql: format!("EXPLAIN {}", statement.sql),
        values: statement.values.clone(),
        db_backend: statement.db_backend,
    };
    let rows: Vec<QueryResult> = db.query_all_raw(explain).await.ok()?;
    let lines: Vec<String> = rows
        .iter()
        .map(|row| {
            let cells: Vec<String> = row
                .column_names()
                .iter()
                .map(|name| {
                    row.try_get::<String>("", name)
                        .or_else(|_| row.try_get::<i64>("", name).map(|value| value.to_string()))
                        .unwrap_or_default()
                })
                .collect();
            format!("({})", cells.join(", "))
        })
        .collect();
    Some(collapse(&lines.join(" | ")))
}

impl SlowQueryLogger {
    /// A logger with these options.
    #[must_use]
    pub fn new(mut options: SlowQueryOptions) -> Self {
        options.threshold_ms = options.threshold_ms.max(0.0);
        Self { options }
    }

    /// The options in effect.
    #[must_use]
    pub const fn options(&self) -> &SlowQueryOptions {
        &self.options
    }

    /// The line logged for a statement of `elapsed`, without the plan.
    #[must_use]
    pub fn message(&self, elapsed: Duration, statement: &Statement) -> String {
        let elapsed_ms: f64 = elapsed.as_secs_f64() * 1000.0;
        let mut message: String = format!(
            "slow query: {elapsed_ms:.1}ms >= {:.1}ms threshold | {}",
            self.options.threshold_ms,
            collapse(&statement.sql)
        );
        if self.options.log_parameters {
            let parameters: String = statement
                .values
                .as_ref()
                .map_or_else(|| "[]".to_owned(), |values| format!("{:?}", values.0));
            message.push_str(" | params=");
            message.push_str(&parameters);
        }
        message
    }

    /// Instrument `connection`, and the transactions it begins.
    pub fn attach(&self, connection: &mut DatabaseConnection) {
        let logger: Arc<Self> = Arc::new(self.clone());
        let explainer: Option<DatabaseConnection> =
            self.options.explain.then(|| connection.clone());
        connection.set_metric_callback(move |info| {
            let elapsed_ms: f64 = info.elapsed.as_secs_f64() * 1000.0;
            if elapsed_ms < logger.options.threshold_ms {
                return;
            }
            let message: String = logger.message(info.elapsed, info.statement);
            let level: Level = logger.options.level;
            match (&explainer, tokio::runtime::Handle::try_current()) {
                (Some(db), Ok(runtime)) => {
                    let db: DatabaseConnection = db.clone();
                    let statement: Statement = info.statement.clone();
                    runtime.spawn(async move {
                        let plan: Option<String> = run_explain(&db, &statement).await;
                        match plan {
                            Some(plan) if !plan.is_empty() => {
                                emit(level, &format!("{message} | plan={plan}"));
                            }
                            _ => emit(level, &message),
                        }
                    });
                }
                _ => emit(level, &message),
            }
        });
    }

    /// Stop instrumenting `connection`.
    pub fn detach(connection: &mut DatabaseConnection) {
        connection.set_metric_callback(|_| {});
    }

    /// Instrument the manager's connection: every handle
    /// [`connection`](AsyncDatabaseManager::connection) returns from now
    /// on is instrumented. Nothing happens before `connect`.
    pub fn attach_to(&self, manager: &AsyncDatabaseManager) {
        manager.with_connection_mut(|connection| self.attach(connection));
    }
}
