# Services e controllers

O fluxo de um serviço Tempest é router → controller → service →
repository. O `BaseService` e o `BaseController` são as duas camadas do meio,
portadas do Python com os mesmos métodos.

## A resposta

No Python, o repository converte a linha do banco na resposta com
`map_to_response`. Aqui a resposta implementa `From<Model>`:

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

## O service e o controller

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

O `update` aplica cada campo do `to_dict()` do schema. Um campo `None` fica
de fora, então a coluna dele não muda: o `price` acima continua `5`. Um
campo que não é coluna do model é ignorado, como o `setattr` do Python.

| `BaseService` | `BaseController` | Devolve |
| --- | --- | --- |
| `get_by_id` | `get_by_id` | a resposta, ou 404 |
| `get_or_none` | — | `Option` da resposta |
| `list` | `list` | `Vec` da resposta |
| `paginate` | `paginate` | `BasePaginationSchema` da resposta |
| `count`, `exists` | `count` | `u64`, `bool` |
| `update` | `update` | a resposta, ou 404 / 409 |
| `delete` | `delete` | `()`, ou 404 |

## O seu service

Um service de domínio embute o base e acrescenta o que é regra de negócio:
várias escritas, efeito colateral, validação que olha o banco. O que é só
repasse fica no base.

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

O `BaseController` é a fronteira que o router recebe por injeção: a rota
nunca constrói service nem repository. `FromConnection` + `Inject<T>` (feature
`api`) montam essa cadeia por requisição; o [Primeiro serviço](tutorial.md)
mostra o caminho inteiro.

## Recapitulando

- A resposta implementa `From<Model>`, o `map_to_response` do Python.
- `BaseService` e `BaseController` têm os métodos do Python e devolvem a
  resposta já mapeada.
- `update` aplica só os campos que vieram; `None` não apaga coluna.
