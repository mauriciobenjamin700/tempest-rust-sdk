//! The comment and rating tables: the port of
//! `tempest_fastapi_sdk.reviews.models`.
//!
//! The service declares each one with `#[model]` and picks the table name,
//! as it subclasses the abstract Python models:
//!
//! - `comment` adds `target_type` (`VARCHAR(64)`), `target_id`,
//!   `author_id`, `body` (`TEXT`) and `parent_id`, every one but `body`
//!   indexed ([`BaseCommentModel`]);
//! - `rating` adds `target_type`, `target_id`, `user_id` and `stars`
//!   (`SMALLINT`) ([`BaseRatingModel`]).
//!
//! Python's `make_comment_model` / `make_rating_model` build the concrete
//! class at runtime with the user foreign key (`ON DELETE CASCADE`); a Rust
//! entity is a type, so the service declares the `Relation` itself.

use sea_orm::sea_query::{Index, IndexCreateStatement};

use crate::db::TempestModel;
use crate::db::repository::column_named;

/// A comment on a polymorphic target, with optional threading:
/// `BaseCommentModel`. Implemented by `#[model(..., comment)]`.
pub trait BaseCommentModel: TempestModel {}

/// A 0-to-5-star rating of a polymorphic target, one per user:
/// `BaseRatingModel`. Implemented by `#[model(..., rating)]`.
pub trait BaseRatingModel: TempestModel {}

/// The name `make_rating_model` gives the unique constraint.
pub const RATING_UNIQUE_CONSTRAINT: &str = "uq_rating_target_user";

/// The `UNIQUE (target_type, target_id, user_id)` of `make_rating_model`,
/// named [`RATING_UNIQUE_CONSTRAINT`].
///
/// A `SeaORM` column takes one `unique_key`, so the composite constraint
/// is created next to the table. Without it two concurrent first ratings
/// by the same user both insert.
#[must_use]
pub fn rating_unique_index<E: BaseRatingModel>() -> IndexCreateStatement {
    let mut index: IndexCreateStatement = Index::create();
    index
        .name(RATING_UNIQUE_CONSTRAINT)
        .table(E::default())
        .unique();
    for name in ["target_type", "target_id", "user_id"] {
        if let Some(column) = column_named::<E>(name) {
            index.col(column);
        }
    }
    index
}
