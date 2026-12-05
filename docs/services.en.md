# Services and controllers

A Tempest service flows router → controller → service → repository.
`BaseService` and `BaseController` are the two middle layers, ported from
Python with the same methods.

## The response

In Python, the repository turns a database row into the response with
`map_to_response`. Here the response implements `From<Model>`:

```rust
# mod product {
#     use sea_orm::entity::prelude::*;
#     #[tempest_rust_sdk::db::model(name = "ProductModel")]
#     #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#     #[sea_orm(table_name = "product")]
#     pub struct Model {
#         pub name: String,
#         pub price: Option<i64>,
#     }
#     #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
#     pub enum Relation {}
# }
use serde::Serialize;
use tempest_rust_sdk::BaseResponseSchema;

#[derive(Serialize)]
struct ProductResponseSchema {
    #[serde(flatten)]
    base: BaseResponseSchema,
    name: String,
    price: Option<i64>,
}

impl From<product::Model> for ProductResponseSchema {
    fn from(row: product::Model) -> Self {
        Self {
            base: BaseResponseSchema {
                id: row.id,
                is_active: row.is_active,
                created_at: row.created_at,
                updated_at: row.updated_at,
            },
            name: row.name,
            price: row.price,
        }
    }
}
```

## The service and the controller

```rust
# mod product {
#     use sea_orm::entity::prelude::*;
#     #[tempest_rust_sdk::db::model(name = "ProductModel")]
#     #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#     #[sea_orm(table_name = "product")]
#     pub struct Model {
#         pub name: String,
#         pub price: Option<i64>,
#     }
#     #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
#     pub enum Relation {}
# }
# #[derive(serde::Serialize)]
# struct ProductResponseSchema { name: String, price: Option<i64> }
# impl From<product::Model> for ProductResponseSchema {
#     fn from(row: product::Model) -> Self { Self { name: row.name, price: row.price } }
# }
use sea_orm::{ActiveModelTrait, ConnectionTrait, DbBackend, Schema, Set};
use serde::Serialize;
use tempest_rust_sdk::controllers::BaseController;
use tempest_rust_sdk::db::{AsyncDatabaseManager, BaseRepository, DatabaseOptions};
use tempest_rust_sdk::services::BaseService;

#[derive(Serialize)]
struct ProductUpdateSchema {
    name: Option<String>,
    price: Option<i64>,
}

# #[tokio::main(flavor = "current_thread")]
# async fn main() {
# let manager = AsyncDatabaseManager::new("sqlite::memory:", DatabaseOptions::default());
# manager.connect().await.unwrap();
let db = manager.connection().unwrap();
# db.execute(&Schema::new(DbBackend::Sqlite).create_table_from_entity(product::Entity)).await.unwrap();
# let created = product::ActiveModel { name: Set("Caneta".to_owned()), price: Set(Some(5)), ..Default::default() }.insert(&db).await.unwrap();
let controller: BaseController<'_, product::Entity, ProductResponseSchema> =
    BaseController::new(BaseService::new(BaseRepository::new(&db)));

let updated = controller
    .update(created.id, &ProductUpdateSchema { name: Some("Caneta azul".to_owned()), price: None })
    .await
    .unwrap();
assert_eq!(updated.name, "Caneta azul");
assert_eq!(updated.price, Some(5));
# }
```

`update` applies each field of the schema's `to_dict()`. A `None` field is
left out, so its column does not change: `price` above stays `5`. A field
that is not a model column is skipped, like Python's `setattr`.

| `BaseService` | `BaseController` | Returns |
| --- | --- | --- |
| `get_by_id` | `get_by_id` | the response, or 404 |
| `get_or_none` | — | `Option` of the response |
| `list` | `list` | `Vec` of the response |
| `paginate` | `paginate` | `BasePaginationSchema` of the response |
| `count`, `exists` | `count` | `u64`, `bool` |
| `update` | `update` | the response, or 404 / 409 |
| `delete` | `delete` | `()`, or 404 |

## Your own service

A domain service embeds the base one and adds what is business logic:
several writes, side effects, validation that reads the database. What is
only pass-through stays in the base.

```rust
# mod product {
#     use sea_orm::entity::prelude::*;
#     #[tempest_rust_sdk::db::model(name = "ProductModel")]
#     #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#     #[sea_orm(table_name = "product")]
#     pub struct Model {
#         pub name: String,
#     }
#     #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
#     pub enum Relation {}
# }
# struct ProductResponseSchema { name: String }
# impl From<product::Model> for ProductResponseSchema {
#     fn from(row: product::Model) -> Self { Self { name: row.name } }
# }
use serde_json::json;
use tempest_rust_sdk::services::BaseService;
use tempest_rust_sdk::{AppError, ConflictException};

struct ProductService<'c> {
    base: BaseService<'c, product::Entity, ProductResponseSchema>,
}

impl ProductService<'_> {
    async fn ensure_unique_name(&self, name: &str) -> Result<(), AppError> {
        if self.base.exists(json!({ "name__iexact": name }).as_object().unwrap()).await? {
            return Err(ConflictException {
                message: Some("Product name already taken".to_owned()),
                ..Default::default()
            }
            .into());
        }
        Ok(())
    }
}
```

`BaseController` is the boundary the router receives by injection: a route
never builds a service or a repository. `FromConnection` + `Inject<T>` (`api`
feature) assemble this chain per request; [First service](tutorial.md) shows
the whole path.

## Recap

- The response implements `From<Model>`, Python's `map_to_response`.
- `BaseService` and `BaseController` have the Python methods and return the
  response already mapped.
- `update` applies only the fields that came; `None` does not clear a
  column.
