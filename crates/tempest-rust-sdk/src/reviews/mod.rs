//! Comments and 0-to-5-star ratings on any target: the port of
//! `tempest_fastapi_sdk.reviews`.
//!
//! A comment or rating points at any target through a `(target_type,
//! target_id)` pair (`"product"` and a product id, `"post"` and a post id),
//! so one pair of tables serves every reviewable entity without a foreign
//! key per type.
//!
//! - The tables are the service's, declared with `#[model(..., comment)]`
//!   and `#[model(..., rating)]` ([`BaseCommentModel`],
//!   [`BaseRatingModel`]); the author / user foreign key is a `Relation` of
//!   the service, and [`rating_unique_index`] is the one-vote-per-user
//!   constraint.
//! - [`ReviewService`] posts and pages threaded comments, rates with one
//!   vote per user (re-rating updates the row) and aggregates.
//! - [`make_reviews_router`] (feature `api`) mounts the four endpoints.

mod models;
#[cfg(feature = "api")]
mod router;
mod schemas;
mod service;

pub use models::{
    BaseCommentModel, BaseRatingModel, RATING_UNIQUE_CONSTRAINT, rating_unique_index,
};
#[cfg(feature = "api")]
pub use router::{
    ReviewServiceFactory, ReviewsCurrentUserId, ReviewsRouterOptions, make_reviews_router,
};
pub use schemas::{
    CommentCreateSchema, CommentResponseSchema, RatingAggregateSchema, RatingCreateSchema,
    RatingResponseSchema,
};
pub use service::{AddCommentOptions, ListCommentsOptions, ReviewService};
