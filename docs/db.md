# Banco de dados

A camada de banco é o porte do `tempest_fastapi_sdk.db` sobre o SeaORM. Ela
fica atrás de uma feature por driver:

```toml
[dependencies]
tempest-rust-sdk = { version = "0.1", features = ["sqlite"] }
sea-orm = { version = "2.0.4", default-features = false, features = ["macros", "with-chrono", "with-json", "with-uuid"] }
```

`postgres` liga o driver do PostgreSQL; as duas podem andar juntas. O
`sea-orm` entra também no seu `Cargo.toml` porque o `DeriveEntityModel` gera
código que o nomeia direto.

## A conexão

O `AsyncDatabaseManager` é criado uma vez e compartilhado pela aplicação:

```rust
use tempest_rust_sdk::db::{AsyncDatabaseManager, DatabaseOptions};

# #[tokio::main(flavor = "current_thread")]
# async fn main() {
let manager = AsyncDatabaseManager::new("sqlite+aiosqlite:///:memory:", DatabaseOptions::default());
assert!(!manager.is_connected());

manager.connect().await.unwrap();
assert!(manager.health_check().await);

let connection = manager.connection().unwrap();
# let _ = connection;
manager.disconnect().await.unwrap();
# }
```

A URL do Python serve como está: `sqlite+aiosqlite:///./app.db` abre
`./app.db`, e `postgresql+asyncpg://...` vira `postgresql://...`. As opções
(`pool_size`, `max_overflow`, `pool_recycle`, `sqlite_wal`,
`sqlite_busy_timeout`, `sqlite_foreign_keys`) têm os nomes e os padrões do
Python.

!!! tip "SQLite em memória"
    Com `:memory:`, cada conexão do pool abriria um banco próprio e vazio.
    O manager troca a URL por um banco em memória compartilhado, então uma
    tabela criada numa conexão aparece em todas.

O `db_url_safe()` e o `Debug` do manager escondem a senha:
`postgresql://app:***@db/app`.

## O model

No Python, todo model herda de `BaseModel` e ganha `id`, `is_active`,
`created_at` e `updated_at`. Aqui o atributo `#[model]` faz o mesmo sobre um
model do SeaORM:

```rust
mod product {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "ProductModel")]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "product")]
    pub struct Model {
        pub name: String,
        pub price: Option<i64>,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

use sea_orm::{ActiveModelTrait, ConnectionTrait, DbBackend, Schema, Set};
use tempest_rust_sdk::db::{AsyncDatabaseManager, DatabaseOptions};

# #[tokio::main(flavor = "current_thread")]
# async fn main() {
let manager = AsyncDatabaseManager::new("sqlite::memory:", DatabaseOptions::default());
manager.connect().await.unwrap();
let db = manager.connection().unwrap();
db.execute(&Schema::new(DbBackend::Sqlite).create_table_from_entity(product::Entity))
    .await
    .unwrap();

let created = product::ActiveModel {
    name: Set("Notebook".to_owned()),
    ..Default::default()
}
.insert(&db)
.await
.unwrap();

assert!(!created.id.is_nil());
assert!(created.is_active);
assert_eq!(created.created_at, created.updated_at);
# }
```

O atributo vai **acima** do `DeriveEntityModel`. No insert, cada coluna
padrão que você não preencheu recebe o valor do Python: UUID novo, `true` e
o instante atual (em microssegundos, como o `datetime`). No update, o
`updated_at` avança, como o `onupdate` do SQLAlchemy.

| Argumento | Efeito |
| --- | --- |
| `name = "..."` | **Obrigatório.** O nome da classe Python, que vai nas mensagens (`"ProductModel not found"`). |
| `integer_pk` | `id` inteiro autoincrementado, como o `IntegerPrimaryKeyMixin`. |
| `soft_delete` | Acrescenta `deleted_at`. |
| `custom_behavior` | Não gera o `ActiveModelBehavior`. Escreva o seu e chame `tempest_rust_sdk::db::stamp` no `before_save`. |

## Filtros

No Python, o repository recebe `filters` como um dicionário. Aqui é o mesmo
dicionário, em JSON: o `Filters`, que é o que o `get_conditions()` de um
filtro de paginação devolve. As chaves seguem as convenções do Python:

```rust
# mod product {
#     use sea_orm::entity::prelude::*;
#     #[tempest_rust_sdk::db::model(name = "ProductModel")]
#     #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#     #[sea_orm(table_name = "product")]
#     pub struct Model {
#         pub name: String,
#         pub category: Option<String>,
#         pub price: Option<i64>,
#     }
#     #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
#     pub enum Relation {}
# }
use sea_orm::{DbBackend, EntityTrait, QueryFilter, QueryTrait};
use serde_json::json;
use tempest_rust_sdk::db::filters_condition;

let filters = json!({"category": ["books", "games"], "price__gte": 10, "name": "50%"});
let condition = filters_condition::<product::Entity>(filters.as_object().unwrap()).unwrap();

let sql = product::Entity::find()
    .filter(condition)
    .build(DbBackend::Sqlite)
    .to_string();
assert!(sql.contains(r#""product"."category" IN ('books', 'games')"#));
assert!(sql.contains(r#""product"."price" >= 10"#));
assert!(sql.contains(r#"LOWER("product"."name") LIKE '%50\%%' ESCAPE '\'"#));
```

| Chave | Condição |
| --- | --- |
| `coluna` | igualdade; `null` é `IS NULL`; array é `IN`; booleano é `IS` |
| `name` com texto | contém, sem diferenciar maiúscula, com `%` e `_` literais |
| `coluna` com `AAAA-MM-DD` numa data ou timestamp | o dia inteiro, `date(coluna) = valor` |
| `coluna__gt`, `__gte`, `__lt`, `__lte`, `__ne` | comparação; `__ne` com `null` é `IS NOT NULL` |
| `coluna__in`, `__notin`, `__not_in` | pertence ou não; um valor solto vira lista de um |
| `coluna__between` | `[lo, hi]`, nessa ordem |
| `coluna__iexact` | igualdade sem diferenciar maiúscula |
| `coluna__like`, `__ilike` | o padrão do cliente, sem escape |
| `coluna__contains`, `__icontains`, `__startswith`, `__endswith` | trecho, prefixo, sufixo; sem diferenciar maiúscula e com escape |
| `coluna__isnull` | `IS NULL` se verdadeiro, `IS NOT NULL` se falso |
| `start_in`, `end_in` | o intervalo de dias da coluna `date`, ou de `created_at` |

!!! warning "Chave errada é erro, não filtro ignorado"
    `{"usr_id": 1}` responde `422 UNKNOWN_FILTER_KEY`. Ignorar a chave faria
    a consulta devolver **todas** as linhas, e um `delete_many` apagaria a
    tabela. Pelo mesmo motivo, `{"price__between": [1]}` responde
    `422 INVALID_FILTER_VALUE`.

`null` num operador que não o expressa (`{"price__gt": null}`) descarta a
condição e registra um aviso no `tracing` com a chave, como o
`DroppedFilterWarning` do Python.

## Q

`Q` combina condições com `&`, `|` e `!`, como no Python:

```rust
# mod product {
#     use sea_orm::entity::prelude::*;
#     #[tempest_rust_sdk::db::model(name = "ProductModel")]
#     #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#     #[sea_orm(table_name = "product")]
#     pub struct Model {
#         pub status: String,
#         pub role: String,
#     }
#     #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
#     pub enum Relation {}
# }
use serde_json::json;
use tempest_rust_sdk::db::Q;

let open = Q::new(json!({"status": "open"})) | Q::new(json!({"status": "pending"}));
let tree = open & !Q::new(json!({"role": "guest"}));

assert!(tree.resolve::<product::Entity>().unwrap().is_some());
assert!(Q::new(json!({"usr_id": 1})).resolve::<product::Entity>().is_err());
```

Uma condição pronta do SeaORM, escrita com as colunas tipadas, também serve
onde o repository aceita `Q`: o `Where` recebe os dois.

## O repository

`BaseRepository` é o repository genérico do Python. Ele recebe uma conexão
do SeaORM e o model, e já sabe ler, paginar, buscar e escrever:

```rust
# mod product {
#     use sea_orm::entity::prelude::*;
#     #[tempest_rust_sdk::db::model(name = "ProductModel")]
#     #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#     #[sea_orm(table_name = "product")]
#     pub struct Model {
#         #[sea_orm(unique)]
#         pub sku: String,
#         pub name: String,
#     }
#     #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
#     pub enum Relation {}
# }
use sea_orm::{ConnectionTrait, DbBackend, Schema, Set};
use serde_json::json;
use tempest_rust_sdk::db::{
    AsyncDatabaseManager, BaseRepository, DatabaseOptions, GetOptions, PaginateOptions,
};

# #[tokio::main(flavor = "current_thread")]
# async fn main() {
# let manager = AsyncDatabaseManager::new("sqlite::memory:", DatabaseOptions::default());
# manager.connect().await.unwrap();
let db = manager.connection().unwrap();
# db.execute(&Schema::new(DbBackend::Sqlite).create_table_from_entity(product::Entity)).await.unwrap();
let products = BaseRepository::<product::Entity>::new(&db);

let created = products
    .add(product::ActiveModel {
        sku: Set("A1".to_owned()),
        name: Set("Notebook".to_owned()),
        ..Default::default()
    })
    .await
    .unwrap();

let page = products
    .paginate(json!({"name": "note"}).as_object().unwrap(), PaginateOptions::default())
    .await
    .unwrap();
assert_eq!((page.total, page.pages), (1, 1));

let duplicate = products
    .add(product::ActiveModel {
        sku: Set("A1".to_owned()),
        name: Set("Outro".to_owned()),
        ..Default::default()
    })
    .await
    .unwrap_err();
assert_eq!((duplicate.status_code, duplicate.message.as_str()), (409, "Conflict creating ProductModel"));

products.delete(created.id).await.unwrap();
let missing = products.get_by_id(created.id, GetOptions::default()).await.unwrap_err();
assert_eq!(missing.message, "ProductModel not found");
# }
```

Os argumentos opcionais do Python viram structs de opções com os mesmos
nomes e `Default`: `GetOptions`, `ListOptions`, `PaginateOptions`,
`CursorPaginateOptions`, `SearchOptions` e `WhereOptions`. O `where=` do
Python é `where_`, porque `where` é palavra reservada.

| Método | Devolve | Erro |
| --- | --- | --- |
| `get`, `get_by_id` | o registro | 404 com a mensagem configurada |
| `get_or_none`, `first` | `Option` | — |
| `exists`, `count` | `bool`, `u64` | — |
| `list`, `search` | `Vec` (vazio é sucesso) | busca sem coluna ou com coluna secreta: 422 |
| `paginate` | `BasePaginationSchema` | `PAGE_SIZE_TOO_LARGE`, `ORDER_BY_NOT_ALLOWED` |
| `cursor_paginate` | `CursorPaginationSchema` | os mesmos, e 422 para cursor inválido |
| `add`, `add_all`, `update` | o registro como ficou no banco | 409 em violação de restrição |
| `delete`, `soft_delete`, `restore` | `()`, o registro | 404 |
| `delete_many` | quantas linhas | — |

O cursor sai igual ao do Python, byte a byte: um cliente pode começar a
rolagem num backend e continuar no outro.

### Limites e mensagens

`RepositoryOptions` tem os argumentos do construtor Python:
`orderable_columns`, `max_page_size`, `searchable_columns`, as fábricas de
exceção (`not_found_exception`, `conflict_exception` e as por operação) e as
mensagens. Use `BaseRepository::with_options`, que recusa uma coluna que o
model não tem: um erro de digitação na lista bloquearia a coluna em toda
requisição.

### Transação

O repository sobre o pool grava cada escrita na hora. Para várias escritas
num bloco só, abra uma transação e crie o repository sobre ela:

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
# use sea_orm::{ConnectionTrait, DbBackend, Schema, Set};
# use tempest_rust_sdk::db::{AsyncDatabaseManager, BaseRepository, DatabaseOptions, Filters, WhereOptions};
# fn named(name: &str) -> product::ActiveModel {
#     product::ActiveModel { name: Set(name.to_owned()), ..Default::default() }
# }
# #[tokio::main(flavor = "current_thread")]
# async fn main() -> Result<(), tempest_rust_sdk::AppError> {
# let manager = AsyncDatabaseManager::new("sqlite::memory:", DatabaseOptions::default());
# manager.connect().await.unwrap();
# let db = manager.connection().unwrap();
# db.execute(&Schema::new(DbBackend::Sqlite).create_table_from_entity(product::Entity)).await.unwrap();
let products = BaseRepository::<product::Entity>::new(&db);

let transaction = products.transaction().await?;
let inside = BaseRepository::<product::Entity, _>::new(&transaction);
inside.add(named("Caneta")).await?;
inside.add(named("Lápis")).await?;
transaction.commit().await.unwrap();

assert_eq!(products.count(&Filters::new(), WhereOptions::default()).await?, 2);
# Ok(())
# }
```

Dentro de uma transação, `savepoint()` abre um ponto de retorno: desfazer o
savepoint desfaz só o que veio depois dele. `add_all` já roda numa transação
própria: entra tudo ou nada.

!!! note "O que não veio do Python"
    `commit`, `flush`, `rollback` e `autocommit`: no SeaORM cada escrita no
    pool já é confirmada, e uma transação se confirma ou desfaz pelo próprio
    objeto. `with_` (carregar relacionamentos) entra junto com as relações.
    As escritas em lote (`bulk_update`, `bulk_upsert`) estão no roadmap de
    versões seguintes. Auditoria e outbox têm página própria:
    [Auditoria, outbox e event sourcing](events.md).

## Diferente do Python

- Um valor que não cabe no tipo da coluna (`{"price__between": ["x", 1]}`
  numa coluna inteira) responde `422 INVALID_FILTER_VALUE`. O Python manda
  para o banco, que devolve nenhuma linha no SQLite e erro 500 no
  PostgreSQL.
- O `ilike` e afins passam o **padrão** para minúsculas no Rust, com
  Unicode, então a busca `"CAFÉ"` acha `"café"` também no SQLite. A
  **coluna** continua no `lower()` do SQLite, que só conhece ASCII: uma
  linha gravada como `"CAFÉ"` não é achada por `"café"` no SQLite, aqui nem
  no Python. No PostgreSQL os dois acham.

- Um cursor que não decodifica responde `422 VALIDATION_ERROR`
  (`"Invalid cursor"`). No Python é um `ValueError`, que vira 500
  ([tempest-fastapi-sdk#946](https://github.com/mauriciobenjamin700/tempest-fastapi-sdk/issues/946)).

!!! warning "Cursor por coluna anulável perde linhas"
    Com `order_by` numa coluna que aceita `NULL`, as linhas com `NULL`
    ficam fora das páginas seguintes. O defeito é do keyset e está nos dois
    SDKs, que geram o mesmo SQL
    ([tempest-fastapi-sdk#947](https://github.com/mauriciobenjamin700/tempest-fastapi-sdk/issues/947)).
    Até a correção, pagine por cursor só em coluna `NOT NULL`.

## Recapitulando

- Uma feature por driver; a URL do Python serve.
- `#[model(name = "...")]` acrescenta as colunas do `BaseModel` e preenche
  os padrões.
- `Filters` é o dicionário do Python, com as mesmas chaves e os mesmos
  erros; `Q` combina condições.
- `BaseRepository` lê, pagina, busca e escreve com as mensagens e os
  erros do Python; o cursor é o mesmo byte a byte.
