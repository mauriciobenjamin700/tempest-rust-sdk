# Primeiro serviço

Este tutorial monta, do zero, a API de uma loja: ela cadastra um produto num
banco SQLite, devolve o produto pelo id e recusa dado inválido. O código é
dividido em camadas, cada uma com um papel:

| Camada | O que faz |
| --- | --- |
| rota | recebe a requisição HTTP e devolve a resposta |
| controller | o que a rota chama; liga a rota ao serviço |
| service | a regra de negócio |
| repository | lê e grava no banco; vem pronto no SDK |

É o mesmo desenho de um serviço `tempest-fastapi-sdk`, para quem vem dele.

!!! tip "Nunca criou um projeto em Rust?"
    Comece por [Instale o Rust](install-rust.md) e
    [Sua primeira API](first-project.md).

## Crie o projeto

```bash
cargo new loja
cd loja
cargo add tempest-rust-sdk --features api,sqlite
cargo add axum
cargo add sea-orm --features macros,schema-sync
cargo add serde --features derive
cargo add uuid --features serde,v4
cargo add tokio --features macros,rt-multi-thread
```

O tutorial testa a API no fim, e o teste usa três dependências só dele:

```bash
cargo add --dev tempest-rust-sdk --features api,sqlite,testing
cargo add --dev serde_json
cargo add --dev tower --features util
```

O `Cargo.toml` fica assim, com o número exato da versão no lugar de `"0.3"`:

```toml
[dependencies]
tempest-rust-sdk = { version = "0.3", features = ["api", "sqlite"] }
axum = "0.8"
sea-orm = { version = "2", features = ["macros", "schema-sync"] }
serde = { version = "1", features = ["derive"] }
uuid = { version = "1", features = ["serde", "v4"] }
tokio = { version = "1", features = ["macros", "rt-multi-thread"] }

[dev-dependencies]
tempest-rust-sdk = { version = "0.3", features = ["api", "sqlite", "testing"] }
serde_json = "1"
tower = { version = "0.5", features = ["util"] }
```

Troque o conteúdo de `src/main.rs` pelos blocos abaixo, um depois do outro,
na ordem em que aparecem. No fim, você tem o arquivo completo. Cada bloco
também compila e roda como teste desta documentação.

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
    db.get_schema_builder()
        .register(product::Entity)
        .sync(&db)
        .await
        .map_err(std::io::Error::other)?;
    run_server(build_app(db), &ServerOptions::default()).await
}
```

!!! tip "Conexão é pool"
    `DatabaseConnection` é um handle do pool. Clonar é barato, e cada consulta
    pega uma conexão e devolve. Nada é commitado por você: escrita que precisa
    ser atômica usa `BaseRepository::transaction`.

O `sync` cria no banco as tabelas registradas que ainda não existem, a partir
do model. Sem ele, o primeiro `POST` responde `500`, porque a tabela
`product` não existe.

## Suba o serviço

Falta a função que o programa executa. O `configure_logging` faz os avisos e
os erros do serviço aparecerem no terminal, em JSON:

```rust
# mod service {
# async fn serve() -> std::io::Result<()> {
#     Ok(())
# }
use tempest_rust_sdk::core::{LoggingOptions, configure_logging};

#[tokio::main]
async fn main() -> std::io::Result<()> {
    configure_logging(LoggingOptions { file_output: false, ..Default::default() })
        .map_err(std::io::Error::other)?;
    serve().await
}
# }
```

```bash
cargo run
```

```json
{"timestamp": "2026-12-24T14:33:04.400727Z", "level": "INFO", "logger": "tempest_rust_sdk::api::server", "message": "Serving on http://127.0.0.1:8000"}
```

Em outro terminal, cadastre um produto:

```bash
curl -i http://127.0.0.1:8000/api/products \
  -H 'content-type: application/json' \
  -d '{"sku": "P-1", "name": "Caneta", "price": 5}'
```

```text
HTTP/1.1 201 Created
content-type: application/json
x-request-id: be10ff97-5e2b-44ee-9496-66d563665471
vary: Origin
content-length: 83
date: Thu, 24 Dec 2026 14:33:09 GMT

{"id":"eaa47a39-0f08-450d-8062-143b6c52bdf9","sku":"P-1","name":"Caneta","price":5}
```

O `id` é gerado pelo SDK, então o seu será outro. Use-o para ler o produto:

```bash
curl http://127.0.0.1:8000/api/products/eaa47a39-0f08-450d-8062-143b6c52bdf9
```

Repita o mesmo cadastro. O `sku` é único, e a resposta é um `409`:

```json
{"detail":"Conflict creating ProductModel","code":"CONFLICT","details":{}}
```

E um dado inválido volta com `422` e todos os problemas de uma vez:

```bash
curl http://127.0.0.1:8000/api/products \
  -H 'content-type: application/json' \
  -d '{"sku": "", "price": -1}'
```

```json
{"detail":[{"type":"string_too_short","loc":["body","sku"],"msg":"String should have at least 1 character","input":"","ctx":{"min_length":1}},{"type":"missing","loc":["body","name"],"msg":"Field required","input":{"sku":"","price":-1}},{"type":"greater_than_equal","loc":["body","price"],"msg":"Input should be greater than or equal to 0","input":-1,"ctx":{"ge":0}}]}
```

Os produtos ficam no arquivo `app.db`, na pasta do projeto. Pare o servidor
com Ctrl+C, suba de novo, e eles continuam lá. Acrescente `app.db` ao
`.gitignore`.

## O teste

`make_test_database` abre um SQLite em memória privado ao teste e cria as
tabelas. O app inteiro roda sem servidor, com o `oneshot` do `tower`.

No fim do `src/main.rs`, abra um módulo de testes:

```text
#[cfg(test)]
mod tests {
    use super::*;

    // o bloco abaixo, com #[tokio::test] na linha
    // acima de `async fn products_flow()`
}
```

E, dentro dele, o teste:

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
#     db.get_schema_builder()
#         .register(product::Entity)
#         .sync(&db)
#         .await
#         .map_err(std::io::Error::other)?;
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

async fn products_flow() {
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
}
#
# tokio::runtime::Runtime::new().unwrap().block_on(products_flow());
```

```bash
cargo test
```

```text
running 1 test
test tests::products_flow ... ok

test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.01s
```

São as mesmas respostas do SDK Python: `201` na criação, `409 CONFLICT` no
SKU repetido, `422` com todos os erros de validação e `404` com
`ProductModel not found`.

## Recapitulando

- `#[model]` dá `id`, `is_active`, `created_at` e `updated_at`.
- Schema de entrada deriva `Schema`; o de resposta sai de `From<Model>`.
- Regra de domínio fica no service, que usa o repository do `BaseService`.
- `FromConnection` + `Inject<T>` entregam o controller pronto à rota.
- `register_exception_handlers`, `RequestIdMiddleware` e `CorsLayer`, nessa
  ordem, de dentro para fora.
- `sync` cria as tabelas a partir dos models.
- `make_test_database` + `oneshot` testam o app inteiro sem servidor.
