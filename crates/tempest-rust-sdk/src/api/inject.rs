//! Request-scoped database access and controller injection: the Python
//! `session_dependency` and `Depends(get_controller)`.

use std::convert::Infallible;

use axum::extract::{FromRef, FromRequestParts};
use axum::http::request::Parts;
use sea_orm::{ActiveModelBehavior, ActiveModelTrait, DatabaseConnection, IntoActiveModel};

use crate::controllers::BaseController;
use crate::db::{BaseRepository, TempestModel};
use crate::services::BaseService;

/// The database connection of the request, from the router state.
///
/// The Python `Depends(db.session_dependency)`. The state is the
/// `DatabaseConnection` itself or any state that implements
/// `FromRef<State> for DatabaseConnection`. There is no per-request
/// session to close: the connection is the pool, and each query checks a
/// connection out and returns it. As in Python, nothing is committed for
/// you; group writes with `BaseRepository::transaction`.
///
/// ```
/// use axum::{Router, routing::get};
/// use sea_orm::DatabaseConnection;
/// use tempest_rust_sdk::api::Db;
///
/// async fn ping(Db(db): Db) -> &'static str {
///     if db.ping().await.is_ok() { "up" } else { "down" }
/// }
///
/// fn app(db: DatabaseConnection) -> Router {
///     Router::new().route("/ping", get(ping)).with_state(db)
/// }
/// ```
#[derive(Debug, Clone)]
pub struct Db(pub DatabaseConnection);

impl<S> FromRequestParts<S> for Db
where
    S: Send + Sync,
    DatabaseConnection: FromRef<S>,
{
    type Rejection = Infallible;

    async fn from_request_parts(_parts: &mut Parts, state: &S) -> Result<Self, Self::Rejection> {
        Ok(Self(DatabaseConnection::from_ref(state)))
    }
}

/// A type built from the request's database connection.
///
/// Implement it for a domain controller (or service) and receive it in
/// the handler through [`Inject`]; the route never builds the chain
/// itself. `BaseRepository`, `BaseService` and `BaseController` already
/// implement it, owning the connection.
pub trait FromConnection: Sized {
    /// Build `Self` over `connection`.
    fn from_connection(connection: DatabaseConnection) -> Self;
}

impl<E> FromConnection for BaseRepository<'static, E>
where
    E: TempestModel,
    E::Model: IntoActiveModel<E::ActiveModel> + Send + Sync,
    E::ActiveModel: ActiveModelTrait<Entity = E> + ActiveModelBehavior + Send,
{
    fn from_connection(connection: DatabaseConnection) -> Self {
        Self::owned(connection)
    }
}

impl<E, R> FromConnection for BaseService<'static, E, R>
where
    E: TempestModel,
    E::Model: IntoActiveModel<E::ActiveModel> + Send + Sync,
    E::ActiveModel: ActiveModelTrait<Entity = E> + ActiveModelBehavior + Send,
    R: From<E::Model>,
{
    fn from_connection(connection: DatabaseConnection) -> Self {
        Self::new(BaseRepository::owned(connection))
    }
}

impl<E, R> FromConnection for BaseController<'static, E, R>
where
    E: TempestModel,
    E::Model: IntoActiveModel<E::ActiveModel> + Send + Sync,
    E::ActiveModel: ActiveModelTrait<Entity = E> + ActiveModelBehavior + Send,
    R: From<E::Model>,
{
    fn from_connection(connection: DatabaseConnection) -> Self {
        Self::new(BaseService::from_connection(connection))
    }
}

/// Hand the handler a `T` built from the request's connection: the
/// Python `Depends(get_controller)`.
///
/// ```
/// # mod product {
/// #     use sea_orm::entity::prelude::*;
/// #     #[tempest_rust_sdk::db::model(name = "ProductModel")]
/// #     #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
/// #     #[sea_orm(table_name = "product")]
/// #     pub struct Model { pub name: String }
/// #     #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
/// #     pub enum Relation {}
/// # }
/// # #[derive(serde::Serialize)]
/// # struct ProductResponseSchema { name: String }
/// # impl From<product::Model> for ProductResponseSchema {
/// #     fn from(row: product::Model) -> Self { Self { name: row.name } }
/// # }
/// use axum::{Json, Router, routing::get};
/// use sea_orm::DatabaseConnection;
/// use tempest_rust_sdk::AppError;
/// use tempest_rust_sdk::api::Inject;
/// use tempest_rust_sdk::controllers::BaseController;
///
/// type ProductController = BaseController<'static, product::Entity, ProductResponseSchema>;
///
/// async fn list_products(
///     Inject(controller): Inject<ProductController>,
/// ) -> Result<Json<Vec<ProductResponseSchema>>, AppError> {
///     Ok(Json(controller.list(&serde_json::Map::new(), Default::default()).await?))
/// }
///
/// fn app(db: DatabaseConnection) -> Router {
///     Router::new().route("/api/products", get(list_products)).with_state(db)
/// }
/// ```
#[derive(Debug, Clone)]
pub struct Inject<T>(pub T);

impl<S, T> FromRequestParts<S> for Inject<T>
where
    S: Send + Sync,
    DatabaseConnection: FromRef<S>,
    T: FromConnection,
{
    type Rejection = Infallible;

    async fn from_request_parts(_parts: &mut Parts, state: &S) -> Result<Self, Self::Rejection> {
        Ok(Self(T::from_connection(DatabaseConnection::from_ref(
            state,
        ))))
    }
}
