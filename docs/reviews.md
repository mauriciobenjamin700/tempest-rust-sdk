# Avaliações: comentários e estrelas

`tempest_rust_sdk::reviews` é o porte de `tempest_fastapi_sdk.reviews` da
0.385.0: comentários com resposta encadeada e notas de 0 a 5 estrelas sobre
**qualquer** alvo, um voto por usuário, e o agregado que um widget "4,3 ★
(128 avaliações)" mostra.

```toml
[dependencies]
tempest-rust-sdk = { version = "0.0.0", features = ["sqlite", "api"] }
```

O serviço pede `db`; o router, também `api`.

## Alvo polimórfico

Comentário e nota apontam para o alvo pelo par `(target_type, target_id)`:
`"product"` e o id do produto, `"post"` e o id do post. Uma tabela de cada
serve todo tipo avaliável, sem chave estrangeira por tipo.

## As tabelas

As tabelas são do serviço, como no Python (que subclasseia os modelos
abstratos). `#[model(..., comment)]` acrescenta `target_type`
(`VARCHAR(64)`), `target_id`, `author_id`, `body` (`TEXT`) e `parent_id`;
`#[model(..., rating)]` acrescenta `target_type`, `target_id`, `user_id` e
`stars` (`SMALLINT`). Os índices são os do Python.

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

!!! note "O índice único vai junto com a tabela"
    `rating_unique_index` é a constraint `uq_rating_target_user` do
    `make_rating_model`: um usuário, uma nota por alvo. Uma coluna do
    SeaORM só leva um `unique_key`, então o índice composto vai na migração,
    ao lado do `CREATE TABLE`.

A chave estrangeira do autor e do avaliador (`ON DELETE CASCADE` no
`make_*_model` do Python) é uma `Relation` do serviço: as colunas
`author_id` e `user_id` já existem, falta só apontar para a tabela de
usuários.

## O serviço

`ReviewService` junta os dois repositories. Monte um por requisição sobre o
pool (`BaseRepository::owned`) ou sobre uma transação.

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
let (produto, ana, bia) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());

let primeiro = service
    .add_comment("product", produto, ana, "Ótimo", AddCommentOptions::default())
    .await
    .unwrap();
service
    .add_comment("product", produto, bia, "Concordo", AddCommentOptions { parent_id: Some(primeiro.id) })
    .await
    .unwrap();
let pagina = service
    .list_comments("product", produto, ListCommentsOptions::default())
    .await
    .unwrap();
assert_eq!(pagina.total, 2);

service.rate("product", produto, ana, 4).await.unwrap();
service.rate("product", produto, ana, 2).await.unwrap();
service.rate("product", produto, bia, 5).await.unwrap();
let agregado = service.aggregate("product", produto).await.unwrap();
assert_eq!((agregado.count, agregado.average), (2, 3.5));
assert_eq!(agregado.distribution[&2], 1);
# });
```

`rate` é *upsert*: a segunda nota da Ana atualizou a primeira. O agregado
sempre traz as chaves `0` a `5`, na ordem, e `average` é `0.0` sem nota.

## O router

`make_reviews_router` monta as quatro rotas do Python sob `/api/reviews`:

| Método | Caminho | Resposta |
| --- | --- | --- |
| `POST` | `/{target_type}/{target_id}/comments` | `201`, o comentário (autor é quem chama) |
| `GET` | `/{target_type}/{target_id}/comments` | página (`page`, `page_size`), do mais antigo ao mais novo |
| `POST` | `/{target_type}/{target_id}/rating` | a nota de quem chama (`upsert`) |
| `GET` | `/{target_type}/{target_id}` | o agregado |

Você passa como o serviço é construído e como o usuário é resolvido (o
`current_user_id` do Python). A escrita resolve o usuário antes de validar,
então um anônimo leva o `401` mesmo com o corpo inválido; depois, os erros de
caminho, query e corpo voltam juntos num `422`, como no FastAPI.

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

No serviço de verdade o `current_user_id` lê o JWT (`JwtUserAuth`) ou a
sessão, e devolve o `401` deles.

## Diferenças do Python

- `make_comment_model` / `make_rating_model` não existem: a entidade é um
  tipo, declarado com `#[model]`, e a FK é uma `Relation`.
- `page_size` abaixo de 1: o Python responde `500` com `0`
  (`ZeroDivisionError`) e, com negativo, devolve tudo no SQLite e `500` no
  PostgreSQL; o Rust devolve página vazia com `pages` `0`.
- `tags` e `docs_locale` não foram portados: as rotas ainda não entram no
  OpenAPI.

## Recapitulando

- `#[model(..., comment)]` e `#[model(..., rating)]` criam as colunas;
  `rating_unique_index` é a constraint de um voto por usuário.
- `ReviewService` comenta, pagina, vota e agrega.
- `make_reviews_router` expõe as quatro rotas com os erros do FastAPI.
