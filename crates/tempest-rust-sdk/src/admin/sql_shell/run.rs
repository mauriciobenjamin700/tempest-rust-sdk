//! Running one approved statement: Python's `SqlShellService._run` and
//! `_apply_timeout`.

use std::fmt::Write as _;

use sea_orm::{
    ConnectionTrait, DatabaseBackend, DatabaseTransaction, DbErr, QueryResult, Statement,
    TransactionTrait,
};

use super::{SqlCapability, SqlResult, SqlShellService, SqlStatement};

/// One cell of a result set, as Python's `str()` prints the value the
/// driver returned.
#[derive(Debug, Clone, PartialEq)]
pub enum SqlCell {
    /// `None`, which the page prints as an italic `NULL`.
    Null,
    /// An integer.
    Integer(i64),
    /// A float, printed as Python's `repr`.
    Real(f64),
    /// A boolean, printed `True` / `False`.
    Bool(bool),
    /// Text, printed as is.
    Text(String),
    /// Bytes, printed as Python's `bytes` `repr` (`b'...'`).
    Blob(Vec<u8>),
    /// A value of a type the port does not decode, printed `?`.
    Unsupported,
}

impl SqlCell {
    /// The cell as Python's `str()` writes it; `None` for `Null`.
    #[must_use]
    pub fn python_str(&self) -> Option<String> {
        match self {
            Self::Null => None,
            Self::Integer(value) => Some(value.to_string()),
            Self::Real(value) => Some(crate::python::repr_float(*value)),
            Self::Bool(value) => Some(if *value { "True" } else { "False" }.to_owned()),
            Self::Text(value) => Some(value.clone()),
            Self::Blob(bytes) => Some(bytes_repr(bytes)),
            Self::Unsupported => Some("?".to_owned()),
        }
    }
}

/// Python's `repr(bytes)`, single-quoted.
fn bytes_repr(bytes: &[u8]) -> String {
    let mut out: String = String::from("b'");
    for byte in bytes {
        match byte {
            b'\\' => out.push_str("\\\\"),
            b'\'' => out.push_str("\\'"),
            b'\n' => out.push_str("\\n"),
            b'\r' => out.push_str("\\r"),
            b'\t' => out.push_str("\\t"),
            0x20..=0x7e => out.push(char::from(*byte)),
            _ => {
                let _ = write!(out, "\\x{byte:02x}");
            }
        }
    }
    out.push('\'');
    out
}

/// The value at `index`, trying each type the drivers decode in turn.
fn cell(row: &QueryResult, index: usize) -> SqlCell {
    macro_rules! attempt {
        ($kind:ty, $wrap:expr) => {
            if let Ok(value) = row.try_get_by_index::<Option<$kind>>(index) {
                return value.map_or(SqlCell::Null, $wrap);
            }
        };
    }
    attempt!(i64, SqlCell::Integer);
    attempt!(i32, |value: i32| SqlCell::Integer(i64::from(value)));
    attempt!(i16, |value: i16| SqlCell::Integer(i64::from(value)));
    attempt!(f64, SqlCell::Real);
    attempt!(f32, |value: f32| SqlCell::Real(f64::from(value)));
    attempt!(bool, SqlCell::Bool);
    attempt!(String, SqlCell::Text);
    attempt!(Vec<u8>, SqlCell::Blob);
    attempt!(uuid::Uuid, |value: uuid::Uuid| SqlCell::Text(
        value.to_string()
    ));
    attempt!(chrono::NaiveDateTime, |value: chrono::NaiveDateTime| {
        SqlCell::Text(value.to_string())
    });
    attempt!(chrono::NaiveDate, |value: chrono::NaiveDate| SqlCell::Text(
        value.to_string()
    ));
    SqlCell::Unsupported
}

/// The database's own message, without the driver's prefixes.
fn message(error: &DbErr) -> String {
    #[cfg(any(feature = "sqlite", feature = "postgres"))]
    if let DbErr::Exec(sea_orm::RuntimeErr::SqlxError(inner))
    | DbErr::Query(sea_orm::RuntimeErr::SqlxError(inner)) = error
        && let Some(database) = inner.as_database_error()
    {
        return database.message().to_owned();
    }
    error.to_string()
}

/// Column names of a result set that came back empty, read off the
/// prepared statement: Python's `cursor.keys()` knows them without a row.
#[cfg_attr(
    not(any(feature = "sqlite", feature = "postgres")),
    expect(
        clippy::unused_async,
        reason = "without a driver there is nothing to prepare"
    )
)]
async fn describe(db: &sea_orm::DatabaseConnection, sql: &str) -> Vec<String> {
    #[cfg(any(feature = "sqlite", feature = "postgres"))]
    {
        use sea_orm::sqlx::{AssertSqlSafe, Column, Executor, SqlSafeStr, Statement as _};
        match db.get_database_backend() {
            #[cfg(feature = "sqlite")]
            DatabaseBackend::Sqlite => {
                if let Ok(described) = db
                    .get_sqlite_connection_pool()
                    .prepare(AssertSqlSafe(sql.to_owned()).into_sql_str())
                    .await
                {
                    return described
                        .columns()
                        .iter()
                        .map(|column| column.name().to_owned())
                        .collect();
                }
            }
            #[cfg(feature = "postgres")]
            DatabaseBackend::Postgres => {
                if let Ok(described) = db
                    .get_postgres_connection_pool()
                    .prepare(AssertSqlSafe(sql.to_owned()).into_sql_str())
                    .await
                {
                    return described
                        .columns()
                        .iter()
                        .map(|column| column.name().to_owned())
                        .collect();
                }
            }
            _ => {}
        }
    }
    let _ = (db, sql);
    Vec::new()
}

/// Python's `_apply_timeout`: `SET LOCAL statement_timeout` on
/// `PostgreSQL`; `SQLite` has no equivalent, so nothing is pretended.
async fn apply_timeout(
    service: &SqlShellService,
    transaction: &DatabaseTransaction,
) -> Result<(), DbErr> {
    if let Some(timeout) = service.policy.statement_timeout_ms
        && transaction.get_database_backend() == DatabaseBackend::Postgres
    {
        transaction
            .execute_unprepared(&format!("SET LOCAL statement_timeout = {timeout}"))
            .await?;
    }
    Ok(())
}

async fn in_transaction(
    service: &SqlShellService,
    transaction: &DatabaseTransaction,
    statement: &SqlStatement,
) -> Result<SqlResult, DbErr> {
    apply_timeout(service, transaction).await?;
    let raw: Statement =
        Statement::from_string(transaction.get_database_backend(), statement.sql.clone());
    let mut result = SqlResult {
        capability: statement.capability,
        statement: statement.sql.clone(),
        ..SqlResult::default()
    };
    if statement.capability == SqlCapability::Read {
        let fetched: Vec<QueryResult> = transaction.query_all_raw(raw).await?;
        let max_rows: usize = service.policy.max_rows;
        result.truncated = fetched.len() > max_rows;
        if let Some(first) = fetched.first() {
            result.columns = first.column_names();
        }
        result.rows = fetched
            .iter()
            .take(max_rows)
            .map(|row| {
                (0..result.columns.len())
                    .map(|index| cell(row, index))
                    .collect()
            })
            .collect();
        result.row_count = result.rows.len() as u64;
    } else {
        result.row_count = transaction.execute_raw(raw).await?.rows_affected();
    }
    Ok(result)
}

/// Python's `_run`: the statement in a transaction, rolled back under a
/// read-only policy (a `SELECT` that turns out to mutate leaves nothing
/// behind) and committed otherwise, as `get_session_context` does.
pub(super) async fn run(
    service: &SqlShellService,
    statement: &SqlStatement,
) -> Result<SqlResult, String> {
    let transaction: DatabaseTransaction =
        service.db.begin().await.map_err(|error| message(&error))?;
    let outcome: Result<SqlResult, DbErr> = in_transaction(service, &transaction, statement).await;
    let finished: Result<(), DbErr> = match &outcome {
        Ok(_) if !service.policy.read_only() => transaction.commit().await,
        _ => transaction.rollback().await,
    };
    let mut result: SqlResult = outcome.map_err(|error| message(&error))?;
    finished.map_err(|error| message(&error))?;
    if result.returns_columns_from_describe(statement) {
        result.columns = describe(&service.db, &statement.sql).await;
    }
    Ok(result)
}

impl SqlResult {
    fn returns_columns_from_describe(&self, statement: &SqlStatement) -> bool {
        statement.capability == SqlCapability::Read && self.columns.is_empty()
    }
}
