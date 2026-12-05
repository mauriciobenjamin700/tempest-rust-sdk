# First service

This tutorial builds, from scratch, a products service with the same design
as a `tempest-fastapi-sdk` service: router → controller → service →
repository, with input validation, the error envelope, request id, CORS,
health and a test that runs the whole app. Every block below compiles and
runs as a documentation test.

## Dependencies

```toml
[dependencies]
tempest-rust-sdk = { version = "0.1", features = ["api", "sqlite"] }
axum = "0.8"
sea-orm = { version = "2", features = ["macros"] }
serde = { version = "1", features = ["derive"] }
uuid = { version = "1", features = ["serde", "v4"] }
tokio = { version = "1", features = ["macros", "rt-multi-thread"] }

[dev-dependencies]
tempest-rust-sdk = { version = "0.1", features = ["api", "sqlite", "testing"] }
serde_json = "1"
tower = { version = "0.5", features = ["util"] }
```

## The model

`#[model]` gives the SeaORM model the columns of Python's `BaseModel`: `id`
(UUID), `is_active`, `created_at` and `updated_at`. The `name` is the name
error messages use (`"ProductModel not found"`).

```rust
mod product {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "ProductModel")]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "product")]
    pub struct Model {
        #[sea_orm(unique)]
        pub sku: String,
        pub name: String,
        pub price: i64,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}
```

## The schemas

The input schema derives `Schema`: it validates and coerces as Pydantic, and
errors come out in FastAPI's shape. The response one is plain `Serialize`,
built from the database row. A route never returns the model.

```rust
# mod product {
#     use sea_orm::entity::prelude::*;
#
#     #[tempest_rust_sdk::db::model(name = "ProductModel")]
#     #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#     #[sea_orm(table_name = "product")]
#     pub struct Model {
#         #[sea_orm(unique)]
#         pub sku: String,
#         pub name: String,
#         pub price: i64,
#     }
#
#     #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
#     pub enum Relation {}
# }
use serde::Serialize;
use tempest_rust_sdk::Schema;
use uuid::Uuid;

#[derive(Debug, Serialize, Schema)]
pub struct ProductCreateSchema {
    #[schema(min_length = 1, max_length = 32)]
    pub sku: String,
    #[schema(min_length = 1)]
    pub name: String,
    #[schema(ge = 0)]
    pub price: i64,
}

#[derive(Debug, Serialize)]
pub struct ProductResponseSchema {
    pub id: Uuid,
    pub sku: String,
    pub name: String,
    pub price: i64,
}

impl From<product::Model> for ProductResponseSchema {
    fn from(row: product::Model) -> Self {
        Self { id: row.id, sku: row.sku, name: row.name, price: row.price }
    }
}
```

## Service and controller

`BaseService` already reads, paginates, updates and deletes. What belongs to
the domain, such as creating a product, lives in your service, which uses the
base's repository. The controller is the boundary the route receives.

`FromConnection` says how to build the controller from the request's
connection. It is Python's `Depends(get_product_controller)`: the route gets
the controller ready and never builds the chain itself.

```rust
# mod product {
#     use sea_orm::entity::prelude::*;
#
#     #[tempest_rust_sdk::db::model(name = "ProductModel")]
#     #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#     #[sea_orm(table_name = "product")]
#     pub struct Model {
#         #[sea_orm(unique)]
#         pub sku: String,
#         pub name: String,
#         pub price: i64,
#     }
#
#     #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
#     pub enum Relation {}
# }
# use serde::Serialize;
# use tempest_rust_sdk::Schema;
# use uuid::Uuid;
#
# #[derive(Debug, Serialize, Schema)]
# pub struct ProductCreateSchema {
#     #[schema(min_length = 1, max_length = 32)]
#     pub sku: String,
#     #[schema(min_length = 1)]
#     pub name: String,
#     #[schema(ge = 0)]
#     pub price: i64,
# }
#
# #[derive(Debug, Serialize)]
# pub struct ProductResponseSchema {
#     pub id: Uuid,
#     pub sku: String,
#     pub name: String,
#     pub price: i64,
# }
#
# impl From<product::Model> for ProductResponseSchema {
#     fn from(row: product::Model) -> Self {
#         Self { id: row.id, sku: row.sku, name: row.name, price: row.price }
#     }
# }
use sea_orm::{DatabaseConnection, Set};
use tempest_rust_sdk::AppError;
use tempest_rust_sdk::api::FromConnection;
use tempest_rust_sdk::services::BaseService;

pub struct ProductService {
    base: BaseService<'static, product::Entity, ProductResponseSchema>,
}

impl ProductService {
    pub async fn create(&self, data: &ProductCreateSchema) -> Result<ProductResponseSchema, AppError> {
        let row: product::Model = self
            .base
            .repository
            .add(product::ActiveModel {
                sku: Set(data.sku.clone()),
                name: Set(data.name.clone()),
                price: Set(data.price),
                ..Default::default()
            })
            .await?;
        Ok(row.into())
    }

    pub async fn get_by_id(&self, id: Uuid) -> Result<ProductResponseSchema, AppError> {
        self.base.get_by_id(id).await
    }
}

pub struct ProductController {
    service: ProductService,
}

impl FromConnection for ProductController {
    fn from_connection(connection: DatabaseConnection) -> Self {
        Self { service: ProductService { base: BaseService::from_connection(connection) } }
    }
}

impl ProductController {
    pub async fn create(&self, data: &ProductCreateSchema) -> Result<ProductResponseSchema, AppError> {
        self.service.create(data).await
    }

    pub async fn get_by_id(&self, id: Uuid) -> Result<ProductResponseSchema, AppError> {
        self.service.get_by_id(id).await
    }
}
```

## The routes

`Inject<ProductController>` builds the controller per request from the
router state, which is the `DatabaseConnection`. `ValidJson` validates the
body and, on failure, answers FastAPI's `422`. An error from any layer is an
`AppError`, which becomes the `{"detail", "code", "details"}` envelope.

```rust
# mod product {
#     use sea_orm::entity::prelude::*;
#
#     #[tempest_rust_sdk::db::model(name = "ProductModel")]
#     #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#     #[sea_orm(table_name = "product")]
#     pub struct Model {
#         #[sea_orm(unique)]
#         pub sku: String,
#         pub name: String,
#         pub price: i64,
#     }
#
#     #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
#     pub enum Relation {}
# }
# use serde::Serialize;
# use tempest_rust_sdk::Schema;
# use uuid::Uuid;
#
# #[derive(Debug, Serialize, Schema)]
# pub struct ProductCreateSchema {
#     #[schema(min_length = 1, max_length = 32)]
#     pub sku: String,
#     #[schema(min_length = 1)]
#     pub name: String,
#     #[schema(ge = 0)]
#     pub price: i64,
# }
#
# #[derive(Debug, Serialize)]
# pub struct ProductResponseSchema {
#     pub id: Uuid,
#     pub sku: String,
#     pub name: String,
#     pub price: i64,
# }
#
# impl From<product::Model> for ProductResponseSchema {
#     fn from(row: product::Model) -> Self {
#         Self { id: row.id, sku: row.sku, name: row.name, price: row.price }
#     }
# }
# use sea_orm::{DatabaseConnection, Set};
# use tempest_rust_sdk::AppError;
# use tempest_rust_sdk::api::FromConnection;
# use tempest_rust_sdk::services::BaseService;
#
# pub struct ProductService {
#     base: BaseService<'static, product::Entity, ProductResponseSchema>,
# }
#
# impl ProductService {
#     pub async fn create(&self, data: &ProductCreateSchema) -> Result<ProductResponseSchema, AppError> {
#         let row: product::Model = self
#             .base
#             .repository
#             .add(product::ActiveModel {
#                 sku: Set(data.sku.clone()),
#                 name: Set(data.name.clone()),
#                 price: Set(data.price),
#                 ..Default::default()
#             })
#             .await?;
#         Ok(row.into())
#     }
#
#     pub async fn get_by_id(&self, id: Uuid) -> Result<ProductResponseSchema, AppError> {
#         self.base.get_by_id(id).await
#     }
# }
#
# pub struct ProductController {
#     service: ProductService,
# }
#
# impl FromConnection for ProductController {
#     fn from_connection(connection: DatabaseConnection) -> Self {
#         Self { service: ProductService { base: BaseService::from_connection(connection) } }
#     }
# }
#
# impl ProductController {
#     pub async fn create(&self, data: &ProductCreateSchema) -> Result<ProductResponseSchema, AppError> {
#         self.service.create(data).await
#     }
#
#     pub async fn get_by_id(&self, id: Uuid) -> Result<ProductResponseSchema, AppError> {
#         self.service.get_by_id(id).await
#     }
# }
use axum::extract::Path;
use axum::http::StatusCode;
use axum::routing::{get, post};
use axum::{Json, Router};
use tempest_rust_sdk::api::{Inject, ValidJson};

async fn create_product(
    Inject(controller): Inject<ProductController>,
    ValidJson(body): ValidJson<ProductCreateSchema>,
) -> Result<(StatusCode, Json<ProductResponseSchema>), AppError> {
    Ok((StatusCode::CREATED, Json(controller.create(&body).await?)))
}

async fn get_product(
    Inject(controller): Inject<ProductController>,
    Path(product_id): Path<Uuid>,
) -> Result<Json<ProductResponseSchema>, AppError> {
    Ok(Json(controller.get_by_id(product_id).await?))
}

pub fn product_router() -> Router<DatabaseConnection> {
    Router::new()
        .route("/api/products", post(create_product))
        .route("/api/products/{product_id}", get(get_product))
}
```

## The app

The layer order is Python's: error handling inside, request id outside it
and CORS outside everything. `run_server` listens on `127.0.0.1:8000`.

```rust
# mod product {
#     use sea_orm::entity::prelude::*;
#
#     #[tempest_rust_sdk::db::model(name = "ProductModel")]
#     #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#     #[sea_orm(table_name = "product")]
#     pub struct Model {
#         #[sea_orm(unique)]
#         pub sku: String,
#         pub name: String,
#         pub price: i64,
#     }
#
#     #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
#     pub enum Relation {}
# }
# use serde::Serialize;
# use tempest_rust_sdk::Schema;
# use uuid::Uuid;
#
# #[derive(Debug, Serialize, Schema)]
# pub struct ProductCreateSchema {
#     #[schema(min_length = 1, max_length = 32)]
#     pub sku: String,
#     #[schema(min_length = 1)]
#     pub name: String,
#     #[schema(ge = 0)]
#     pub price: i64,
# }
#
# #[derive(Debug, Serialize)]
# pub struct ProductResponseSchema {
#     pub id: Uuid,
#     pub sku: String,
#     pub name: String,
#     pub price: i64,
# }
#
# impl From<product::Model> for ProductResponseSchema {
#     fn from(row: product::Model) -> Self {
#         Self { id: row.id, sku: row.sku, name: row.name, price: row.price }
#     }
# }
# use sea_orm::{DatabaseConnection, Set};
# use tempest_rust_sdk::AppError;
# use tempest_rust_sdk::api::FromConnection;
# use tempest_rust_sdk::services::BaseService;
#
# pub struct ProductService {
#     base: BaseService<'static, product::Entity, ProductResponseSchema>,
# }
#
# impl ProductService {
#     pub async fn create(&self, data: &ProductCreateSchema) -> Result<ProductResponseSchema, AppError> {
#         let row: product::Model = self
#             .base
#             .repository
#             .add(product::ActiveModel {
#                 sku: Set(data.sku.clone()),
#                 name: Set(data.name.clone()),
#                 price: Set(data.price),
#                 ..Default::default()
#             })
#             .await?;
#         Ok(row.into())
#     }
#
#     pub async fn get_by_id(&self, id: Uuid) -> Result<ProductResponseSchema, AppError> {
#         self.base.get_by_id(id).await
#     }
# }
#
# pub struct ProductController {
#     service: ProductService,
# }
#
# impl FromConnection for ProductController {
#     fn from_connection(connection: DatabaseConnection) -> Self {
#         Self { service: ProductService { base: BaseService::from_connection(connection) } }
#     }
# }
#
# impl ProductController {
#     pub async fn create(&self, data: &ProductCreateSchema) -> Result<ProductResponseSchema, AppError> {
#         self.service.create(data).await
#     }
#
#     pub async fn get_by_id(&self, id: Uuid) -> Result<ProductResponseSchema, AppError> {
#         self.service.get_by_id(id).await
#     }
# }
# use axum::extract::Path;
# use axum::http::StatusCode;
# use axum::routing::{get, post};
# use axum::{Json, Router};
# use tempest_rust_sdk::api::{Inject, ValidJson};
#
# async fn create_product(
#     Inject(controller): Inject<ProductController>,
#     ValidJson(body): ValidJson<ProductCreateSchema>,
# ) -> Result<(StatusCode, Json<ProductResponseSchema>), AppError> {
#     Ok((StatusCode::CREATED, Json(controller.create(&body).await?)))
# }
#
# async fn get_product(
#     Inject(controller): Inject<ProductController>,
#     Path(product_id): Path<Uuid>,
# ) -> Result<Json<ProductResponseSchema>, AppError> {
#     Ok(Json(controller.get_by_id(product_id).await?))
# }
#
# pub fn product_router() -> Router<DatabaseConnection> {
#     Router::new()
#         .route("/api/products", post(create_product))
#         .route("/api/products/{product_id}", get(get_product))
# }
use tempest_rust_sdk::api::{
    CorsLayer, CorsOptions, ExceptionHandlerOptions, HealthRouterOptions, RequestIdMiddleware,
    ServerOptions, make_health_router, register_exception_handlers, run_server,
};

pub fn build_app(db: DatabaseConnection) -> Router {
    let routes: Router = product_router()
        .with_state(db)
        .merge(make_health_router(HealthRouterOptions::default()).expect("health"));
    register_exception_handlers(routes, ExceptionHandlerOptions::default())
        .layer(RequestIdMiddleware::default())
        .layer(CorsLayer::new(CorsOptions::default()).expect("cors"))
}

pub async fn serve() -> std::io::Result<()> {
    let manager = tempest_rust_sdk::db::AsyncDatabaseManager::new(
        "sqlite+aiosqlite:///./app.db",
        tempest_rust_sdk::db::DatabaseOptions::default(),
    );
    manager.connect().await.map_err(std::io::Error::other)?;
    let db: DatabaseConnection = manager.connection().map_err(std::io::Error::other)?;
    run_server(build_app(db), &ServerOptions::default()).await
}
```

!!! tip "The connection is a pool"
    `DatabaseConnection` is a pool handle. Cloning is cheap, and each query
    checks a connection out and returns it. Nothing is committed for you: a
    write that must be atomic uses `BaseRepository::transaction`.

## The test

`make_test_database` opens an in-memory SQLite private to the test and
creates the tables. The whole app runs without a server, through `tower`'s
`oneshot`:

```rust
# mod product {
#     use sea_orm::entity::prelude::*;
#
#     #[tempest_rust_sdk::db::model(name = "ProductModel")]
#     #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#     #[sea_orm(table_name = "product")]
#     pub struct Model {
#         #[sea_orm(unique)]
#         pub sku: String,
#         pub name: String,
#         pub price: i64,
#     }
#
#     #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
#     pub enum Relation {}
# }
# use serde::Serialize;
# use tempest_rust_sdk::Schema;
# use uuid::Uuid;
#
# #[derive(Debug, Serialize, Schema)]
# pub struct ProductCreateSchema {
#     #[schema(min_length = 1, max_length = 32)]
#     pub sku: String,
#     #[schema(min_length = 1)]
#     pub name: String,
#     #[schema(ge = 0)]
#     pub price: i64,
# }
#
# #[derive(Debug, Serialize)]
# pub struct ProductResponseSchema {
#     pub id: Uuid,
#     pub sku: String,
#     pub name: String,
#     pub price: i64,
# }
#
# impl From<product::Model> for ProductResponseSchema {
#     fn from(row: product::Model) -> Self {
#         Self { id: row.id, sku: row.sku, name: row.name, price: row.price }
#     }
# }
# use sea_orm::{DatabaseConnection, Set};
# use tempest_rust_sdk::AppError;
# use tempest_rust_sdk::api::FromConnection;
# use tempest_rust_sdk::services::BaseService;
#
# pub struct ProductService {
#     base: BaseService<'static, product::Entity, ProductResponseSchema>,
# }
#
# impl ProductService {
#     pub async fn create(&self, data: &ProductCreateSchema) -> Result<ProductResponseSchema, AppError> {
#         let row: product::Model = self
#             .base
#             .repository
#             .add(product::ActiveModel {
#                 sku: Set(data.sku.clone()),
#                 name: Set(data.name.clone()),
#                 price: Set(data.price),
#                 ..Default::default()
#             })
#             .await?;
#         Ok(row.into())
#     }
#
#     pub async fn get_by_id(&self, id: Uuid) -> Result<ProductResponseSchema, AppError> {
#         self.base.get_by_id(id).await
#     }
# }
#
# pub struct ProductController {
#     service: ProductService,
# }
#
# impl FromConnection for ProductController {
#     fn from_connection(connection: DatabaseConnection) -> Self {
#         Self { service: ProductService { base: BaseService::from_connection(connection) } }
#     }
# }
#
# impl ProductController {
#     pub async fn create(&self, data: &ProductCreateSchema) -> Result<ProductResponseSchema, AppError> {
#         self.service.create(data).await
#     }
#
#     pub async fn get_by_id(&self, id: Uuid) -> Result<ProductResponseSchema, AppError> {
#         self.service.get_by_id(id).await
#     }
# }
# use axum::extract::Path;
# use axum::http::StatusCode;
# use axum::routing::{get, post};
# use axum::{Json, Router};
# use tempest_rust_sdk::api::{Inject, ValidJson};
#
# async fn create_product(
#     Inject(controller): Inject<ProductController>,
#     ValidJson(body): ValidJson<ProductCreateSchema>,
# ) -> Result<(StatusCode, Json<ProductResponseSchema>), AppError> {
#     Ok((StatusCode::CREATED, Json(controller.create(&body).await?)))
# }
#
# async fn get_product(
#     Inject(controller): Inject<ProductController>,
#     Path(product_id): Path<Uuid>,
# ) -> Result<Json<ProductResponseSchema>, AppError> {
#     Ok(Json(controller.get_by_id(product_id).await?))
# }
#
# pub fn product_router() -> Router<DatabaseConnection> {
#     Router::new()
#         .route("/api/products", post(create_product))
#         .route("/api/products/{product_id}", get(get_product))
# }
# use tempest_rust_sdk::api::{
#     CorsLayer, CorsOptions, ExceptionHandlerOptions, HealthRouterOptions, RequestIdMiddleware,
#     ServerOptions, make_health_router, register_exception_handlers, run_server,
# };
#
# pub fn build_app(db: DatabaseConnection) -> Router {
#     let routes: Router = product_router()
#         .with_state(db)
#         .merge(make_health_router(HealthRouterOptions::default()).expect("health"));
#     register_exception_handlers(routes, ExceptionHandlerOptions::default())
#         .layer(RequestIdMiddleware::default())
#         .layer(CorsLayer::new(CorsOptions::default()).expect("cors"))
# }
#
# pub async fn serve() -> std::io::Result<()> {
#     let manager = tempest_rust_sdk::db::AsyncDatabaseManager::new(
#         "sqlite+aiosqlite:///./app.db",
#         tempest_rust_sdk::db::DatabaseOptions::default(),
#     );
#     manager.connect().await.map_err(std::io::Error::other)?;
#     let db: DatabaseConnection = manager.connection().map_err(std::io::Error::other)?;
#     run_server(build_app(db), &ServerOptions::default()).await
# }
use axum::body::{Body, to_bytes};
use axum::http::Request;
use serde_json::{Value, json};
use tempest_rust_sdk::testing::{TestDatabaseOptions, make_test_database};
use tower::ServiceExt;

async fn call(app: &Router, method: &str, uri: &str, body: Value) -> (StatusCode, Value) {
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method(method)
                .uri(uri)
                .header("content-type", "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status: StatusCode = response.status();
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

# tokio::runtime::Runtime::new().unwrap().block_on(async {
let database = make_test_database(&TestDatabaseOptions::default(), |schema| {
    schema.register(product::Entity)
})
.await
.unwrap();
let app: Router = build_app(database.connection().unwrap());

let pen: Value = json!({"sku": "P-1", "name": "Caneta", "price": 5});
let (status, created) = call(&app, "POST", "/api/products", pen.clone()).await;
assert_eq!(status, StatusCode::CREATED);

let uri: String = format!("/api/products/{}", created["id"].as_str().unwrap());
let (status, fetched) = call(&app, "GET", &uri, Value::Null).await;
assert_eq!((status, fetched["name"].as_str()), (StatusCode::OK, Some("Caneta")));

let (status, conflict) = call(&app, "POST", "/api/products", pen).await;
assert_eq!((status, conflict["code"].as_str()), (StatusCode::CONFLICT, Some("CONFLICT")));

let (status, _) = call(&app, "POST", "/api/products", json!({"sku": "", "price": -1})).await;
assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);

let missing: String = format!("/api/products/{}", Uuid::nil());
let (status, _) = call(&app, "GET", &missing, Value::Null).await;
assert_eq!(status, StatusCode::NOT_FOUND);
# });
```

The same test shows the answers a client of the Python service already
knows: `201` on create, `409 CONFLICT` on a repeated SKU, `422` with every
validation error and `404` with `ProductModel not found`.

## Recap

- `#[model]` gives `id`, `is_active`, `created_at` and `updated_at`.
- The input schema derives `Schema`; the response one comes from
  `From<Model>`.
- Domain rules live in the service, which uses `BaseService`'s repository.
- `FromConnection` + `Inject<T>` hand the route a ready controller.
- `register_exception_handlers`, `RequestIdMiddleware` and `CorsLayer`, in
  that order, inside out.
- `make_test_database` + `oneshot` test the whole app without a server.
