//! Contract tests: the SQL console's analyser judges statements as
//! Python's does.
//!
//! The `analyze` list of `tests/fixtures/admin_sql_shell.json` is
//! `analyze_sql(sql, dialect="sqlite")` and `check_policy` under the
//! default policy, recorded by `scripts/python_admin_sql_shell_fixtures.py`
//! over a corpus of statements: each one must get the same capability,
//! tables, `WHERE` flag and refusal here, and a parse error or blank input
//! must fail the same way (the parser's own message differs, D100).
#![cfg(feature = "admin-sql")]

use serde_json::{Value, json};
use tempest_rust_sdk::admin::{
    SqlCapability, SqlDialect, SqlShellError, SqlShellPolicy, SqlStatement, analyze_sql,
    check_policy,
};

const FIXTURES: &str = include_str!("fixtures/admin_sql_shell.json");

fn recorded(statement: &SqlStatement) -> Value {
    json!({
        "capability": statement.capability.as_str(),
        "tables": statement.tables,
        "has_where": statement.has_where,
    })
}

#[test]
fn the_corpus_is_judged_as_in_python() {
    let fixture: Value = serde_json::from_str(FIXTURES).expect("fixture is valid JSON");
    for case in fixture["analyze"].as_array().expect("analyze") {
        let sql: &str = case["sql"].as_str().expect("sql");
        match analyze_sql(sql, Some(SqlDialect::Sqlite)) {
            Ok(statements) => {
                let ours: Vec<Value> = statements.iter().map(recorded).collect();
                assert_eq!(Value::from(ours), case["statements"], "{sql}");
                let refusal: Option<String> = check_policy(&statements, &SqlShellPolicy::default());
                assert_eq!(
                    refusal.map_or(Value::Null, Value::from),
                    case["refusal"],
                    "{sql}: refusal"
                );
            }
            Err(SqlShellError::Failed(message)) => {
                if case["error"] == "parse" {
                    assert!(
                        message.starts_with("could not parse SQL: "),
                        "{sql}: {message}"
                    );
                } else {
                    assert_eq!(Value::from(message), case["error"], "{sql}");
                }
            }
            Err(error) => panic!("{sql}: {error:?}"),
        }
    }
}

#[test]
fn a_policy_field_at_zero_is_refused() {
    for policy in [
        SqlShellPolicy {
            max_rows: 0,
            ..SqlShellPolicy::default()
        },
        SqlShellPolicy {
            max_statements: 0,
            ..SqlShellPolicy::default()
        },
        SqlShellPolicy {
            statement_timeout_ms: Some(0),
            ..SqlShellPolicy::default()
        },
    ] {
        assert!(policy.validate().is_err(), "{policy:?}");
    }
    assert!(SqlShellPolicy::default().validate().is_ok());
}

#[test]
fn deny_wins_over_allow_and_any_write_makes_the_policy_writable() {
    let policy = SqlShellPolicy {
        allowed_tables: ["Orders".to_owned(), "users".to_owned()].into(),
        denied_tables: ["USERS".to_owned()].into(),
        ..SqlShellPolicy::default()
    };
    assert!(policy.table_allowed("orders"));
    assert!(!policy.table_allowed("users"));
    assert!(!policy.table_allowed("invoices"));
    assert!(policy.read_only());
    let writable = SqlShellPolicy {
        capabilities: [SqlCapability::Read, SqlCapability::Insert].into(),
        ..SqlShellPolicy::default()
    };
    assert!(!writable.read_only());
}

#[test]
fn a_write_without_where_is_refused_when_writes_are_allowed() {
    let policy = SqlShellPolicy {
        capabilities: SqlCapability::ALL.into(),
        ..SqlShellPolicy::default()
    };
    let statements: Vec<SqlStatement> =
        analyze_sql("DELETE FROM t", Some(SqlDialect::Sqlite)).expect("parses");
    assert_eq!(
        check_policy(&statements, &policy).as_deref(),
        Some(
            "delete without a WHERE clause is refused; add one, or disable require_where in the policy"
        )
    );
    let scoped: Vec<SqlStatement> =
        analyze_sql("DELETE FROM t WHERE id = 1", Some(SqlDialect::Sqlite)).expect("parses");
    assert_eq!(check_policy(&scoped, &policy), None);
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn a_write_commits_under_a_writable_policy_and_every_attempt_is_audited() {
    use std::sync::{Arc, Mutex, PoisonError};

    use sea_orm::{ConnectionTrait, DatabaseConnection};
    use tempest_rust_sdk::admin::{SqlAudit, SqlCell, SqlShellService, SqlShellServiceOptions};
    use tempest_rust_sdk::db::{AsyncDatabaseManager, DatabaseOptions};

    let manager = AsyncDatabaseManager::new("sqlite::memory:", DatabaseOptions::default());
    manager.connect().await.expect("connects");
    let db: DatabaseConnection = manager.connection().expect("connected");
    db.execute_unprepared("CREATE TABLE t (id INTEGER PRIMARY KEY, a BLOB)")
        .await
        .expect("table");
    let audits: Arc<Mutex<Vec<SqlAudit>>> = Arc::new(Mutex::new(Vec::new()));
    let sink: Arc<Mutex<Vec<SqlAudit>>> = Arc::clone(&audits);
    let shell = SqlShellService::new(
        db,
        SqlShellServiceOptions {
            policy: SqlShellPolicy {
                capabilities: [SqlCapability::Read, SqlCapability::Insert].into(),
                ..SqlShellPolicy::default()
            },
            dialect: Some(SqlDialect::Sqlite),
            auditor: Some(Arc::new(move |entry: SqlAudit| {
                sink.lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .push(entry);
                Box::pin(async {})
            })),
            ..SqlShellServiceOptions::default()
        },
    )
    .expect("policy");
    let inserted = shell
        .execute("INSERT INTO t (a) VALUES (x'00ff27')", "ops")
        .await
        .expect("inserts");
    assert_eq!(inserted.row_count, 1);
    assert!(inserted.columns.is_empty());
    let read = shell
        .execute("SELECT a FROM t", "ops")
        .await
        .expect("reads");
    assert_eq!(read.rows, vec![vec![SqlCell::Blob(vec![0, 255, 39])]]);
    assert_eq!(
        read.rows[0][0].python_str().as_deref(),
        Some("b'\\x00\\xff\\''")
    );
    let refused = shell.execute("DELETE FROM t WHERE id = 1", "ops").await;
    assert!(matches!(refused, Err(SqlShellError::Denied(_))));
    let failed = shell.execute("SELECT * FROM nope", "ops").await;
    assert_eq!(
        failed,
        Err(SqlShellError::Failed("no such table: nope".to_owned()))
    );
    let audits: Vec<SqlAudit> = audits
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone();
    let allowed: Vec<bool> = audits.iter().map(|entry| entry.allowed).collect();
    assert_eq!(allowed, [true, true, false, true]);
    assert_eq!(
        audits[3].reason.as_deref(),
        Some("database error: no such table: nope")
    );
}
