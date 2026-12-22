//! Chunk vectors in PostgreSQL: the `PgVectorStore` of
//! `tempest_fastapi_sdk.genai.rag.vectorstore`.

use std::collections::BTreeSet;
use std::fmt;
use std::num::NonZeroU32;
use std::sync::atomic::{AtomicBool, Ordering};

use sea_orm::{
    ConnectionTrait, DatabaseConnection, DatabaseTransaction, QueryResult, TransactionTrait, Value,
};

use super::error::{RagError, invalid};
use super::pg::{
    AnnIndex, begin_schema, bound, check_target, embedding_index_name, ensure_ann_index,
    index_name, limit, set_search_options, vector_text,
};
use super::schemas::{Chunk, unique_batch};
use super::vectorstore::VectorStore;
use crate::genai::GenAiFuture;

/// The table [`PgVectorStore`] uses in Python when none is named.
pub const DEFAULT_VECTOR_TABLE: &str = "rag_chunks";

/// Rows per `INSERT`, and sources per `DELETE`: far below the 65535
/// parameters PostgreSQL binds.
const BATCH_ROWS: usize = 500;

/// The keyword arguments of [`PgVectorStore::search`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PgSearchOptions {
    /// Most chunks returned.
    pub top_k: usize,
    /// `hnsw.ef_search` for this search: the candidate list of an HNSW scan.
    /// Higher raises recall and latency. Keep it at or above `top_k`: without
    /// iterative scans it caps the rows returned.
    pub ef_search: Option<NonZeroU32>,
    /// `ivfflat.probes` for this search: how many lists are scanned.
    pub probes: Option<NonZeroU32>,
}

impl Default for PgSearchOptions {
    fn default() -> Self {
        Self {
            top_k: 5,
            ef_search: None,
            probes: None,
        }
    }
}

/// A [`VectorStore`] over the pgvector extension of the PostgreSQL the
/// service already runs.
///
/// The table and an index on `source` are created by the first call that
/// needs them. The search orders by cosine distance (`<=>`): an exact scan,
/// unless [`ensure_schema`](Self::ensure_schema) built an [`AnnIndex`].
///
/// `CREATE EXTENSION vector` needs a role allowed to run it; where the
/// application's is not, run it once beforehand as one that is.
pub struct PgVectorStore {
    db: DatabaseConnection,
    dim: u32,
    table: String,
    ready: AtomicBool,
}

impl fmt::Debug for PgVectorStore {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("PgVectorStore")
            .field("dim", &self.dim)
            .field("table", &self.table)
            .finish_non_exhaustive()
    }
}

/// `($1, $2), ($3, $4)`: the placeholders of `rows` tuples, with the last
/// column cast to `vector`.
fn tuples(rows: usize, columns: usize) -> String {
    let tuples: Vec<String> = (0..rows)
        .map(|row| {
            let first: usize = row * columns + 1;
            let plain: Vec<String> = (first..first + columns - 1)
                .map(|position| format!("${position}"))
                .collect();
            format!(
                "({}, CAST(${} AS vector))",
                plain.join(", "),
                first + columns - 1
            )
        })
        .collect();
    tuples.join(", ")
}

/// A chunk position as the `INTEGER` column stores it.
fn integer(name: &str, value: i64) -> Result<i32, RagError> {
    i32::try_from(value).map_err(|_| {
        invalid(format!(
            "chunk {name} {value} does not fit an INTEGER column"
        ))
    })
}

impl PgVectorStore {
    /// A store of `dim`-dimensional vectors in `table`, bare or
    /// `schema.table`, unquoted. Nothing is created yet.
    ///
    /// # Errors
    ///
    /// [`RagError::Invalid`] when `table` is not a plain identifier (it goes
    /// into the SQL text) or `dim` is `0`.
    pub fn new(db: DatabaseConnection, dim: u32, table: &str) -> Result<Self, RagError> {
        check_target(table, dim)?;
        Ok(Self {
            db,
            dim,
            table: table.to_owned(),
            ready: AtomicBool::new(false),
        })
    }

    /// The table holding chunks and embeddings.
    #[must_use]
    pub fn table(&self) -> &str {
        &self.table
    }

    /// The dimension of the embeddings.
    #[must_use]
    pub fn dim(&self) -> u32 {
        self.dim
    }

    /// The name of the approximate index, schema-qualified like the table:
    /// `<table>_embedding_idx`, cut to fit an identifier.
    #[must_use]
    pub fn ann_index_name(&self) -> String {
        embedding_index_name(&self.table)
    }

    /// Create the extension, the table, its index on `source` and, when
    /// asked, the approximate index. Calling it again does nothing.
    ///
    /// # Errors
    ///
    /// [`RagError::Invalid`] when the approximate index exists with another
    /// method or other parameters (drop it to change it),
    /// [`RagError::Failed`] when the installed pgvector lacks the method, or
    /// the database error.
    pub async fn ensure_schema(&self, ann_index: Option<AnnIndex>) -> Result<(), RagError> {
        let table: &str = &self.table;
        let transaction: DatabaseTransaction = self.db.begin().await?;
        begin_schema(&transaction).await?;
        transaction
            .execute_unprepared(&format!(
                "CREATE TABLE IF NOT EXISTS {table} (\
                 id BIGSERIAL PRIMARY KEY, \
                 text TEXT NOT NULL, \
                 source TEXT NOT NULL, \
                 chunk_index INTEGER NOT NULL, \
                 page INTEGER, \
                 embedding vector({}) NOT NULL)",
                self.dim
            ))
            .await?;
        transaction
            .execute_unprepared(&format!(
                "CREATE INDEX IF NOT EXISTS {} ON {table} (source)",
                index_name(table, "_source_idx")
            ))
            .await?;
        if let Some(index) = ann_index {
            ensure_ann_index(&transaction, table, index).await?;
        }
        transaction.commit().await?;
        self.ready.store(true, Ordering::Release);
        Ok(())
    }

    async fn ensure_ready(&self) -> Result<(), RagError> {
        if self.ready.load(Ordering::Acquire) {
            return Ok(());
        }
        self.ensure_schema(None).await
    }

    /// Store `chunks`, replacing in one transaction what their sources held.
    /// Identical chunks of the batch are stored once.
    ///
    /// # Errors
    ///
    /// [`RagError::Invalid`] when the counts differ, or the database error;
    /// either way the table stays as it was.
    pub async fn add(&self, chunks: &[Chunk], vectors: &[Vec<f64>]) -> Result<(), RagError> {
        let pairs: Vec<(&Chunk, &[f64])> = unique_batch(chunks, vectors)?;
        if pairs.is_empty() {
            return Ok(());
        }
        self.ensure_ready().await?;
        let table: &str = &self.table;
        let sources: BTreeSet<&str> = chunks.iter().map(|chunk| chunk.source.as_str()).collect();
        let sources: Vec<&str> = sources.into_iter().collect();
        let transaction: DatabaseTransaction = self.db.begin().await?;
        for batch in sources.chunks(BATCH_ROWS) {
            let places: Vec<String> = (1..=batch.len()).map(|n| format!("${n}")).collect();
            transaction
                .execute_raw(bound(
                    format!(
                        "DELETE FROM {table} WHERE source IN ({})",
                        places.join(", ")
                    ),
                    batch.iter().map(|source| (*source).into()).collect(),
                ))
                .await?;
        }
        for batch in pairs.chunks(BATCH_ROWS) {
            let mut values: Vec<Value> = Vec::with_capacity(batch.len() * 5);
            for (chunk, vector) in batch {
                let page: Option<i32> = chunk.page.map(|page| integer("page", page)).transpose()?;
                values.extend([
                    chunk.text.as_str().into(),
                    chunk.source.as_str().into(),
                    integer("index", chunk.index)?.into(),
                    page.into(),
                    vector_text(vector).into(),
                ]);
            }
            transaction
                .execute_raw(bound(
                    format!(
                        "INSERT INTO {table} (text, source, chunk_index, page, embedding) \
                         VALUES {}",
                        tuples(batch.len(), 5)
                    ),
                    values,
                ))
                .await?;
        }
        transaction.commit().await?;
        Ok(())
    }

    /// The chunks closest to `vector`, best first, with `score` the cosine
    /// similarity. The tuning lasts for this search only.
    ///
    /// # Errors
    ///
    /// The database error, one being a vector of another dimension.
    pub async fn search(
        &self,
        vector: &[f64],
        options: PgSearchOptions,
    ) -> Result<Vec<Chunk>, RagError> {
        if options.top_k == 0 {
            return Ok(Vec::new());
        }
        self.ensure_ready().await?;
        let transaction: DatabaseTransaction = self.db.begin().await?;
        set_search_options(&transaction, options.ef_search, options.probes).await?;
        let rows: Vec<QueryResult> = transaction
            .query_all_raw(bound(
                format!(
                    "SELECT text, source, chunk_index, page, \
                     1 - (embedding <=> CAST($1 AS vector)) AS score FROM {} \
                     ORDER BY embedding <=> CAST($1 AS vector) LIMIT $2",
                    self.table
                ),
                vec![vector_text(vector).into(), limit(options.top_k)],
            ))
            .await?;
        transaction.commit().await?;
        rows.iter()
            .map(|row| {
                let index: i32 = row.try_get("", "chunk_index")?;
                let page: Option<i32> = row.try_get("", "page")?;
                Ok(Chunk {
                    text: row.try_get("", "text")?,
                    source: row.try_get("", "source")?,
                    index: i64::from(index),
                    page: page.map(i64::from),
                    score: Some(row.try_get("", "score")?),
                })
            })
            .collect()
    }
}

impl VectorStore for PgVectorStore {
    fn add<'a>(&'a self, chunks: &'a [Chunk], vectors: &'a [Vec<f64>]) -> GenAiFuture<'a, ()> {
        Box::pin(async move { Ok(Self::add(self, chunks, vectors).await?) })
    }

    fn search<'a>(&'a self, vector: &'a [f64], top_k: usize) -> GenAiFuture<'a, Vec<Chunk>> {
        Box::pin(async move {
            let options: PgSearchOptions = PgSearchOptions {
                top_k,
                ..PgSearchOptions::default()
            };
            Ok(Self::search(self, vector, options).await?)
        })
    }
}
