//! How a chat memory ranks what it recalls: the port of
//! `tempest_fastapi_sdk.genai.rag.memory`.

use chrono::{DateTime, Utc};
use serde::Serialize;

use crate::genai::GenAiFuture;
use crate::genai::embeddings::descending;
use crate::schemas::utc_datetime;

/// Seconds in a day.
const SECONDS_PER_DAY: f64 = 86_400.0;

/// One recalled chat message, ranked for relevance and recency.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct MemoryHit {
    /// The message text.
    pub content: String,
    /// Who wrote it (`"user"`, `"assistant"`).
    pub role: String,
    /// The chat the message belongs to.
    pub chat_id: String,
    /// When the message was created, when the store knows.
    #[serde(with = "utc_datetime::option")]
    pub created_at: Option<DateTime<Utc>>,
    /// Cosine similarity to the query, in `[0, 1]`: what the floor is
    /// applied to.
    pub similarity: f64,
    /// The ranking score, after the recency blend; equal to `similarity`
    /// when the blend is off.
    pub score: f64,
}

/// The arguments of [`SupportsChatMemory::index`].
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

/// The arguments of [`SupportsChatMemory::search`].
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

/// What a person said before, kept per person: what
/// [`AiChatPipeline`](crate::genai::AiChatPipeline) recalls from and writes
/// to. `PgChatMemory` is one, with the feature `db`.
///
/// An implementation reads and writes only what belongs to the `user_id` it
/// is given.
pub trait SupportsChatMemory: Send + Sync {
    /// The messages of the user closest to the query, best first.
    fn search<'a>(&'a self, search: MemorySearch<'a>) -> GenAiFuture<'a, Vec<MemoryHit>>;

    /// Keep one message. `false` when it was not worth keeping.
    fn index<'a>(&'a self, message: MemoryMessage<'a>) -> GenAiFuture<'a, bool>;
}

/// A nearest neighbor before the floor and the recency blend: Python's
/// `_MemoryCandidate`.
#[derive(Debug, Clone, PartialEq)]
pub struct MemoryCandidate {
    /// The message text.
    pub content: String,
    /// The stored role.
    pub role: String,
    /// The stored chat id.
    pub chat_id: String,
    /// The stored creation instant.
    pub created_at: Option<DateTime<Utc>>,
    /// Cosine distance to the query (`1 - cosine`).
    pub distance: f64,
}

/// How [`rank_hits`] orders the candidates. The defaults are those of the
/// Python memories.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RankOptions {
    /// Lowest raw similarity kept.
    pub floor: f64,
    /// Most hits returned.
    pub top_k: usize,
    /// Weight of the recency blend, in `[0, 1]`; `0` turns it off.
    pub recency_weight: f64,
    /// Age, in days, at which the decay halves; `0` turns the blend off.
    pub recency_halflife_days: f64,
}

impl Default for RankOptions {
    fn default() -> Self {
        Self {
            floor: 0.55,
            top_k: 5,
            recency_weight: 0.5,
            recency_halflife_days: 14.0,
        }
    }
}

/// Apply the similarity floor, blend in recency, keep the best
/// [`top_k`](RankOptions::top_k): Python's `_rank_hits`.
///
/// The floor reads the raw similarity, so freshness never lifts an unrelated
/// message above it. The score is
/// `(1 - weight) * similarity + weight * similarity * 0.5^(age / halflife)`.
/// A message without a date, or dated after `now`, counts as new.
#[must_use]
pub fn rank_hits(
    candidates: impl IntoIterator<Item = MemoryCandidate>,
    options: RankOptions,
    now: DateTime<Utc>,
) -> Vec<MemoryHit> {
    let weight: f64 = options.recency_weight;
    let mut hits: Vec<MemoryHit> = candidates
        .into_iter()
        .filter_map(|candidate| {
            let similarity: f64 = (1.0 - candidate.distance).clamp(0.0, 1.0);
            if similarity < options.floor {
                return None;
            }
            let score: f64 = if weight > 0.0 && options.recency_halflife_days > 0.0 {
                let decay: f64 =
                    recency_decay(candidate.created_at, options.recency_halflife_days, now);
                (1.0 - weight) * similarity + weight * similarity * decay
            } else {
                similarity
            };
            Some(MemoryHit {
                content: candidate.content.trim().to_owned(),
                role: candidate.role.trim().to_owned(),
                chat_id: candidate.chat_id.trim().to_owned(),
                created_at: candidate.created_at,
                similarity,
                score,
            })
        })
        .collect();
    hits.sort_by(|left, right| descending(left.score, right.score));
    hits.truncate(options.top_k);
    hits
}

/// `0.5 ** (age_days / halflife_days)`, `1.0` without a date.
#[expect(
    clippy::cast_precision_loss,
    reason = "Python's timedelta.total_seconds divides the same integer"
)]
fn recency_decay(created_at: Option<DateTime<Utc>>, halflife_days: f64, now: DateTime<Utc>) -> f64 {
    let Some(created_at) = created_at else {
        return 1.0;
    };
    let microseconds: i64 = now.timestamp_micros() - created_at.timestamp_micros();
    let age_seconds: f64 = (microseconds as f64 / 1e6).max(0.0);
    0.5_f64.powf(age_seconds / SECONDS_PER_DAY / halflife_days)
}
