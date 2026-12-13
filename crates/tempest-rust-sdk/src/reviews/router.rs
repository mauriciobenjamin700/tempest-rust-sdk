//! [`make_reviews_router`]: the opt-in endpoints of the reviews module,
//! Python's `tempest_fastapi_sdk.reviews.router`.

use std::sync::Arc;

use axum::Router;
use axum::body::Bytes;
use axum::extract::{FromRequestParts, Path, RawQuery, State};
use axum::http::request::Parts;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use sea_orm::{ActiveModelBehavior, ActiveModelTrait, IntoActiveModel};
use serde::Serialize;
use serde_json::Value;
use uuid::Uuid;

use super::models::{BaseCommentModel, BaseRatingModel};
use super::schemas::{CommentCreateSchema, RatingCreateSchema};
use super::service::{AddCommentOptions, ListCommentsOptions, ReviewService};
use crate::api::RequestValidationError;
use crate::api::extract::{body_value, reject};
use crate::core::BoxFuture;
use crate::exceptions::AppError;
use crate::schemas::input::{Schema, parse_input, parse_query};
use crate::schemas::{Loc, ValidateError, ValidationErrorItem};

/// Builds the request's [`ReviewService`] on the pool: Python's
/// `service_factory` over the `session_factory` session.
pub type ReviewServiceFactory<Cm, Rm> =
    Arc<dyn Fn() -> ReviewService<'static, Cm, Rm> + Send + Sync>;

/// Resolves the authenticated caller of a write: Python's
/// `current_user_id` dependency.
///
/// Runs before the path, query and body are validated, as a FastAPI
/// dependency does; an `Err` (a `401`) is answered as is. Clone what the
/// future needs out of the request parts: it must be `'static`.
pub type ReviewsCurrentUserId =
    Arc<dyn Fn(&Parts) -> BoxFuture<'static, Result<Uuid, AppError>> + Send + Sync>;

/// The keyword arguments of [`make_reviews_router`].
///
/// Python's `tags` and `docs_locale` document the routes in OpenAPI; the
/// Rust router is not documented there yet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReviewsRouterOptions {
    /// URL prefix. Default `"/api/reviews"`.
    pub prefix: String,
}

impl Default for ReviewsRouterOptions {
    fn default() -> Self {
        Self {
            prefix: "/api/reviews".to_owned(),
        }
    }
}

/// The query of `GET .../comments`.
#[derive(crate::Schema)]
struct CommentsQuery {
    /// 1-indexed page number.
    #[schema(default = 1, ge = 1)]
    page: i64,
    /// Comments per page.
    #[schema(default = 20, ge = 1, le = 100)]
    page_size: i64,
}

/// What the router holds.
struct ReviewsState<Cm: BaseCommentModel, Rm: BaseRatingModel> {
    /// Builds the service per request.
    service_factory: ReviewServiceFactory<Cm, Rm>,
    /// Resolves the caller of a write.
    current_user_id: ReviewsCurrentUserId,
}

/// The shared state of the routes.
type Shared<Cm, Rm> = Arc<ReviewsState<Cm, Rm>>;

/// The caller of a write, resolved before anything is validated.
struct Caller(Uuid);

impl<Cm: BaseCommentModel, Rm: BaseRatingModel> FromRequestParts<Shared<Cm, Rm>> for Caller {
    type Rejection = Response;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &Shared<Cm, Rm>,
    ) -> Result<Self, Self::Rejection> {
        (state.current_user_id)(parts)
            .await
            .map(Self)
            .map_err(IntoResponse::into_response)
    }
}

/// Both values, or FastAPI's `422` listing the items of both failures in
/// order (path first).
fn both<A, B>(
    first: Result<A, ValidateError>,
    second: Result<B, ValidateError>,
) -> Result<(A, B), Response> {
    match (first, second) {
        (Ok(first), Ok(second)) => Ok((first, second)),
        (first, second) => {
            let mut errors: Vec<ValidationErrorItem> = Vec::new();
            for error in [first.err(), second.err()].into_iter().flatten() {
                match error {
                    ValidateError::Fields(items) => errors.extend(items),
                    app @ ValidateError::App(_) => return Err(reject(app)),
                }
            }
            Err(RequestValidationError { errors }.into_response())
        }
    }
}

/// The target id, validated as FastAPI validates a `UUID` path parameter.
fn target_id(raw: String) -> Result<Uuid, ValidateError> {
    parse_input::<Uuid>(
        &Value::String(raw),
        &[Loc::from("path"), Loc::from("target_id")],
    )
}

/// The JSON body, validated into `T` with `loc` under `body`.
fn body<T: Schema>(headers: &HeaderMap, bytes: &Bytes) -> Result<T, ValidateError> {
    let value: Value = body_value(headers, bytes)?;
    parse_input::<T>(&value, &[Loc::from("body")])
}

/// Answer `value` as JSON with `status`.
fn json<T: Serialize>(status: StatusCode, value: Result<T, AppError>) -> Response {
    match value {
        Ok(value) => (status, axum::Json(value)).into_response(),
        Err(error) => error.into_response(),
    }
}

/// `POST {prefix}/{target_type}/{target_id}/comments`: post a comment as
/// the caller, `201`.
async fn add_comment<Cm, Rm>(
    State(state): State<Shared<Cm, Rm>>,
    Path((target_type, raw_id)): Path<(String, String)>,
    Caller(author_id): Caller,
    headers: HeaderMap,
    bytes: Bytes,
) -> Response
where
    Cm: BaseCommentModel,
    Cm::Model: IntoActiveModel<Cm::ActiveModel> + Send + Sync,
    Cm::ActiveModel: ActiveModelTrait<Entity = Cm> + ActiveModelBehavior + Send,
    Rm: BaseRatingModel,
    Rm::Model: IntoActiveModel<Rm::ActiveModel> + Send + Sync,
    Rm::ActiveModel: ActiveModelTrait<Entity = Rm> + ActiveModelBehavior + Send,
{
    let (target_id, payload) = match both(
        target_id(raw_id),
        body::<CommentCreateSchema>(&headers, &bytes),
    ) {
        Ok(valid) => valid,
        Err(response) => return response,
    };
    let options: AddCommentOptions = AddCommentOptions {
        parent_id: payload.parent_id,
    };
    json(
        StatusCode::CREATED,
        (state.service_factory)()
            .add_comment(&target_type, target_id, author_id, &payload.body, options)
            .await,
    )
}

/// `GET {prefix}/{target_type}/{target_id}/comments`: page the comments,
/// oldest first.
async fn list_comments<Cm, Rm>(
    State(state): State<Shared<Cm, Rm>>,
    Path((target_type, raw_id)): Path<(String, String)>,
    RawQuery(query): RawQuery,
) -> Response
where
    Cm: BaseCommentModel,
    Cm::Model: IntoActiveModel<Cm::ActiveModel> + Send + Sync,
    Cm::ActiveModel: ActiveModelTrait<Entity = Cm> + ActiveModelBehavior + Send,
    Rm: BaseRatingModel,
    Rm::Model: IntoActiveModel<Rm::ActiveModel> + Send + Sync,
    Rm::ActiveModel: ActiveModelTrait<Entity = Rm> + ActiveModelBehavior + Send,
{
    let (target_id, query) = match both(
        target_id(raw_id),
        parse_query::<CommentsQuery>(query.as_deref()),
    ) {
        Ok(valid) => valid,
        Err(response) => return response,
    };
    let options: ListCommentsOptions = ListCommentsOptions {
        page: query.page,
        page_size: query.page_size,
        ascending: true,
    };
    json(
        StatusCode::OK,
        (state.service_factory)()
            .list_comments(&target_type, target_id, options)
            .await,
    )
}

/// `POST {prefix}/{target_type}/{target_id}/rating`: set the caller's
/// rating (upsert).
async fn rate<Cm, Rm>(
    State(state): State<Shared<Cm, Rm>>,
    Path((target_type, raw_id)): Path<(String, String)>,
    Caller(user_id): Caller,
    headers: HeaderMap,
    bytes: Bytes,
) -> Response
where
    Cm: BaseCommentModel,
    Cm::Model: IntoActiveModel<Cm::ActiveModel> + Send + Sync,
    Cm::ActiveModel: ActiveModelTrait<Entity = Cm> + ActiveModelBehavior + Send,
    Rm: BaseRatingModel,
    Rm::Model: IntoActiveModel<Rm::ActiveModel> + Send + Sync,
    Rm::ActiveModel: ActiveModelTrait<Entity = Rm> + ActiveModelBehavior + Send,
{
    let (target_id, payload) = match both(
        target_id(raw_id),
        body::<RatingCreateSchema>(&headers, &bytes),
    ) {
        Ok(valid) => valid,
        Err(response) => return response,
    };
    let stars: i16 = i16::try_from(payload.stars).unwrap_or_default();
    json(
        StatusCode::OK,
        (state.service_factory)()
            .rate(&target_type, target_id, user_id, stars)
            .await,
    )
}

/// `GET {prefix}/{target_type}/{target_id}`: the rating aggregate.
async fn aggregate<Cm, Rm>(
    State(state): State<Shared<Cm, Rm>>,
    Path((target_type, raw_id)): Path<(String, String)>,
) -> Response
where
    Cm: BaseCommentModel,
    Cm::Model: IntoActiveModel<Cm::ActiveModel> + Send + Sync,
    Cm::ActiveModel: ActiveModelTrait<Entity = Cm> + ActiveModelBehavior + Send,
    Rm: BaseRatingModel,
    Rm::Model: IntoActiveModel<Rm::ActiveModel> + Send + Sync,
    Rm::ActiveModel: ActiveModelTrait<Entity = Rm> + ActiveModelBehavior + Send,
{
    let target_id: Uuid = match target_id(raw_id) {
        Ok(target_id) => target_id,
        Err(error) => return reject(error),
    };
    json(
        StatusCode::OK,
        (state.service_factory)()
            .aggregate(&target_type, target_id)
            .await,
    )
}

/// Build the reviews router.
///
/// Endpoints (writes need `current_user_id`):
///
/// - `POST {prefix}/{target_type}/{target_id}/comments`: post a comment as
///   the caller, `201`;
/// - `GET {prefix}/{target_type}/{target_id}/comments`: page the comments,
///   oldest first (`page`, `page_size`);
/// - `POST {prefix}/{target_type}/{target_id}/rating`: set the caller's
///   0-5 star rating (upsert);
/// - `GET {prefix}/{target_type}/{target_id}`: the rating aggregate.
///
/// A write resolves the caller first, so an anonymous one gets the `401`
/// even when the rest of the request is invalid; then every error of the
/// path, query and body comes back in one `422`, as FastAPI answers.
///
/// ```
/// use std::sync::Arc;
///
/// use sea_orm::DatabaseConnection;
/// use tempest_rust_sdk::UnauthorizedException;
/// use tempest_rust_sdk::db::{BaseRepository, model};
/// use tempest_rust_sdk::reviews::{ReviewService, ReviewsRouterOptions, make_reviews_router};
///
/// mod comment {
///     use sea_orm::entity::prelude::*;
///     use tempest_rust_sdk::db::model;
///
///     #[model(name = "CommentModel", comment)]
///     #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
///     #[sea_orm(table_name = "comments")]
///     pub struct Model {}
///
///     #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
///     pub enum Relation {}
/// }
///
/// mod rating {
///     use sea_orm::entity::prelude::*;
///     use tempest_rust_sdk::db::model;
///
///     #[model(name = "RatingModel", rating)]
///     #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
///     #[sea_orm(table_name = "ratings")]
///     pub struct Model {}
///
///     #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
///     pub enum Relation {}
/// }
///
/// fn routes(db: DatabaseConnection) -> axum::Router {
///     make_reviews_router::<comment::Entity, rating::Entity, ()>(
///         Arc::new(move || {
///             ReviewService::new(BaseRepository::owned(db.clone()), BaseRepository::owned(db.clone()))
///         }),
///         Arc::new(|parts| {
///             let user = parts
///                 .headers
///                 .get("x-user")
///                 .and_then(|value| value.to_str().ok())
///                 .and_then(|value| value.parse().ok());
///             Box::pin(async move { user.ok_or_else(|| UnauthorizedException::default().into()) })
///         }),
///         &ReviewsRouterOptions::default(),
///     )
/// }
/// ```
pub fn make_reviews_router<Cm, Rm, S>(
    service_factory: ReviewServiceFactory<Cm, Rm>,
    current_user_id: ReviewsCurrentUserId,
    options: &ReviewsRouterOptions,
) -> Router<S>
where
    S: Clone + Send + Sync + 'static,
    Cm: BaseCommentModel,
    Cm::Model: IntoActiveModel<Cm::ActiveModel> + Send + Sync,
    Cm::ActiveModel: ActiveModelTrait<Entity = Cm> + ActiveModelBehavior + Send,
    Rm: BaseRatingModel,
    Rm::Model: IntoActiveModel<Rm::ActiveModel> + Send + Sync,
    Rm::ActiveModel: ActiveModelTrait<Entity = Rm> + ActiveModelBehavior + Send,
{
    let state: Shared<Cm, Rm> = Arc::new(ReviewsState {
        service_factory,
        current_user_id,
    });
    let prefix: &str = options.prefix.trim_end_matches('/');
    Router::new()
        .route(
            &format!("{prefix}/{{target_type}}/{{target_id}}/comments"),
            post(add_comment::<Cm, Rm>).get(list_comments::<Cm, Rm>),
        )
        .route(
            &format!("{prefix}/{{target_type}}/{{target_id}}/rating"),
            post(rate::<Cm, Rm>),
        )
        .route(
            &format!("{prefix}/{{target_type}}/{{target_id}}"),
            get(aggregate::<Cm, Rm>),
        )
        .with_state(state)
}
