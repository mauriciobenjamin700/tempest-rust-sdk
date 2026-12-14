//! A SQL console for the admin, with a policy in front of it: Python's
//! `tempest_fastapi_sdk.admin.sql_shell` (feature `admin-sql`, Python's
//! `[admin-sql]` extra).
//!
//! **A SQL filter in the application is defence in depth, not a security
//! boundary.** The analyser parses statements (with `sqlparser`, where
//! Python uses `sqlglot`) rather than matching strings, which stops the
//! ordinary mistakes: a `DROP` typed by someone who only meant to
//! `SELECT`, an `UPDATE` with no `WHERE`, a query against a table that
//! holds card data. It will not stop a determined operator: SQL has CTEs,
//! functions, dialect extensions and comment tricks.
//!
//! The boundary that holds is the **database user**. Point the console at
//! a connection whose role is granted only `SELECT` on the tables it may
//! read, then narrow further with [`SqlShellPolicy`], which also turns a
//! refusal into a readable message.
//!
//! The console is **off by default** (mounted only when
//! `AdminRouterOptions::sql_shell` is set) and every attempt, allowed or
//! refused, goes to the auditor.

mod analyze;
mod run;

use std::collections::BTreeSet;
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Instant;

use sea_orm::DatabaseConnection;
use serde::Serialize;

pub use analyze::{ACTION_PRAGMAS, INTROSPECTION_PRAGMAS, analyze_sql, check_policy};
pub use run::SqlCell;

/// What a console may do, one statement family per member: Python's
/// `SqlCapabilityEnum`, ordered from least to most privileged (Python's
/// `_CAPABILITY_RANK`).
///
/// A statement that contains several families (a `SELECT` whose CTE
/// deletes) takes the most privileged one, and anything the analyser
/// cannot classify is `Admin`, so a construct nobody anticipated needs
/// the most privileged capability rather than slipping through.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum SqlCapability {
    /// `SELECT`, `WITH ... SELECT`, `DESCRIBE`, the reporting `PRAGMA`s,
    /// and `EXPLAIN` / `SHOW` under `mysql` only.
    #[default]
    Read,
    /// Adds rows.
    Insert,
    /// Changes rows (`UPDATE`, `MERGE`).
    Update,
    /// Removes rows.
    Delete,
    /// `CREATE` / `ALTER` / `COMMENT`.
    Ddl,
    /// `DROP` and `TRUNCATE`: irreversible structure loss.
    Drop,
    /// `GRANT` / `REVOKE` / `SET`, transactions and anything unknown.
    Admin,
}

impl SqlCapability {
    /// Every member, least privileged first.
    pub const ALL: [Self; 7] = [
        Self::Read,
        Self::Insert,
        Self::Update,
        Self::Delete,
        Self::Ddl,
        Self::Drop,
        Self::Admin,
    ];

    /// The Python enum value.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::Insert => "insert",
            Self::Update => "update",
            Self::Delete => "delete",
            Self::Ddl => "ddl",
            Self::Drop => "drop",
            Self::Admin => "admin",
        }
    }

    /// Whether the family changes data or structure: Python's `MUTATING`.
    #[must_use]
    pub const fn is_mutating(self) -> bool {
        !matches!(self, Self::Read)
    }
}

impl fmt::Display for SqlCapability {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// The dialect statements are parsed in: the `dialect=` string Python
/// hands to `sqlglot`, closed to the ones the port knows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SqlDialect {
    /// `"sqlite"`.
    Sqlite,
    /// `"postgres"`.
    Postgres,
    /// `"mysql"`.
    Mysql,
}

/// The console refused or could not run a statement: Python's
/// `SqlShellError`, with its `SqlShellDenied` subclass as a variant.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SqlShellError {
    /// The policy refused the statement (`SqlShellDenied`): "you may not
    /// do that", rendered apart from "your SQL is wrong".
    Denied(String),
    /// Blank input, SQL that does not parse, or a database error.
    Failed(String),
}

impl fmt::Display for SqlShellError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Denied(message) | Self::Failed(message) => formatter.write_str(message),
        }
    }
}

impl std::error::Error for SqlShellError {}

/// One analysed statement: Python's `SqlStatement`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SqlStatement {
    /// The statement as it will be executed: the parsed tree written
    /// back, as Python executes `expression.sql()`.
    pub sql: String,
    /// What running it would do.
    pub capability: SqlCapability,
    /// Tables it touches, lowercased, without schema, CTE names left out.
    pub tables: Vec<String>,
    /// Whether the deciding statement carries a `WHERE`.
    pub has_where: bool,
    /// Whether to expect a result set.
    pub returns_rows: bool,
}

/// What the console is allowed to do: Python's `SqlShellPolicy`.
///
/// The default is the safest useful thing: read-only, every table, a
/// thousand rows, one statement, `WHERE` required, a 10 s timeout.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SqlShellPolicy {
    /// Statement families allowed.
    pub capabilities: BTreeSet<SqlCapability>,
    /// When non-empty, the only touchable tables (compared lowercased).
    pub allowed_tables: BTreeSet<String>,
    /// Never touchable; deny wins over allow.
    pub denied_tables: BTreeSet<String>,
    /// Rows fetched from a result set before truncating; at least 1.
    pub max_rows: usize,
    /// Statements one submission may carry; at least 1. Multi-statement
    /// input is how an allowed `SELECT` smuggles a `DROP` past a reader.
    pub max_statements: usize,
    /// Refuse `UPDATE` / `DELETE` without a `WHERE`.
    pub require_where: bool,
    /// Server-side statement timeout where the dialect supports it
    /// (`PostgreSQL`); `None` leaves the database default. At least 1.
    pub statement_timeout_ms: Option<u64>,
}

impl Default for SqlShellPolicy {
    fn default() -> Self {
        Self {
            capabilities: BTreeSet::from([SqlCapability::Read]),
            allowed_tables: BTreeSet::new(),
            denied_tables: BTreeSet::new(),
            max_rows: 1000,
            max_statements: 1,
            require_where: true,
            statement_timeout_ms: Some(10_000),
        }
    }
}

impl SqlShellPolicy {
    /// Whether the policy permits nothing that mutates, which makes the
    /// service roll the transaction back.
    #[must_use]
    pub fn read_only(&self) -> bool {
        !self
            .capabilities
            .iter()
            .any(|capability| capability.is_mutating())
    }

    /// Whether `table` may be touched; deny is checked first.
    #[must_use]
    pub fn table_allowed(&self, table: &str) -> bool {
        let name: String = table.to_lowercase();
        if self
            .denied_tables
            .iter()
            .any(|item| item.to_lowercase() == name)
        {
            return false;
        }
        self.allowed_tables.is_empty()
            || self
                .allowed_tables
                .iter()
                .any(|item| item.to_lowercase() == name)
    }

    /// The bounds Pydantic enforces on Python's fields (`gt=0`).
    ///
    /// # Errors
    ///
    /// The name of the first field that is zero.
    pub fn validate(&self) -> Result<(), String> {
        if self.max_rows == 0 {
            return Err("max_rows must be greater than 0".to_owned());
        }
        if self.max_statements == 0 {
            return Err("max_statements must be greater than 0".to_owned());
        }
        if self.statement_timeout_ms == Some(0) {
            return Err("statement_timeout_ms must be greater than 0".to_owned());
        }
        Ok(())
    }
}

/// What running a statement produced: Python's `SqlResult`.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct SqlResult {
    /// Column names, empty for a statement that returns no rows.
    pub columns: Vec<String>,
    /// The rows, capped at `policy.max_rows`.
    pub rows: Vec<Vec<SqlCell>>,
    /// Rows returned, or rows affected for a mutation.
    pub row_count: u64,
    /// Whether more rows existed than were fetched.
    pub truncated: bool,
    /// Wall-clock duration.
    pub seconds: f64,
    /// What the statement did.
    pub capability: SqlCapability,
    /// The statement that ran.
    pub statement: String,
}

/// One console attempt, allowed or refused: Python's `SqlAudit`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SqlAudit {
    /// Who ran it.
    pub principal: String,
    /// What they submitted, verbatim.
    pub sql: String,
    /// Whether the policy let it through.
    pub allowed: bool,
    /// What it would do, when the analyser could tell.
    pub capability: Option<SqlCapability>,
    /// Tables involved.
    pub tables: Vec<String>,
    /// Why it was refused, or the database error.
    pub reason: Option<String>,
    /// Duration, `0` for a refusal.
    pub seconds: f64,
    /// Rows returned or affected.
    pub row_count: u64,
}

/// Called once per console attempt, allowed or refused: Python's
/// `SqlAuditor`. It cannot fail the request: a sink that errs must log
/// on its own.
pub type SqlAuditor =
    Arc<dyn Fn(SqlAudit) -> Pin<Box<dyn Future<Output = ()> + Send>> + Send + Sync>;

/// A monotonic clock in seconds: Python's `time.monotonic`, injectable so
/// a test can pin the duration the page prints.
pub type SqlMonotonic = Arc<dyn Fn() -> f64 + Send + Sync>;

/// The options of [`SqlShellService::new`]: Python's keyword arguments.
#[derive(Clone, Default)]
pub struct SqlShellServiceOptions {
    /// What is permitted; read-only by default.
    pub policy: SqlShellPolicy,
    /// Dialect statements are parsed in; `None` is the generic one.
    pub dialect: Option<SqlDialect>,
    /// Called once per attempt.
    pub auditor: Option<SqlAuditor>,
    /// The clock of [`SqlResult::seconds`]; `None` is [`Instant`].
    pub monotonic: Option<SqlMonotonic>,
}

impl fmt::Debug for SqlShellServiceOptions {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("SqlShellServiceOptions")
            .field("policy", &self.policy)
            .field("dialect", &self.dialect)
            .finish_non_exhaustive()
    }
}

/// Runs console statements under a policy and audits every attempt:
/// Python's `SqlShellService`.
#[derive(Clone)]
pub struct SqlShellService {
    db: DatabaseConnection,
    /// What the console may do.
    pub policy: SqlShellPolicy,
    /// Dialect statements are parsed in.
    pub dialect: Option<SqlDialect>,
    auditor: Option<SqlAuditor>,
    monotonic: SqlMonotonic,
}

impl fmt::Debug for SqlShellService {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("SqlShellService")
            .field("policy", &self.policy)
            .field("dialect", &self.dialect)
            .finish_non_exhaustive()
    }
}

impl SqlShellService {
    /// Configure the service over `db`, which should be a connection
    /// whose role holds only the grants the console needs.
    ///
    /// # Errors
    ///
    /// The policy field that is zero, as Pydantic refuses it in Python.
    pub fn new(db: DatabaseConnection, options: SqlShellServiceOptions) -> Result<Self, String> {
        options.policy.validate()?;
        let monotonic: SqlMonotonic = options.monotonic.unwrap_or_else(|| {
            let origin: Instant = Instant::now();
            Arc::new(move || origin.elapsed().as_secs_f64())
        });
        Ok(Self {
            db,
            policy: options.policy,
            dialect: options.dialect,
            auditor: options.auditor,
            monotonic,
        })
    }

    async fn audit(&self, entry: SqlAudit) {
        if let Some(auditor) = &self.auditor {
            auditor(entry).await;
        }
    }

    /// Analyse, authorise and run `sql` for `principal`: Python's
    /// `SqlShellService.execute`. Only the first statement runs, as in
    /// Python; a policy allowing more lets the rest through unexecuted.
    ///
    /// # Errors
    ///
    /// [`SqlShellError::Denied`] when the policy refuses it, and
    /// [`SqlShellError::Failed`] when it does not parse or the database
    /// rejects it.
    pub async fn execute(&self, sql: &str, principal: &str) -> Result<SqlResult, SqlShellError> {
        let refused =
            |capability: Option<SqlCapability>, tables: Vec<String>, reason: String| SqlAudit {
                principal: principal.to_owned(),
                sql: sql.to_owned(),
                allowed: false,
                capability,
                tables,
                reason: Some(reason),
                seconds: 0.0,
                row_count: 0,
            };
        let statements: Vec<SqlStatement> = match analyze_sql(sql, self.dialect) {
            Ok(statements) => statements,
            Err(error) => {
                self.audit(refused(None, Vec::new(), error.to_string()))
                    .await;
                return Err(error);
            }
        };
        let statement: &SqlStatement = &statements[0];
        if let Some(refusal) = check_policy(&statements, &self.policy) {
            self.audit(refused(
                Some(statement.capability),
                statement.tables.clone(),
                refusal.clone(),
            ))
            .await;
            return Err(SqlShellError::Denied(refusal));
        }
        let started: f64 = (self.monotonic)();
        let outcome: Result<SqlResult, String> = run::run(self, statement).await;
        let seconds: f64 = (self.monotonic)() - started;
        let mut entry = SqlAudit {
            principal: principal.to_owned(),
            sql: sql.to_owned(),
            allowed: true,
            capability: Some(statement.capability),
            tables: statement.tables.clone(),
            reason: None,
            seconds,
            row_count: 0,
        };
        match outcome {
            Ok(mut result) => {
                result.seconds = seconds;
                entry.row_count = result.row_count;
                self.audit(entry).await;
                Ok(result)
            }
            Err(message) => {
                entry.reason = Some(format!("database error: {message}"));
                self.audit(entry).await;
                Err(SqlShellError::Failed(message))
            }
        }
    }
}
