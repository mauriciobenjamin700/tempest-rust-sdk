# Primeiro serviço

Este tutorial monta, do zero, um serviço de produtos com o mesmo desenho de
um serviço `tempest-fastapi-sdk`: router → controller → service →
repository, com validação de entrada, envelope de erro, request id, CORS,
health e um teste que sobe o app inteiro. Cada bloco abaixo compila e roda
como teste da documentação.

## As dependências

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

## O model

`#[model]` dá ao model do SeaORM as colunas do `BaseModel` do Python: `id`
(UUID), `is_active`, `created_at` e `updated_at`. O `name` é o nome que
aparece nas mensagens de erro (`"ProductModel not found"`).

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

## Os schemas

O schema de entrada deriva `Schema`: ele valida e coage como o Pydantic, e o
erro sai no formato do FastAPI. O de resposta é só `Serialize`, montado a
partir da linha do banco. A rota nunca devolve o model.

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

## Service e controller

O `BaseService` já sabe ler, paginar, atualizar e apagar. O que é do domínio,
como criar um produto, fica no seu service, que usa o repository do base. O
controller é a fronteira que a rota recebe.

`FromConnection` diz como montar o controller a partir da conexão da
requisição. É o `Depends(get_product_controller)` do Python: a rota recebe o
controller pronto e nunca monta a cadeia sozinha.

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

## As rotas

`Inject<ProductController>` monta o controller por requisição a partir do
estado do router, que é a `DatabaseConnection`. `ValidJson` valida o corpo
e, se falhar, responde o `422` do FastAPI. O erro de qualquer camada é um
`AppError`, que vira o envelope `{"detail", "code", "details"}`.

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

## O app

A ordem das camadas é a do Python: tratamento de erro por dentro, request id
por fora dele e CORS por fora de tudo. `run_server` escuta em
`127.0.0.1:8000`.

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

!!! tip "Conexão é pool"
    `DatabaseConnection` é um handle do pool. Clonar é barato, e cada consulta
    pega uma conexão e devolve. Nada é commitado por você: escrita que precisa
    ser atômica usa `BaseRepository::transaction`.

## O teste

`make_test_database` abre um SQLite em memória privado ao teste e cria as
tabelas. O app inteiro roda sem servidor, com o `oneshot` do `tower`:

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

O mesmo teste mostra as respostas que um cliente do serviço Python já
conhece: `201` na criação, `409 CONFLICT` no SKU repetido, `422` com todos os
erros de validação e `404` com `ProductModel not found`.

## Recapitulando

- `#[model]` dá `id`, `is_active`, `created_at` e `updated_at`.
- Schema de entrada deriva `Schema`; o de resposta sai de `From<Model>`.
- Regra de domínio fica no service, que usa o repository do `BaseService`.
- `FromConnection` + `Inject<T>` entregam o controller pronto à rota.
- `register_exception_handlers`, `RequestIdMiddleware` e `CorsLayer`, nessa
  ordem, de dentro para fora.
- `make_test_database` + `oneshot` testam o app inteiro sem servidor.
