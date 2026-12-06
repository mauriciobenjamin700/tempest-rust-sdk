//! Business logic for comments and ratings: the port of
//! `tempest_fastapi_sdk.reviews.service`.

use indexmap::IndexMap;
use sea_orm::sea_query::ValueType;
use sea_orm::{
    ActiveModelBehavior, ActiveModelTrait, ConnectionTrait, DatabaseConnection,
    DatabaseTransaction, DbErr, IntoActiveModel, TransactionTrait,
};
use serde_json::{Map, Value, json};
use uuid::Uuid;

use super::models::{BaseCommentModel, BaseRatingModel};
use super::schemas::{CommentResponseSchema, RatingAggregateSchema, RatingResponseSchema};
use crate::db::model::{read_column, set_column};
use crate::db::{BaseRepository, Filters, GetOptions, ListOptions, PaginateOptions, TempestModel};
use crate::exceptions::AppError;
use crate::schemas::BasePaginationSchema;

/// The star values every aggregate reports, even with no rating.
const STAR_VALUES: [i64; 6] = [0, 1, 2, 3, 4, 5];

/// Options of [`ReviewService::add_comment`]: Python's keyword arguments.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AddCommentOptions {
    /// Parent comment for a reply.
    pub parent_id: Option<Uuid>,
}

/// Options of [`ReviewService::list_comments`]: Python's keyword
/// arguments.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ListCommentsOptions {
    /// 1-indexed page number. Default 1.
    pub page: i64,
    /// Comments per page. Default 20.
    pub page_size: i64,
    /// Oldest first when `true` (the default).
    pub ascending: bool,
}

impl Default for ListCommentsOptions {
    fn default() -> Self {
        Self {
            page: 1,
            page_size: 20,
            ascending: true,
        }
    }
}

/// A column every `#[model(..., comment)]` / `#[model(..., rating)]` table
/// has; a table that implements the marker trait by hand without it is a
/// `500`.
fn column<E: TempestModel, T: ValueType>(row: &E::Model, name: &str) -> Result<T, AppError> {
    read_column::<E, T>(row, name).ok_or_else(|| {
        AppError::from(DbErr::Custom(format!(
            "{} has no readable column {name}",
            E::MODEL_NAME
        )))
    })
}

/// The `(target_type, target_id)` filters, plus `user_id` when given.
fn target_filters(target_type: &str, target_id: Uuid, user_id: Option<Uuid>) -> Filters {
    let mut filters: Map<String, Value> = Map::new();
    filters.insert("target_type".to_owned(), json!(target_type));
    filters.insert("target_id".to_owned(), json!(target_id.to_string()));
    if let Some(user_id) = user_id {
        filters.insert("user_id".to_owned(), json!(user_id.to_string()));
    }
    filters
}

/// Post comments and manage per-user star ratings on any target.
///
/// Holds one repository per table; build it per request on the pool
/// ([`BaseRepository::owned`]) or on a transaction.
#[derive(Debug)]
pub struct ReviewService<'c, Cm, Rm, C = DatabaseConnection>
where
    Cm: BaseCommentModel,
    Rm: BaseRatingModel,
{
    /// Repository of the comment table.
    pub comments: BaseRepository<'c, Cm, C>,
    /// Repository of the rating table.
    pub ratings: BaseRepository<'c, Rm, C>,
}

impl<'c, Cm, Rm, C> ReviewService<'c, Cm, Rm, C>
where
    Cm: BaseCommentModel,
    Cm::Model: IntoActiveModel<Cm::ActiveModel> + Send + Sync,
    Cm::ActiveModel: ActiveModelTrait<Entity = Cm> + ActiveModelBehavior + Send,
    Rm: BaseRatingModel,
    Rm::Model: IntoActiveModel<Rm::ActiveModel> + Send + Sync,
    Rm::ActiveModel: ActiveModelTrait<Entity = Rm> + ActiveModelBehavior + Send,
    C: ConnectionTrait + TransactionTrait<Transaction = DatabaseTransaction>,
{
    /// A service over the two repositories.
    #[must_use]
    pub const fn new(
        comments: BaseRepository<'c, Cm, C>,
        ratings: BaseRepository<'c, Rm, C>,
    ) -> Self {
        Self { comments, ratings }
    }

    /// Post a comment on a target.
    ///
    /// # Errors
    ///
    /// The repository's create errors.
    pub async fn add_comment(
        &self,
        target_type: &str,
        target_id: Uuid,
        author_id: Uuid,
        body: &str,
        options: AddCommentOptions,
    ) -> Result<CommentResponseSchema, AppError> {
        let mut row: Cm::ActiveModel = Cm::ActiveModel::default();
        set_column::<Cm, _>(&mut row, "target_type", target_type);
        set_column::<Cm, _>(&mut row, "target_id", target_id);
        set_column::<Cm, _>(&mut row, "author_id", author_id);
        set_column::<Cm, _>(&mut row, "body", body);
        set_column::<Cm, _>(&mut row, "parent_id", options.parent_id);
        comment_response::<Cm>(&self.comments.add(row).await?)
    }

    /// One offset page of a target's comments, by `created_at`.
    ///
    /// # Errors
    ///
    /// The repository's pagination errors (`PAGE_SIZE_TOO_LARGE` past its
    /// `max_page_size`).
    pub async fn list_comments(
        &self,
        target_type: &str,
        target_id: Uuid,
        options: ListCommentsOptions,
    ) -> Result<BasePaginationSchema<CommentResponseSchema>, AppError> {
        let page = self
            .comments
            .paginate(
                &target_filters(target_type, target_id, None),
                PaginateOptions {
                    order_by: Some("created_at".to_owned()),
                    page: options.page,
                    page_size: options.page_size,
                    ascending: options.ascending,
                    where_: None,
                },
            )
            .await?;
        Ok(BasePaginationSchema {
            items: page
                .items
                .iter()
                .map(comment_response::<Cm>)
                .collect::<Result<Vec<CommentResponseSchema>, AppError>>()?,
            total: page.total,
            page: page.page,
            page_size: page.page_size,
            pages: page.pages,
        })
    }

    /// Set a user's star rating for a target, one vote per user: the
    /// existing row's `stars` is updated, otherwise a row is created.
    ///
    /// # Errors
    ///
    /// The repository's read and write errors.
    pub async fn rate(
        &self,
        target_type: &str,
        target_id: Uuid,
        user_id: Uuid,
        stars: i16,
    ) -> Result<RatingResponseSchema, AppError> {
        let existing: Option<Rm::Model> = self
            .ratings
            .get_or_none(
                &target_filters(target_type, target_id, Some(user_id)),
                GetOptions::default(),
            )
            .await?;
        if let Some(existing) = existing {
            let mut row: Rm::ActiveModel = existing.into_active_model();
            set_column::<Rm, _>(&mut row, "stars", stars);
            return rating_response::<Rm>(&self.ratings.update(row).await?);
        }
        let mut row: Rm::ActiveModel = Rm::ActiveModel::default();
        set_column::<Rm, _>(&mut row, "target_type", target_type);
        set_column::<Rm, _>(&mut row, "target_id", target_id);
        set_column::<Rm, _>(&mut row, "user_id", user_id);
        set_column::<Rm, _>(&mut row, "stars", stars);
        rating_response::<Rm>(&self.ratings.add(row).await?)
    }

    /// A user's rating for a target, or `None` when they have not rated it.
    ///
    /// # Errors
    ///
    /// The repository's read errors.
    pub async fn get_user_rating(
        &self,
        target_type: &str,
        target_id: Uuid,
        user_id: Uuid,
    ) -> Result<Option<RatingResponseSchema>, AppError> {
        self.ratings
            .get_or_none(
                &target_filters(target_type, target_id, Some(user_id)),
                GetOptions::default(),
            )
            .await?
            .as_ref()
            .map(rating_response::<Rm>)
            .transpose()
    }

    /// Average, count and per-star distribution for a target; `average` is
    /// `0.0` and every bucket `0` when there are no ratings.
    ///
    /// # Errors
    ///
    /// The repository's read errors.
    #[expect(
        clippy::cast_precision_loss,
        reason = "Python's int / int true division over counts far below 2^53"
    )]
    pub async fn aggregate(
        &self,
        target_type: &str,
        target_id: Uuid,
    ) -> Result<RatingAggregateSchema, AppError> {
        let rows: Vec<Rm::Model> = self
            .ratings
            .list(
                &target_filters(target_type, target_id, None),
                ListOptions::default(),
            )
            .await?;
        let mut distribution: IndexMap<i64, i64> =
            STAR_VALUES.iter().map(|&stars| (stars, 0)).collect();
        let mut total: i64 = 0;
        for row in &rows {
            let stars: i64 = i64::from(column::<Rm, i16>(row, "stars")?);
            *distribution.entry(stars).or_insert(0) += 1;
            total += stars;
        }
        let count: i64 = <i64 as TryFrom<usize>>::try_from(rows.len()).unwrap_or(i64::MAX);
        let average: f64 = if count == 0 {
            0.0
        } else {
            total as f64 / count as f64
        };
        Ok(RatingAggregateSchema {
            target_type: target_type.to_owned(),
            target_id,
            average,
            count,
            distribution,
        })
    }
}

/// A comment row as its response schema.
fn comment_response<Cm: BaseCommentModel>(
    row: &Cm::Model,
) -> Result<CommentResponseSchema, AppError> {
    Ok(CommentResponseSchema {
        id: column::<Cm, Uuid>(row, "id")?,
        target_type: column::<Cm, String>(row, "target_type")?,
        target_id: column::<Cm, Uuid>(row, "target_id")?,
        author_id: column::<Cm, Uuid>(row, "author_id")?,
        body: column::<Cm, String>(row, "body")?,
        parent_id: read_column::<Cm, Uuid>(row, "parent_id"),
        created_at: column::<Cm, _>(row, "created_at")?,
    })
}

/// A rating row as its response schema.
fn rating_response<Rm: BaseRatingModel>(row: &Rm::Model) -> Result<RatingResponseSchema, AppError> {
    Ok(RatingResponseSchema {
        id: column::<Rm, Uuid>(row, "id")?,
        target_type: column::<Rm, String>(row, "target_type")?,
        target_id: column::<Rm, Uuid>(row, "target_id")?,
        user_id: column::<Rm, Uuid>(row, "user_id")?,
        stars: column::<Rm, i16>(row, "stars")?,
        created_at: column::<Rm, _>(row, "created_at")?,
    })
}
