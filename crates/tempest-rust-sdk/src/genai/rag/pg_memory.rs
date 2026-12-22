//! Long-term chat memory in PostgreSQL: the port of
//! `tempest_fastapi_sdk.genai.rag.pg_memory`.

use std::fmt;
use std::num::{NonZeroU32, NonZeroUsize};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use chrono::{DateTime, Utc};
use sea_orm::{
    ConnectionTrait, DatabaseConnection, DatabaseTransaction, QueryResult, TransactionTrait, Value,
};

use super::error::{RagError, invalid};
use super::memory::{MemoryCandidate, MemoryHit, RankOptions, rank_hits};
use super::pg::{
    AnnIndex, begin_schema, bound, check_target, embedding_index_name, ensure_ann_index,
    index_name, limit, pgvector_version, set_local, set_search_options, vector_text,
};
use crate::genai::SupportsEmbed;
use crate::python::{repr_str, strip};

/// The first pgvector release with iterative index scans.
///
/// Before it an HNSW scan yields at most `hnsw.ef_search` rows of any user,
/// and the filter by user runs on those: someone who owns a small share of a
/// large table gets fewer hits than exist.
const ITERATIVE_SCAN_MIN_PGVECTOR: [u32; 3] = [0, 8, 0];

/// The settings that keep an approximate scan going past the filter.
const ITERATIVE_SCAN_SETTINGS: [(&str, &str); 2] = [
    ("hnsw.iterative_scan", "strict_order"),
    ("ivfflat.iterative_scan", "relaxed_order"),
];

/// The keyword arguments of `PgChatMemory(...)`.
#[derive(Debug, Clone, PartialEq)]
pub struct PgChatMemoryOptions {
    /// Table name, bare or `schema.table`, unquoted.
    pub table: String,
    /// Hits a search returns when it does not say.
    pub top_k: usize,
    /// Lowest similarity a search keeps when it does not say.
    pub min_similarity: f64,
    /// Age, in days, at which the recency decay halves.
    pub recency_halflife_days: f64,
    /// Weight of the recency decay, in `[0, 1]`; `0` turns it off.
    pub recency_weight: f64,
    /// Most messages kept per user, the oldest evicted first; `0` keeps
    /// them all.
    pub max_entries_per_user: u32,
    /// Shorter messages, once trimmed, are not indexed.
    pub min_content_chars: usize,
    /// Nearest messages read per hit asked, for the recency order to choose
    /// from.
    pub candidate_multiplier: NonZeroUsize,
    /// `hnsw.ef_search` of every search.
    pub ef_search: Option<NonZeroU32>,
    /// `ivfflat.probes` of every search.
    pub probes: Option<NonZeroU32>,
}

impl Default for PgChatMemoryOptions {
    fn default() -> Self {
        Self {
            table: "chat_memory".to_owned(),
            top_k: 5,
            min_similarity: 0.55,
            recency_halflife_days: 14.0,
            recency_weight: 0.5,
            max_entries_per_user: 50_000,
            min_content_chars: 6,
            candidate_multiplier: NonZeroUsize::MIN.saturating_add(3),
            ef_search: None,
            probes: None,
        }
    }
}

/// The arguments of [`PgChatMemory::index`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MemoryMessage<'a> {
    /// Who the message belongs to.
    pub user_id: &'a str,
    /// The chat it is in.
    pub chat_id: &'a str,
    /// Its id, unique across users: the primary key.
    pub message_id: &'a str,
    /// Who wrote it (`"user"`, `"assistant"`).
    pub role: &'a str,
    /// The text.
    pub content: &'a str,
    /// When it was written.
    pub created_at: DateTime<Utc>,
}

/// The arguments of [`PgChatMemory::search`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MemorySearch<'a> {
    /// Whose memory to search. No other user's rows are read.
    pub user_id: &'a str,
    /// What to look for.
    pub query: &'a str,
    /// A chat to leave out, usually the open one, so it does not find
    /// itself.
    pub exclude_chat_id: Option<&'a str>,
    /// Hits returned; `None` for the memory's own.
    pub top_k: Option<usize>,
    /// Similarity floor; `None` for the memory's own.
    pub min_similarity: Option<f64>,
}

impl<'a> MemorySearch<'a> {
    /// A search over every chat of `user_id`, with the memory's defaults.
    #[must_use]
    pub fn new(user_id: &'a str, query: &'a str) -> Self {
        Self {
            user_id,
            query,
            exclude_chat_id: None,
            top_k: None,
            min_similarity: None,
        }
    }
}

/// What each user said before, recalled by meaning and recency, in a
/// pgvector table of the service's own PostgreSQL.
///
/// It lives in the application's backups and transactions: deleting a chat
/// and its memory can be one `COMMIT`
/// ([`delete_for_chat_in`](Self::delete_for_chat_in)). Every search filters
/// by `user_id`. Without an [`AnnIndex`] it is an exact scan of that user's
/// rows.
pub struct PgChatMemory {
    embedder: Arc<dyn SupportsEmbed>,
    db: DatabaseConnection,
    dim: u32,
    options: PgChatMemoryOptions,
    ready: AtomicBool,
    iterative_scan: AtomicBool,
}

impl fmt::Debug for PgChatMemory {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("PgChatMemory")
            .field("dim", &self.dim)
            .field("options", &self.options)
            .finish_non_exhaustive()
    }
}

impl PgChatMemory {
    /// A memory of `dim`-dimensional vectors. Nothing is created yet.
    ///
    /// # Errors
    ///
    /// [`RagError::Invalid`] when the table is not a plain identifier (it
    /// goes into the SQL text) or `dim` is `0`.
    pub fn new(
        embedder: Arc<dyn SupportsEmbed>,
        db: DatabaseConnection,
        dim: u32,
        options: PgChatMemoryOptions,
    ) -> Result<Self, RagError> {
        check_target(&options.table, dim)?;
        Ok(Self {
            embedder,
            db,
            dim,
            options,
            ready: AtomicBool::new(false),
            iterative_scan: AtomicBool::new(false),
        })
    }

    /// The options it was built with.
    #[must_use]
    pub fn options(&self) -> &PgChatMemoryOptions {
        &self.options
    }

    /// The dimension of the embeddings.
    #[must_use]
    pub fn dim(&self) -> u32 {
        self.dim
    }

    /// The name of the approximate index, schema-qualified like the table.
    #[must_use]
    pub fn ann_index_name(&self) -> String {
        embedding_index_name(&self.options.table)
    }

    /// Create the extension, the table, its two indexes and, when asked,
    /// the approximate index. The first call that needs the table runs it
    /// without one.
    ///
    /// # Errors
    ///
    /// [`RagError::Failed`] when an approximate index is asked of a
    /// pgvector before 0.8.0, which has no iterative scans;
    /// [`RagError::Invalid`] when it exists with another method or other
    /// parameters; or the database error.
    pub async fn ensure_schema(&self, ann_index: Option<AnnIndex>) -> Result<(), RagError> {
        let table: &str = &self.options.table;
        let transaction: DatabaseTransaction = self.db.begin().await?;
        begin_schema(&transaction).await?;
        transaction
            .execute_unprepared(&format!(
                "CREATE TABLE IF NOT EXISTS {table} (\
                 message_id TEXT PRIMARY KEY, \
                 user_id TEXT NOT NULL, \
                 chat_id TEXT NOT NULL, \
                 role TEXT NOT NULL, \
                 content TEXT NOT NULL, \
                 created_at TIMESTAMPTZ NOT NULL, \
                 embedding vector({}) NOT NULL)",
                self.dim
            ))
            .await?;
        for (suffix, columns) in [
            ("_user_created_idx", "user_id, created_at"),
            ("_user_chat_idx", "user_id, chat_id"),
        ] {
            transaction
                .execute_unprepared(&format!(
                    "CREATE INDEX IF NOT EXISTS {} ON {table} ({columns})",
                    index_name(table, suffix)
                ))
                .await?;
        }
        let (raw, version) = pgvector_version(&transaction).await?;
        let supported: bool = version >= ITERATIVE_SCAN_MIN_PGVECTOR;
        if let Some(index) = ann_index {
            if !supported {
                return Err(RagError::Failed(format!(
                    "ann_index={} on PgChatMemory needs pgvector >= 0.8.0 (iterative index \
                     scans), but the database has {raw}; without them the per-user filter drops \
                     hits. Run ALTER EXTENSION vector UPDATE or keep the exact scan \
                     (ann_index=None).",
                    repr_str(index.method())
                )));
            }
            ensure_ann_index(&transaction, table, index).await?;
        }
        transaction.commit().await?;
        self.iterative_scan.store(supported, Ordering::Release);
        self.ready.store(true, Ordering::Release);
        Ok(())
    }

    async fn ensure_ready(&self) -> Result<(), RagError> {
        if self.ready.load(Ordering::Acquire) {
            return Ok(());
        }
        self.ensure_schema(None).await
    }

    /// Embed a message and store it under its id, replacing the row it had.
    ///
    /// Returns `false`, storing nothing, when the text is shorter than
    /// [`min_content_chars`](PgChatMemoryOptions::min_content_chars) or the
    /// embedder answers no vector. Over the quota, the user's oldest rows
    /// are deleted in the same transaction, never the message being
    /// written.
    ///
    /// # Errors
    ///
    /// [`RagError::Invalid`] when the id is already indexed for another
    /// user, or the vector has another dimension; else what the embedder or
    /// the database raised. Nothing is written or evicted.
    pub async fn index(&self, message: MemoryMessage<'_>) -> Result<bool, RagError> {
        let content: &str = strip(message.content);
        if content.chars().count() < self.options.min_content_chars {
            return Ok(false);
        }
        let vectors: Vec<Vec<f64>> = self
            .embedder
            .embed_passages(&[content.to_owned()], None)
            .await?;
        let Some(embedding) = vectors.first().filter(|vector| !vector.is_empty()) else {
            return Ok(false);
        };
        let table: &str = &self.options.table;
        if u32::try_from(embedding.len()) != Ok(self.dim) {
            return Err(invalid(format!(
                "embedder returned {} dimensions, table {table} stores {}",
                embedding.len(),
                self.dim
            )));
        }
        self.ensure_ready().await?;
        let transaction: DatabaseTransaction = self.db.begin().await?;
        self.evict_over_quota(&transaction, message.user_id, message.message_id)
            .await?;
        let written: Option<QueryResult> = transaction
            .query_one_raw(bound(
                format!(
                    "INSERT INTO {table} AS memory \
                     (message_id, user_id, chat_id, role, content, created_at, embedding) \
                     VALUES ($1, $2, $3, $4, $5, $6, CAST($7 AS vector)) \
                     ON CONFLICT (message_id) DO UPDATE SET \
                     chat_id = EXCLUDED.chat_id, role = EXCLUDED.role, \
                     content = EXCLUDED.content, created_at = EXCLUDED.created_at, \
                     embedding = EXCLUDED.embedding \
                     WHERE memory.user_id = EXCLUDED.user_id \
                     RETURNING message_id"
                ),
                vec![
                    message.message_id.into(),
                    message.user_id.into(),
                    message.chat_id.into(),
                    message.role.into(),
                    content.into(),
                    message.created_at.into(),
                    vector_text(embedding).into(),
                ],
            ))
            .await?;
        if written.is_none() {
            transaction.rollback().await?;
            return Err(invalid(format!(
                "message_id {} is already indexed for another user; message ids must be unique \
                 across users.",
                repr_str(message.message_id)
            )));
        }
        transaction.commit().await?;
        Ok(true)
    }

    /// Delete the user's oldest rows beyond the quota, leaving the incoming
    /// message out of the count.
    async fn evict_over_quota(
        &self,
        transaction: &DatabaseTransaction,
        user_id: &str,
        incoming: &str,
    ) -> Result<(), RagError> {
        let quota: i64 = i64::from(self.options.max_entries_per_user);
        if quota == 0 {
            return Ok(());
        }
        let table: &str = &self.options.table;
        let others: i64 = match transaction
            .query_one_raw(bound(
                format!(
                    "SELECT count(*) AS others FROM {table} \
                     WHERE user_id = $1 AND message_id <> $2"
                ),
                vec![user_id.into(), incoming.into()],
            ))
            .await?
        {
            Some(row) => row.try_get("", "others")?,
            None => 0,
        };
        let overflow: i64 = others + 1 - quota;
        if overflow > 0 {
            transaction
                .execute_raw(bound(
                    format!(
                        "DELETE FROM {table} WHERE message_id IN (\
                         SELECT message_id FROM {table} \
                         WHERE user_id = $1 AND message_id <> $2 \
                         ORDER BY created_at ASC, message_id ASC LIMIT $3)"
                    ),
                    vec![user_id.into(), incoming.into(), overflow.into()],
                ))
                .await?;
        }
        Ok(())
    }

    /// The most relevant past messages of a user, best first, ranked by
    /// [`rank_hits`]. Nothing when the query is blank or no message clears
    /// the floor.
    ///
    /// # Errors
    ///
    /// What the embedder or the database raised.
    pub async fn search(&self, search: MemorySearch<'_>) -> Result<Vec<MemoryHit>, RagError> {
        let top_k: usize = search.top_k.unwrap_or(self.options.top_k);
        let query: &str = strip(search.query);
        if top_k == 0 || query.is_empty() {
            return Ok(Vec::new());
        }
        let vectors: Vec<Vec<f64>> = self.embedder.embed_query(&[query.to_owned()], None).await?;
        let Some(vector) = vectors.first().filter(|vector| !vector.is_empty()) else {
            return Ok(Vec::new());
        };
        self.ensure_ready().await?;
        let wanted: usize = top_k.saturating_mul(self.options.candidate_multiplier.get());
        let mut values: Vec<Value> = vec![
            vector_text(vector).into(),
            search.user_id.into(),
            limit(wanted),
        ];
        let exclude: &str = if let Some(chat_id) = search.exclude_chat_id {
            values.push(chat_id.into());
            " AND chat_id <> $4"
        } else {
            ""
        };
        let transaction: DatabaseTransaction = self.db.begin().await?;
        set_search_options(&transaction, self.options.ef_search, self.options.probes).await?;
        if self.iterative_scan.load(Ordering::Acquire) {
            for (name, value) in ITERATIVE_SCAN_SETTINGS {
                set_local(&transaction, name, value.to_owned()).await?;
            }
        }
        let rows: Vec<QueryResult> = transaction
            .query_all_raw(bound(
                format!(
                    "SELECT content, role, chat_id, created_at, \
                     embedding <=> CAST($1 AS vector) AS distance \
                     FROM {} WHERE user_id = $2{exclude} \
                     ORDER BY embedding <=> CAST($1 AS vector) LIMIT $3",
                    self.options.table
                ),
                values,
            ))
            .await?;
        transaction.commit().await?;
        let candidates: Vec<MemoryCandidate> = rows
            .iter()
            .map(|row| {
                Ok(MemoryCandidate {
                    content: row.try_get("", "content")?,
                    role: row.try_get("", "role")?,
                    chat_id: row.try_get("", "chat_id")?,
                    created_at: Some(row.try_get("", "created_at")?),
                    distance: row.try_get("", "distance")?,
                })
            })
            .collect::<Result<_, RagError>>()?;
        let options: RankOptions = RankOptions {
            floor: search.min_similarity.unwrap_or(self.options.min_similarity),
            top_k,
            recency_weight: self.options.recency_weight,
            recency_halflife_days: self.options.recency_halflife_days,
        };
        Ok(rank_hits(candidates, options, Utc::now()))
    }

    /// Delete what one user said in one chat. Another user's rows under the
    /// same chat id stay.
    ///
    /// # Errors
    ///
    /// The database error.
    pub async fn delete_for_chat(&self, user_id: &str, chat_id: &str) -> Result<(), RagError> {
        self.delete_for_chat_in(&self.db, user_id, chat_id).await
    }

    /// [`delete_for_chat`](Self::delete_for_chat) on the caller's
    /// connection: pass a transaction and the memory goes, or stays, with
    /// the rest of it.
    ///
    /// Call [`ensure_schema`](Self::ensure_schema) at startup: the first use
    /// of the memory creates its table on another connection of the pool.
    ///
    /// # Errors
    ///
    /// The database error.
    pub async fn delete_for_chat_in<C: ConnectionTrait>(
        &self,
        connection: &C,
        user_id: &str,
        chat_id: &str,
    ) -> Result<(), RagError> {
        self.delete(
            connection,
            "user_id = $1 AND chat_id = $2",
            vec![user_id.into(), chat_id.into()],
        )
        .await
    }

    /// Delete everything a user said, as an account erasure needs.
    ///
    /// # Errors
    ///
    /// The database error.
    pub async fn delete_for_user(&self, user_id: &str) -> Result<(), RagError> {
        self.delete_for_user_in(&self.db, user_id).await
    }

    /// [`delete_for_user`](Self::delete_for_user) on the caller's
    /// connection, as [`delete_for_chat_in`](Self::delete_for_chat_in).
    ///
    /// # Errors
    ///
    /// The database error.
    pub async fn delete_for_user_in<C: ConnectionTrait>(
        &self,
        connection: &C,
        user_id: &str,
    ) -> Result<(), RagError> {
        self.delete(connection, "user_id = $1", vec![user_id.into()])
            .await
    }

    async fn delete<C: ConnectionTrait>(
        &self,
        connection: &C,
        condition: &'static str,
        values: Vec<Value>,
    ) -> Result<(), RagError> {
        self.ensure_ready().await?;
        connection
            .execute_raw(bound(
                format!("DELETE FROM {} WHERE {condition}", self.options.table),
                values,
            ))
            .await?;
        Ok(())
    }
}
