//! What both pgvector tables share: names, statements and indexes.
//!
//! An identifier cannot be a bound parameter, so the table name goes into
//! the SQL text; [`check_target`] lets nothing through but a plain
//! identifier. Every value is bound.

use std::num::NonZeroU32;

use sea_orm::{
    ConnectionTrait, DatabaseTransaction, DbBackend, DbErr, QueryResult, Statement, Value,
};

use super::error::{RagError, invalid};
use crate::python::{repr_float, repr_str};

/// Longest PostgreSQL identifier, in bytes.
const MAX_IDENTIFIER: usize = 63;

/// The first pgvector release with the `hnsw` access method.
const HNSW_MIN_PGVECTOR: [u32; 3] = [0, 5, 0];

/// Advisory lock held while a schema is created ("rag" in ASCII): two
/// processes that start together would race inside
/// `CREATE EXTENSION IF NOT EXISTS`.
const SCHEMA_LOCK: i64 = 0x72_6167;

/// An approximate index over the embeddings: Python's `ann_index` with the
/// build parameters of that method, so the parameter of the other one does
/// not compile.
///
/// It trades recall for latency. A parameter left `None` stays out of the
/// `WITH` clause, and the default of pgvector applies.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AnnIndex {
    /// A navigable graph. Needs pgvector 0.5.0.
    Hnsw {
        /// Most connections per layer.
        m: Option<NonZeroU32>,
        /// Candidates kept while building.
        ef_construction: Option<NonZeroU32>,
    },
    /// Inverted lists, whose centers come from the rows present when it is
    /// built: create it after loading the corpus.
    IvfFlat {
        /// How many lists.
        lists: Option<NonZeroU32>,
    },
}

impl AnnIndex {
    /// The PostgreSQL access method: `"hnsw"` or `"ivfflat"`.
    #[must_use]
    pub fn method(&self) -> &'static str {
        match self {
            Self::Hnsw { .. } => "hnsw",
            Self::IvfFlat { .. } => "ivfflat",
        }
    }

    /// The parameters that were set, by their `WITH` name.
    fn options(&self) -> Vec<(&'static str, NonZeroU32)> {
        let given: [(&'static str, Option<NonZeroU32>); 2] = match *self {
            Self::Hnsw { m, ef_construction } => [("m", m), ("ef_construction", ef_construction)],
            Self::IvfFlat { lists } => [("lists", lists), ("", None)],
        };
        given
            .into_iter()
            .filter_map(|(name, value)| Some((name, value?)))
            .collect()
    }
}

/// Whether `name` matches `[A-Za-z_][A-Za-z0-9_]{0,62}`.
fn is_identifier(name: &str) -> bool {
    name.len() <= MAX_IDENTIFIER
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
        && name
            .bytes()
            .next()
            .is_some_and(|byte| !byte.is_ascii_digit())
}

/// Refuse a table name unsafe to put in SQL, and a zero dimension.
///
/// # Errors
///
/// [`RagError::Invalid`], with Python's messages.
pub(super) fn check_target(table: &str, dim: u32) -> Result<(), RagError> {
    let valid: bool = match table.split_once('.') {
        Some((schema, bare)) => is_identifier(schema) && is_identifier(bare),
        None => is_identifier(table),
    };
    if !valid {
        return Err(invalid(format!(
            "table must be a bare or schema-qualified identifier ([A-Za-z_][A-Za-z0-9_]*, at \
             most 63 chars each), got {}",
            repr_str(table)
        )));
    }
    if dim == 0 {
        return Err(invalid("dim must be a positive integer, got 0"));
    }
    Ok(())
}

/// `<table><suffix>`, without the schema, the table part cut so the name
/// fits an identifier.
pub(super) fn index_name(table: &str, suffix: &str) -> String {
    let bare: &str = table.rsplit('.').next().unwrap_or(table);
    let kept: usize = bare.len().min(MAX_IDENTIFIER - suffix.len());
    format!("{}{suffix}", &bare[..kept])
}

/// The approximate index of `table`, schema-qualified like it.
pub(super) fn embedding_index_name(table: &str) -> String {
    let name: String = index_name(table, "_embedding_idx");
    match table.split_once('.') {
        Some((schema, _)) => format!("{schema}.{name}"),
        None => name,
    }
}

/// A statement with bound values.
pub(super) fn bound(sql: impl Into<String>, values: Vec<Value>) -> Statement {
    Statement::from_sql_and_values(DbBackend::Postgres, sql, values)
}

/// A vector in the text form pgvector reads: `[0.1, 2.0]`.
pub(super) fn vector_text(vector: &[f64]) -> String {
    let parts: Vec<String> = vector.iter().copied().map(repr_float).collect();
    format!("[{}]", parts.join(", "))
}

/// Take the schema lock, then create the extension.
pub(super) async fn begin_schema(transaction: &DatabaseTransaction) -> Result<(), DbErr> {
    transaction
        .execute_raw(bound(
            "SELECT pg_advisory_xact_lock($1)",
            vec![SCHEMA_LOCK.into()],
        ))
        .await?;
    transaction
        .execute_unprepared("CREATE EXTENSION IF NOT EXISTS vector")
        .await?;
    Ok(())
}

/// The installed pgvector, as text and as `[major, minor, patch]`.
///
/// # Errors
///
/// The database error, or [`RagError::Failed`] when it is not installed.
pub(super) async fn pgvector_version(
    transaction: &DatabaseTransaction,
) -> Result<(String, [u32; 3]), RagError> {
    let row: QueryResult = transaction
        .query_one_raw(bound(
            "SELECT extversion FROM pg_extension WHERE extname = 'vector'",
            Vec::new(),
        ))
        .await?
        .ok_or_else(|| RagError::Failed("the vector extension is not installed".to_owned()))?;
    let raw: String = row.try_get("", "extversion")?;
    let parsed: [u32; 3] = parse_version(&raw);
    Ok((raw, parsed))
}

/// The leading numbers of a version, stopping at the first part that is not
/// a number: `"0.5.0-dev"` is `[0, 5, 0]`.
fn parse_version(raw: &str) -> [u32; 3] {
    let mut version: [u32; 3] = [0; 3];
    for (slot, piece) in version.iter_mut().zip(raw.split('.')) {
        let Ok(number) = piece.parse() else { break };
        *slot = number;
    }
    version
}

/// Python's `repr` of a `dict[str, str]`.
fn repr_options(options: &[(String, String)]) -> String {
    let parts: Vec<String> = options
        .iter()
        .map(|(name, value)| format!("{}: {}", repr_str(name), repr_str(value)))
        .collect();
    format!("{{{}}}", parts.join(", "))
}

/// Build the approximate index of `table`, or confirm the one that exists.
///
/// # Errors
///
/// [`RagError::Failed`] when HNSW is asked of a pgvector before 0.5.0;
/// [`RagError::Invalid`] when the index exists with another method or other
/// parameters: it is never rebuilt silently.
pub(super) async fn ensure_ann_index(
    transaction: &DatabaseTransaction,
    table: &str,
    index: AnnIndex,
) -> Result<(), RagError> {
    let (raw, version) = pgvector_version(transaction).await?;
    if matches!(index, AnnIndex::Hnsw { .. }) && version < HNSW_MIN_PGVECTOR {
        return Err(RagError::Failed(format!(
            "ann_index='hnsw' needs pgvector >= 0.5.0, but the database has {raw}; run ALTER \
             EXTENSION vector UPDATE or use ann_index='ivfflat'"
        )));
    }
    let name: String = embedding_index_name(table);
    let wanted: Vec<(String, String)> = index
        .options()
        .into_iter()
        .map(|(option, value)| (option.to_owned(), value.to_string()))
        .collect();
    let existing: Option<QueryResult> = transaction
        .query_one_raw(bound(
            "SELECT am.amname::text AS method, \
             array_to_string(c.reloptions, ',') AS options \
             FROM pg_class c JOIN pg_am am ON am.oid = c.relam \
             WHERE c.oid = to_regclass($1)",
            vec![name.clone().into()],
        ))
        .await?;
    if let Some(row) = existing {
        let method: String = row.try_get("", "method")?;
        let raw_options: Option<String> = row.try_get("", "options")?;
        let found: Vec<(String, String)> = raw_options
            .unwrap_or_default()
            .split(',')
            .filter_map(|option| option.split_once('='))
            .map(|(option, value)| (option.to_owned(), value.to_owned()))
            .collect();
        let same: bool = method == index.method()
            && found.len() == wanted.len()
            && wanted.iter().all(|option| found.contains(option));
        if same {
            return Ok(());
        }
        return Err(invalid(format!(
            "index {name} already exists as {method} {}, not {} {}; DROP INDEX {name} to \
             rebuild it",
            repr_options(&found),
            index.method(),
            repr_options(&wanted)
        )));
    }
    let with: String = if wanted.is_empty() {
        String::new()
    } else {
        let parts: Vec<String> = wanted
            .iter()
            .map(|(option, value)| format!("{option} = {value}"))
            .collect();
        format!(" WITH ({})", parts.join(", "))
    };
    transaction
        .execute_unprepared(&format!(
            "CREATE INDEX {} ON {table} USING {} (embedding vector_cosine_ops){with}",
            index_name(table, "_embedding_idx"),
            index.method()
        ))
        .await?;
    Ok(())
}

/// Set a parameter for the current transaction only, so it never leaks to
/// another user of the pooled connection.
pub(super) async fn set_local(
    transaction: &DatabaseTransaction,
    name: &str,
    value: String,
) -> Result<(), DbErr> {
    transaction
        .execute_raw(bound(
            "SELECT set_config($1, $2, true)",
            vec![name.into(), value.into()],
        ))
        .await?;
    Ok(())
}

/// Apply `hnsw.ef_search` and `ivfflat.probes` to the current transaction;
/// `None` keeps the setting of the server.
pub(super) async fn set_search_options(
    transaction: &DatabaseTransaction,
    ef_search: Option<NonZeroU32>,
    probes: Option<NonZeroU32>,
) -> Result<(), DbErr> {
    for (name, value) in [("hnsw.ef_search", ef_search), ("ivfflat.probes", probes)] {
        if let Some(value) = value {
            set_local(transaction, name, value.to_string()).await?;
        }
    }
    Ok(())
}

/// A row limit as PostgreSQL reads it.
pub(super) fn limit(rows: usize) -> Value {
    i64::try_from(rows).unwrap_or(i64::MAX).into()
}

#[cfg(test)]
mod tests {
    use super::{check_target, embedding_index_name, index_name, parse_version, vector_text};

    #[test]
    fn only_plain_identifiers_reach_the_sql() {
        let longest: String = "a".repeat(63);
        for table in ["rag_chunks", "public.rag_chunks", "_t1", &longest] {
            assert!(check_target(table, 3).is_ok(), "{table}");
        }
        let too_long: String = "a".repeat(64);
        for table in [
            "",
            ".",
            "a.",
            ".a",
            "a.b.c",
            "1a",
            "a-b",
            "a b",
            "a;DROP TABLE x",
            "a\"b",
            "é",
            "a\n",
            " a",
            &too_long,
        ] {
            assert!(check_target(table, 3).is_err(), "{table}");
        }
        assert!(check_target("t", 0).is_err());
    }

    #[test]
    fn index_names_fit_an_identifier() {
        let table: String = format!("app.{}", "t".repeat(63));
        assert_eq!(index_name(&table, "_source_idx").len(), 63);
        assert!(index_name(&table, "_source_idx").ends_with("_source_idx"));
        assert_eq!(embedding_index_name("app.docs"), "app.docs_embedding_idx");
    }

    #[test]
    fn versions_and_vectors_read_as_postgres_writes_them() {
        assert_eq!(parse_version("0.8.7"), [0, 8, 7]);
        assert_eq!(parse_version("0.5.0-dev"), [0, 5, 0]);
        assert_eq!(vector_text(&[1.0, -0.5, 1e-7]), "[1.0, -0.5, 1e-07]");
    }
}
