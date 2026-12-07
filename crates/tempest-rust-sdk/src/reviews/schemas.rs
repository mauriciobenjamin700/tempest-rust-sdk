//! Request and response bodies: the port of
//! `tempest_fastapi_sdk.reviews.schemas`.

use chrono::{DateTime, Utc};
use indexmap::IndexMap;
use serde::Serialize;
use uuid::Uuid;

use crate::schemas::utc_datetime;

/// Payload to post a comment.
#[derive(Debug, Clone, PartialEq, Eq, crate::Schema)]
pub struct CommentCreateSchema {
    /// The comment text, trimmed and non-empty (`NonEmptyStrField`).
    #[schema(min_length = 1)]
    pub body: String,
    /// Parent comment id for a threaded reply.
    pub parent_id: Option<Uuid>,
}

/// A comment as returned to clients.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CommentResponseSchema {
    /// The comment id.
    pub id: Uuid,
    /// The kind of target.
    pub target_type: String,
    /// The target id.
    pub target_id: Uuid,
    /// The comment author.
    pub author_id: Uuid,
    /// The comment text.
    pub body: String,
    /// Parent comment id, if a reply.
    pub parent_id: Option<Uuid>,
    /// When the comment was posted.
    #[serde(with = "utc_datetime")]
    pub created_at: DateTime<Utc>,
}

/// Payload to rate a target.
#[derive(Debug, Clone, PartialEq, Eq, crate::Schema)]
pub struct RatingCreateSchema {
    /// The score, an integer in `0..=5` (`RatingField`).
    #[schema(ge = 0, le = 5)]
    pub stars: i64,
}

/// A rating as returned to clients.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RatingResponseSchema {
    /// The rating id.
    pub id: Uuid,
    /// The kind of target.
    pub target_type: String,
    /// The target id.
    pub target_id: Uuid,
    /// The rating user.
    pub user_id: Uuid,
    /// The score.
    pub stars: i16,
    /// When the rating was created.
    #[serde(with = "utc_datetime")]
    pub created_at: DateTime<Utc>,
}

/// Aggregated rating statistics for one target.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RatingAggregateSchema {
    /// The kind of target.
    pub target_type: String,
    /// The target id.
    pub target_id: Uuid,
    /// Mean star score; `0.0` when there are no ratings.
    pub average: f64,
    /// Number of ratings.
    pub count: i64,
    /// Ratings per star value: `0..=5` always, in order, then any other
    /// value a row holds, in the order first seen.
    pub distribution: IndexMap<i64, i64>,
}
