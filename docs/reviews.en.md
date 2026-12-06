# Reviews: comments and stars

`tempest_rust_sdk::reviews` ports `tempest_fastapi_sdk.reviews` from 0.385.0:
threaded comments and 0-to-5-star ratings on **any** target, one vote per
user, and the aggregate a "4.3 ★ (128 reviews)" widget shows.

```toml
[dependencies]
tempest-rust-sdk = { version = "0.0.0", features = ["sqlite", "api"] }
```

The service needs `db`; the router, `api` as well.

## Polymorphic target

A comment or rating points at its target through the `(target_type,
target_id)` pair: `"product"` and the product id, `"post"` and the post id.
One table of each serves every reviewable type, without a foreign key per
type.

## The tables

The tables are the service's, as in Python (which subclasses the abstract
models). `#[model(..., comment)]` adds `target_type` (`VARCHAR(64)`),
`target_id`, `author_id`, `body` (`TEXT`) and `parent_id`;
`#[model(..., rating)]` adds `target_type`, `target_id`, `user_id` and
`stars` (`SMALLINT`). The indexes are Python's.

```rust
mod comment {
    use sea_orm::entity::prelude::*;
    use tempest_rust_sdk::db::model;

    #[model(name = "CommentModel", comment)]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "comments")]
    pub struct Model {}

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

mod rating {
    use sea_orm::entity::prelude::*;
    use tempest_rust_sdk::db::model;

    #[model(name = "RatingModel", rating)]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "ratings")]
    pub struct Model {}

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

use sea_orm::sea_query::SqliteQueryBuilder;
use tempest_rust_sdk::reviews::rating_unique_index;

let unique = rating_unique_index::<rating::Entity>().to_string(SqliteQueryBuilder);
assert_eq!(
    unique,
    r#"CREATE UNIQUE INDEX "uq_rating_target_user" ON "ratings" ("target_type", "target_id", "user_id")"#
);
```

!!! note "The unique index goes with the table"
    `rating_unique_index` is the `uq_rating_target_user` constraint of
    `make_rating_model`: one user, one rating per target. A SeaORM column
    takes a single `unique_key`, so the composite index goes in the
    migration, next to the `CREATE TABLE`.

The author and rater foreign key (`ON DELETE CASCADE` in Python's
`make_*_model`) is a `Relation` of the service: the `author_id` and
`user_id` columns already exist, they only need to point at the user table.

## The service

`ReviewService` joins the two repositories. Build one per request on the
pool (`BaseRepository::owned`) or on a transaction.

```rust
# mod comment {
#     use sea_orm::entity::prelude::*;
#     #[tempest_rust_sdk::db::model(name = "CommentModel", comment)]
#     #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#     #[sea_orm(table_name = "comments")]
#     pub struct Model {}
#     #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
#     pub enum Relation {}
# }
# mod rating {
#     use sea_orm::entity::prelude::*;
#     #[tempest_rust_sdk::db::model(name = "RatingModel", rating)]
#     #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#     #[sea_orm(table_name = "ratings")]
#     pub struct Model {}
#     #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
#     pub enum Relation {}
# }
use sea_orm::{ConnectionTrait, DatabaseConnection, DbBackend, Schema};
use tempest_rust_sdk::db::{AsyncDatabaseManager, BaseRepository, DatabaseOptions};
use tempest_rust_sdk::reviews::{AddCommentOptions, ListCommentsOptions, ReviewService};
use uuid::Uuid;

# tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(async {
let manager = AsyncDatabaseManager::new("sqlite+aiosqlite:///:memory:", DatabaseOptions::default());
manager.connect().await.unwrap();
let db: DatabaseConnection = manager.connection().unwrap();
let schema = Schema::new(DbBackend::Sqlite);
db.execute(&schema.create_table_from_entity(comment::Entity)).await.unwrap();
db.execute(&schema.create_table_from_entity(rating::Entity)).await.unwrap();

let service: ReviewService<'_, comment::Entity, rating::Entity> =
    ReviewService::new(BaseRepository::owned(db.clone()), BaseRepository::owned(db.clone()));
let (product, ana, bia) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());

let first = service
    .add_comment("product", product, ana, "Great", AddCommentOptions::default())
    .await
    .unwrap();
service
    .add_comment("product", product, bia, "Agreed", AddCommentOptions { parent_id: Some(first.id) })
    .await
    .unwrap();
let page = service
    .list_comments("product", product, ListCommentsOptions::default())
    .await
    .unwrap();
assert_eq!(page.total, 2);

service.rate("product", product, ana, 4).await.unwrap();
service.rate("product", product, ana, 2).await.unwrap();
service.rate("product", product, bia, 5).await.unwrap();
let aggregate = service.aggregate("product", product).await.unwrap();
assert_eq!((aggregate.count, aggregate.average), (2, 3.5));
assert_eq!(aggregate.distribution[&2], 1);
# });
```

`rate` is an upsert: Ana's second rating updated the first. The aggregate
always carries the keys `0` to `5`, in order, and `average` is `0.0` without
ratings.

## The router

`make_reviews_router` mounts Python's four routes under `/api/reviews`:

| Method | Path | Answer |
| --- | --- | --- |
| `POST` | `/{target_type}/{target_id}/comments` | `201`, the comment (the caller is the author) |
| `GET` | `/{target_type}/{target_id}/comments` | a page (`page`, `page_size`), oldest first |
| `POST` | `/{target_type}/{target_id}/rating` | the caller's rating (upsert) |
| `GET` | `/{target_type}/{target_id}` | the aggregate |

You pass how the service is built and how the user is resolved (Python's
`current_user_id`). A write resolves the user before validating, so an
anonymous caller gets the `401` even with an invalid body; then the path,
query and body errors come back together in one `422`, as FastAPI answers.

```rust
# mod comment {
#     use sea_orm::entity::prelude::*;
#     #[tempest_rust_sdk::db::model(name = "CommentModel", comment)]
#     #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#     #[sea_orm(table_name = "comments")]
#     pub struct Model {}
#     #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
#     pub enum Relation {}
# }
# mod rating {
#     use sea_orm::entity::prelude::*;
#     #[tempest_rust_sdk::db::model(name = "RatingModel", rating)]
#     #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#     #[sea_orm(table_name = "ratings")]
#     pub struct Model {}
#     #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
#     pub enum Relation {}
# }
use std::sync::Arc;

use axum::Router;
use sea_orm::DatabaseConnection;
use tempest_rust_sdk::UnauthorizedException;
use tempest_rust_sdk::api::{ExceptionHandlerOptions, register_exception_handlers};
use tempest_rust_sdk::db::BaseRepository;
use tempest_rust_sdk::reviews::{ReviewService, ReviewsRouterOptions, make_reviews_router};
use uuid::Uuid;

fn app(db: DatabaseConnection) -> Router {
    let reviews: Router = make_reviews_router::<comment::Entity, rating::Entity, ()>(
        Arc::new(move || {
            ReviewService::new(BaseRepository::owned(db.clone()), BaseRepository::owned(db.clone()))
        }),
        Arc::new(|parts| {
            let user: Option<Uuid> = parts
                .headers
                .get("x-user")
                .and_then(|value| value.to_str().ok())
                .and_then(|value| value.parse().ok());
            Box::pin(async move { user.ok_or_else(|| UnauthorizedException::default().into()) })
        }),
        &ReviewsRouterOptions::default(),
    );
    register_exception_handlers(reviews, ExceptionHandlerOptions::default())
}
```

In a real service `current_user_id` reads the JWT (`JwtUserAuth`) or the
session, and returns their `401`.

## Differences from Python

- There is no `make_comment_model` / `make_rating_model`: the entity is a
  type, declared with `#[model]`, and the FK is a `Relation`.
- `page_size` below 1: Python answers `500` for `0` (`ZeroDivisionError`)
  and, for a negative one, returns every row on SQLite and `500` on
  PostgreSQL; Rust returns an empty page with `pages` `0`.
- `tags` and `docs_locale` are not ported: the routes are not in the
  OpenAPI document yet.

## Recap

- `#[model(..., comment)]` and `#[model(..., rating)]` create the columns;
  `rating_unique_index` is the one-vote-per-user constraint.
- `ReviewService` comments, pages, rates and aggregates.
- `make_reviews_router` exposes the four routes with FastAPI's errors.
