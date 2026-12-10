//! Read an integrity error back into the constraint that rejected it: the
//! port of `tempest_fastapi_sdk.db.integrity`.
//!
//! PostgreSQL names the constraint (`users_email_key`) and lists the
//! columns in its `DETAIL`; SQLite names `table.column` pairs and no
//! constraint, and for a foreign key nothing at all. On PostgreSQL the
//! server's structured fields (SQLSTATE, detail, constraint, table, column)
//! win over the sentence, so a translated message still classifies.
//!
//! Known limits, as in Python: a SQLite foreign key carries no detail; an
//! unnamed SQLite `CHECK` reports its expression; the PostgreSQL text alone
//! names no table for a unique violation.

use std::fmt;

use sea_orm::DbErr;

/// What kind of constraint rejected a write.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum IntegrityViolationEnum {
    /// `"unique"`.
    Unique,
    /// `"foreign_key"`.
    ForeignKey,
    /// `"not_null"`.
    NotNull,
    /// `"check"`.
    Check,
    /// `"unknown"`: nothing recognizable.
    #[default]
    Unknown,
}

impl IntegrityViolationEnum {
    /// The Python value.
    #[must_use]
    pub const fn value(self) -> &'static str {
        match self {
            Self::Unique => "unique",
            Self::ForeignKey => "foreign_key",
            Self::NotNull => "not_null",
            Self::Check => "check",
            Self::Unknown => "unknown",
        }
    }
}

impl fmt::Display for IntegrityViolationEnum {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.value())
    }
}

/// What an integrity error says: Python's `IntegrityFailure`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct IntegrityFailure {
    /// The kind of constraint.
    pub kind: IntegrityViolationEnum,
    /// The constraint name (PostgreSQL) or the `CHECK` text (SQLite).
    pub constraint: Option<String>,
    /// The table, when the database says.
    pub table: Option<String>,
    /// The columns, in the database's order.
    pub columns: Vec<String>,
    /// The driver's message, as parsed.
    pub message: String,
}

impl IntegrityFailure {
    /// The column, when exactly one is named.
    #[must_use]
    pub fn column(&self) -> Option<&str> {
        match self.columns.as_slice() {
            [only] => Some(only),
            _ => None,
        }
    }
}

/// Suffix of every redacted database line: the server's text was dropped.
pub const WITHHELD_NOTICE: &str = "database message withheld from the log";

/// PostgreSQL `SQLSTATE` codes of the four integrity violations.
///
/// Ported from tempest-fastapi-sdk's `_PG_SQLSTATE_VIOLATIONS` (the
/// PostgreSQL manual's class 23).
const PG_SQLSTATE_VIOLATIONS: [(&str, IntegrityViolationEnum); 4] = [
    ("23505", IntegrityViolationEnum::Unique),
    ("23503", IntegrityViolationEnum::ForeignKey),
    ("23502", IntegrityViolationEnum::NotNull),
    ("23514", IntegrityViolationEnum::Check),
];

/// The non-empty text between `"` right after the first `prefix`.
fn quoted_after<'m>(message: &'m str, prefix: &str) -> Option<&'m str> {
    let mut rest: &str = message;
    while let Some(start) = rest.find(prefix) {
        let after: &str = &rest[start + prefix.len()..];
        if let Some(body) = after.strip_prefix('"')
            && let Some(end) = body.find('"')
            && end > 0
        {
            return Some(&body[..end]);
        }
        rest = &rest[start + prefix.len()..];
    }
    None
}

/// The table of a PostgreSQL sentence: the leftmost `on table "T"`,
/// `for relation "T"` or `of relation "T"`.
fn pg_table(message: &str) -> Option<String> {
    ["on table ", "for relation ", "of relation "]
        .iter()
        .filter_map(|prefix| {
            let mut offset: usize = 0;
            while let Some(found) = message[offset..].find(prefix) {
                let at: usize = offset + found;
                if let Some(name) = quoted_after(&message[at..], prefix) {
                    return Some((at, name.to_owned()));
                }
                offset = at + prefix.len();
            }
            None
        })
        .min_by_key(|(at, _)| *at)
        .map(|(_, name)| name)
}

/// The columns of a `Key (a, b)=` detail.
fn pg_key_columns(text: &str) -> Vec<String> {
    let mut offset: usize = 0;
    while let Some(found) = text[offset..].find("Key (") {
        let start: usize = offset + found + "Key (".len();
        if let Some(end) = text[start..].find(')') {
            let inner: &str = &text[start..start + end];
            if end > 0 && text[start + end..].starts_with(")=") {
                return inner
                    .split(',')
                    .map(|part| part.trim().to_owned())
                    .collect();
            }
        }
        offset = start;
    }
    Vec::new()
}

/// The rest of the line after `prefix`, when not empty.
fn line_after<'m>(message: &'m str, prefix: &str) -> Option<&'m str> {
    let start: usize = message.find(prefix)? + prefix.len();
    let rest: &str = &message[start..];
    let line: &str = rest.split(['\n', '\r']).next().unwrap_or_default();
    (!line.is_empty()).then_some(line)
}

/// `table.column` pairs of a SQLite message: the first table and every
/// column.
fn sqlite_columns(raw: &str) -> (Option<String>, Vec<String>) {
    let mut table: Option<String> = None;
    let mut columns: Vec<String> = Vec::new();
    for item in raw.split(',') {
        let entry: &str = item.trim();
        if entry.is_empty() {
            continue;
        }
        match entry.rsplit_once('.') {
            Some((head, tail)) => {
                if table.is_none() {
                    table = Some(head.to_owned());
                }
                columns.push(tail.to_owned());
            }
            None => columns.push(entry.to_owned()),
        }
    }
    (table, columns)
}

/// Parse a driver message: Python's `_parse_message`.
#[must_use]
pub fn parse_integrity_message(message: &str) -> IntegrityFailure {
    let failure = |kind: IntegrityViolationEnum| IntegrityFailure {
        kind,
        message: message.to_owned(),
        ..IntegrityFailure::default()
    };
    if let Some(column) = quoted_after(message, "null value in column ") {
        let marker: String = format!("null value in column \"{column}\" of relation ");
        if let Some(at) = message.find(&marker)
            && let Some(table) = quoted_after(&message[at..], &marker)
            && message[at + marker.len() + table.len() + 2..]
                .starts_with(" violates not-null constraint")
        {
            return IntegrityFailure {
                table: Some(table.to_owned()),
                columns: vec![column.to_owned()],
                ..failure(IntegrityViolationEnum::NotNull)
            };
        }
    }
    for (prefix, kind) in [
        (
            "duplicate key value violates unique constraint ",
            IntegrityViolationEnum::Unique,
        ),
        (
            "violates foreign key constraint ",
            IntegrityViolationEnum::ForeignKey,
        ),
        ("violates check constraint ", IntegrityViolationEnum::Check),
    ] {
        if let Some(constraint) = quoted_after(message, prefix) {
            return IntegrityFailure {
                constraint: Some(constraint.to_owned()),
                table: pg_table(message),
                columns: pg_key_columns(message),
                ..failure(kind)
            };
        }
    }
    for (prefix, kind) in [
        ("UNIQUE constraint failed: ", IntegrityViolationEnum::Unique),
        (
            "NOT NULL constraint failed: ",
            IntegrityViolationEnum::NotNull,
        ),
    ] {
        if let Some(raw) = line_after(message, prefix) {
            let (table, columns) = sqlite_columns(raw);
            return IntegrityFailure {
                table,
                columns,
                ..failure(kind)
            };
        }
    }
    if let Some(raw) = line_after(message, "CHECK constraint failed: ") {
        return IntegrityFailure {
            constraint: Some(raw.trim().to_owned()),
            ..failure(IntegrityViolationEnum::Check)
        };
    }
    if message.contains("FOREIGN KEY constraint failed") {
        return failure(IntegrityViolationEnum::ForeignKey);
    }
    failure(IntegrityViolationEnum::Unknown)
}

/// The server's structured fields of a PostgreSQL error.
#[derive(Debug, Default)]
struct ServerFields {
    sqlstate: Option<String>,
    detail: Option<String>,
    constraint: Option<String>,
    table: Option<String>,
    column: Option<String>,
}

/// The fields the server sent, read only on PostgreSQL: SQLite's error
/// carries none of them, as Python reads none from `sqlite3`.
#[cfg(feature = "postgres")]
fn server_fields(error: &dyn sea_orm::sqlx::error::DatabaseError) -> Option<ServerFields> {
    use sea_orm::sqlx::postgres::PgDatabaseError;

    let postgres: &PgDatabaseError = error.try_downcast_ref::<PgDatabaseError>()?;
    let text = |value: Option<&str>| {
        value
            .filter(|value| !value.is_empty())
            .map(ToOwned::to_owned)
    };
    Some(ServerFields {
        sqlstate: text(Some(postgres.code())),
        detail: text(postgres.detail()),
        constraint: text(postgres.constraint()),
        table: text(postgres.table()),
        column: text(postgres.column()),
    })
}

/// Merge the server's fields over the parsed sentence.
fn merge(parsed: IntegrityFailure, server: ServerFields) -> IntegrityFailure {
    let kind: IntegrityViolationEnum = PG_SQLSTATE_VIOLATIONS
        .iter()
        .find(|(code, _)| Some(*code) == server.sqlstate.as_deref())
        .map_or(parsed.kind, |(_, kind)| *kind);
    let mut columns: Vec<String> = server
        .detail
        .as_deref()
        .map(pg_key_columns)
        .unwrap_or_default();
    if columns.is_empty()
        && kind == IntegrityViolationEnum::NotNull
        && let Some(column) = server.column
    {
        columns = vec![column];
    }
    IntegrityFailure {
        kind,
        constraint: server.constraint.or(parsed.constraint),
        table: server.table.or(parsed.table),
        columns: if columns.is_empty() {
            parsed.columns
        } else {
            columns
        },
        message: parsed.message,
    }
}

/// The driver's message and structured fields of a database error.
fn driver(error: &DbErr) -> (String, Option<ServerFields>) {
    #[cfg(any(feature = "sqlite", feature = "postgres"))]
    {
        use sea_orm::RuntimeErr;
        use sea_orm::sqlx::error::Error as SqlxError;

        if let DbErr::Exec(RuntimeErr::SqlxError(cause))
        | DbErr::Query(RuntimeErr::SqlxError(cause)) = error
            && let SqlxError::Database(database) = cause.as_ref()
        {
            #[cfg(feature = "postgres")]
            let fields: Option<ServerFields> = server_fields(database.as_ref());
            #[cfg(not(feature = "postgres"))]
            let fields: Option<ServerFields> = None;
            return (database.message().to_owned(), fields);
        }
    }
    (error.to_string(), None)
}

/// What a database error says about the constraint that rejected it:
/// Python's `parse_integrity_error`.
#[must_use]
pub fn parse_integrity_error(error: &DbErr) -> IntegrityFailure {
    let (message, server) = driver(error);
    let parsed: IntegrityFailure = parse_integrity_message(&message);
    match server {
        Some(server) => merge(parsed, server),
        None => parsed,
    }
}

/// One log line about a database error that names the constraint, table
/// and columns but never the server's text, which can carry the row's
/// values: Python's `describe_database_error`, without the `driver=` part
/// (the Rust driver type is not Python's).
#[must_use]
pub fn describe_database_error(error: &DbErr) -> String {
    let mut parts: Vec<String> = Vec::new();
    if crate::db::is_integrity_error(error) {
        let failure: IntegrityFailure = parse_integrity_error(error);
        if failure.kind != IntegrityViolationEnum::Unknown {
            parts.push(format!("{} violation", failure.kind.value()));
        }
        if let Some(constraint) = failure.constraint {
            parts.push(format!("constraint={constraint}"));
        }
        if let Some(table) = failure.table {
            parts.push(format!("table={table}"));
        }
        if !failure.columns.is_empty() {
            parts.push(format!("columns={}", failure.columns.join(",")));
        }
    }
    parts.push(WITHHELD_NOTICE.to_owned());
    parts.join("; ")
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::{IntegrityFailure, ServerFields, merge, parse_integrity_message};

    const FIXTURES: &str = include_str!("../../tests/fixtures/inbox.json");

    fn text(case: &Value, key: &str) -> Option<String> {
        case[key].as_str().map(ToOwned::to_owned)
    }

    #[test]
    fn server_fields_merge_like_python() {
        let fixtures: Value = serde_json::from_str(FIXTURES).expect("fixture is valid JSON");
        let cases = fixtures["merged"].as_object().expect("merged");
        assert_eq!(cases.len(), 4);
        for (name, case) in cases {
            let input: &Value = &case["input"];
            let server = ServerFields {
                sqlstate: text(input, "sqlstate"),
                detail: text(input, "detail"),
                constraint: text(input, "constraint_name"),
                table: text(input, "table_name"),
                column: text(input, "column_name"),
            };
            let parsed = parse_integrity_message(input["message"].as_str().expect("message"));
            let failure: IntegrityFailure = merge(parsed, server);
            let actual: Value = json!({
                "kind": failure.kind.value(),
                "constraint": failure.constraint,
                "table": failure.table,
                "columns": failure.columns,
                "column": failure.column(),
                "message": failure.message,
            });
            assert_eq!(actual, case["failure"], "case {name}");
        }
    }
}
