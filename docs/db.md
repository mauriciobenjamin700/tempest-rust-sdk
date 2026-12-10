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

### Escrita em lote

Além de `add_all`, o repository tem as escritas do Python que rodam um
comando só, sem carregar as linhas:

| Método | O que faz |
| --- | --- |
| `update_many(models)` | salva vários registros numa transação, com os signals |
| `bulk_update(filters, values)` | `UPDATE ... WHERE`, devolve quantas linhas mudaram |
| `update_returning(filters, values, returning, where_)` | o mesmo, devolvendo as colunas pedidas de cada linha |
| `bulk_create_values(rows)` | `INSERT` de várias linhas, devolve quantas |
| `bulk_upsert(rows, conflict_columns, conflict)` | `INSERT ... ON CONFLICT`, devolve as linhas escritas |
| `delete_batch(ids)` | apaga por id, devolve quantas |

Os valores são um `Values`, com `F` para a conta que o banco faz:
`F::new("stock") - 1` não perde atualização concorrente. No upsert,
`UpsertConflict` diz o que fazer com a linha que já existe: atualizar
tudo, só algumas colunas, escrever expressões (`F::excluded` é o valor que
chegou) ou deixar como está.

### Signals

`connect::<E>(signal, handler)` registra um handler para `PreSave`,
`PostSave`, `PreDelete` ou `PostDelete` de toda escrita de `E` que passa
pelo repository registro a registro (`add`, `add_all`, `update`,
`update_many`, `soft_delete`, `restore`, `delete`). Um `Err` no `PreSave`
cancela a escrita. As escritas em lote não disparam signal, como no Python.

```rust
# mod product {
#     use sea_orm::entity::prelude::*;
#     #[tempest_rust_sdk::db::model(name = "ProductModel")]
#     #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#     #[sea_orm(table_name = "product")]
#     pub struct Model {
#         #[sea_orm(unique)]
#         pub sku: String,
#         pub stock: i32,
#     }
#     #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
#     pub enum Relation {}
# }
use std::sync::Arc;

use sea_orm::{ConnectionTrait, DbBackend, Schema};
use serde_json::{Map, Value, json};
use tempest_rust_sdk::db::{
    AsyncDatabaseManager, BaseRepository, DatabaseOptions, F, RepositorySignalEnum, SignalInstance,
    UpsertConflict, Values, connect,
};

fn row(value: Value) -> Map<String, Value> {
    value.as_object().unwrap().clone()
}

# #[tokio::main(flavor = "current_thread")]
# async fn main() -> Result<(), tempest_rust_sdk::AppError> {
# let manager = AsyncDatabaseManager::new("sqlite::memory:", DatabaseOptions::default());
# manager.connect().await.unwrap();
# let db = manager.connection().unwrap();
# db.execute(&Schema::new(DbBackend::Sqlite).create_table_from_entity(product::Entity)).await.unwrap();
connect::<product::Entity>(
    RepositorySignalEnum::PostSave,
    Arc::new(|instance| {
        Box::pin(async move {
            if let SignalInstance::Stored(row) = instance {
                tracing::info!(sku = row.sku, "saved");
            }
            Ok(())
        })
    }),
);

let repo: BaseRepository<'_, product::Entity> = BaseRepository::new(&db);
repo.bulk_create_values(&[row(json!({"sku": "a", "stock": 5})), row(json!({"sku": "b", "stock": 1}))])
    .await?;

let changed = repo
    .bulk_update(&row(json!({"sku": "a"})), &Values::new().set("stock", F::new("stock") - 1))
    .await?;
assert_eq!(changed, 1);

let written = repo
    .bulk_upsert(
        &[row(json!({"sku": "b", "stock": 3}))],
        &["sku"],
        &UpsertConflict::Set(Values::new().set("stock", F::new("stock") + F::excluded("stock"))),
    )
    .await?;
assert_eq!(written[0].stock, 4);
# Ok(())
# }
```

### Leituras de sincronização e busca

- `resolve(ModelRef::Id(..) | ModelRef::Model(..))` devolve a linha: busca
  pelo id ou devolve a que já veio.
- `exists_excluding(filtros, Some(id))` diz se **outra** linha casa: a
  checagem de campo único no update.
- `changes_since(since, opções)` é o pull de delta sync de um cliente
  offline-first: linhas com `updated_at > since`, da mais antiga para a mais
  nova, paginadas por cursor. Guarde o `server_time` da resposta (não o
  maior `updated_at`) como o próximo `since`. Ele fica
  `DEFAULT_SYNC_WATERMARK_LAG` (5 s) atrás do início da consulta, então uma
  linha pode chegar duas vezes: aplique por `id`. Com `soft_delete`, as
  apagadas vêm como lápide, salvo `include_deleted: false`.
- `full_text_search` usa `to_tsvector`/`websearch_to_tsquery`/`ts_rank` no
  PostgreSQL (`comprou` acha `comprar`, `"frase exata"` e `-fora`) e ordena
  pela relevância; em outro banco vira o `search`, sem ranking.
  `supports_full_text()` diz qual dos dois.

```rust
# mod note {
#     use sea_orm::entity::prelude::*;
#     #[tempest_rust_sdk::db::model(name = "NoteModel", soft_delete)]
#     #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#     #[sea_orm(table_name = "note")]
#     pub struct Model {
#         #[sea_orm(unique)]
#         pub slug: String,
#         pub title: String,
#     }
#     #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
#     pub enum Relation {}
# }
# use sea_orm::{ConnectionTrait, DbBackend, Schema, Set};
use serde_json::json;
use tempest_rust_sdk::db::{
    AsyncDatabaseManager, BaseRepository, ChangesSinceOptions, DatabaseOptions,
    FullTextSearchOptions,
};
# #[tokio::main(flavor = "current_thread")]
# async fn main() -> Result<(), tempest_rust_sdk::AppError> {
# let manager = AsyncDatabaseManager::new("sqlite::memory:", DatabaseOptions::default());
# manager.connect().await.unwrap();
# let db = manager.connection().unwrap();
# db.execute(&Schema::new(DbBackend::Sqlite).create_table_from_entity(note::Entity)).await.unwrap();
let repo: BaseRepository<'_, note::Entity> = BaseRepository::new(&db);
let saved = repo
    .add(note::ActiveModel {
        slug: Set("cafe".to_owned()),
        title: Set("Café com leite".to_owned()),
        ..Default::default()
    })
    .await?;

let filters = json!({"slug": "cafe"}).as_object().unwrap().clone();
assert!(!repo.exists_excluding(&filters, Some(json!(saved.id.to_string()))).await?);

let first = repo.changes_since(None, ChangesSinceOptions::default()).await?;
assert_eq!(first.items.len(), 1);
let next = repo.changes_since(Some(first.server_time), ChangesSinceOptions::default()).await?;
assert!(next.items.len() <= 1);

let found = repo
    .full_text_search("café", &["title"], FullTextSearchOptions::default())
    .await?;
assert_eq!(found.len(), 1);
# Ok(())
# }
```

### Multi-tenant

Num banco compartilhado entre clientes, cada linha leva um `tenant_id`, e um
`WHERE tenant_id = ?` esquecido vaza dado de outro cliente.
`for_tenant(tenant_id)` prende o repository a um tenant: toda leitura ganha
o filtro, todo insert grava o tenant (por cima do que veio), o upsert só
atualiza linha do próprio tenant, e update ou delete de linha alheia
responde 404. Mover uma linha para outro tenant é recusado com 500. Outra
coluna: `for_tenant_field("empresa_id", id)`.

```rust
# mod item {
#     use sea_orm::entity::prelude::*;
#     #[tempest_rust_sdk::db::model(name = "ItemModel")]
#     #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#     #[sea_orm(table_name = "item")]
#     pub struct Model {
#         pub tenant_id: Uuid,
#         pub name: String,
#     }
#     #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
#     pub enum Relation {}
# }
# use sea_orm::{ConnectionTrait, DbBackend, Schema, Set};
use serde_json::Map;
use tempest_rust_sdk::db::{
    AsyncDatabaseManager, BaseRepository, DatabaseOptions, ListOptions, TenantScopedRepository,
};
use uuid::Uuid;
# #[tokio::main(flavor = "current_thread")]
# async fn main() -> Result<(), tempest_rust_sdk::AppError> {
# let manager = AsyncDatabaseManager::new("sqlite::memory:", DatabaseOptions::default());
# manager.connect().await.unwrap();
# let db = manager.connection().unwrap();
# db.execute(&Schema::new(DbBackend::Sqlite).create_table_from_entity(item::Entity)).await.unwrap();
let (acme, globex) = (Uuid::new_v4(), Uuid::new_v4());
let mine: TenantScopedRepository<'_, item::Entity> =
    BaseRepository::new(&db).for_tenant(acme).expect("tenant_id column");
let theirs: TenantScopedRepository<'_, item::Entity> =
    BaseRepository::new(&db).for_tenant(globex).expect("tenant_id column");

let row = mine
    .add(item::ActiveModel { tenant_id: Set(globex), name: Set("Pedido".to_owned()), ..Default::default() })
    .await?;
assert_eq!(row.tenant_id, acme);
assert!(theirs.list(&Map::new(), ListOptions::default()).await?.is_empty());
assert!(theirs.delete(row.id).await.is_err());
# Ok(())
# }
```

!!! warning "Query à mão não tem escopo"
    O filtro entra nos métodos do repository. Uma consulta montada direto
    na conexão precisa do `tenant_id` no `WHERE` por conta própria.

## Diagnóstico de queries

`SlowQueryLogger` loga todo statement que passa do limite (500 ms por
padrão), no formato do Python: `slow query: 612.3ms >= 500.0ms threshold |
SELECT ...`. Parâmetros ficam fora do log salvo `log_parameters: true` (só
em desenvolvimento: carregam dado pessoal); `explain: true` anexa o plano.
Use `attach_to(&manager)` antes de distribuir conexões: só as conexões
obtidas depois do `attach` são medidas.

`explain_queries(&db, analyze, |db| async { ... })` roda o bloco e devolve
o plano de cada statement que ele executou. No PostgreSQL, `SELECT` sai com
`EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON)` (tempo e linhas reais) e escrita
só com `EXPLAIN`, sem executar de novo; no SQLite, `EXPLAIN QUERY PLAN`,
que diz o índice usado e mais nada (`ExplainDetailEnum::PlanOnly`).

```rust
# mod item {
#     use sea_orm::entity::prelude::*;
#     #[tempest_rust_sdk::db::model(name = "ItemModel")]
#     #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#     #[sea_orm(table_name = "item")]
#     pub struct Model {
#         pub name: String,
#     }
#     #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
#     pub enum Relation {}
# }
# use sea_orm::{ColumnTrait, ConnectionTrait, DbBackend, EntityTrait, QueryFilter, Schema};
use tempest_rust_sdk::db::{
    AsyncDatabaseManager, DatabaseOptions, SlowQueryLogger, SlowQueryOptions, explain_queries,
};
# #[tokio::main(flavor = "current_thread")]
# async fn main() {
let manager = AsyncDatabaseManager::new("sqlite::memory:", DatabaseOptions::default());
manager.connect().await.unwrap();
SlowQueryLogger::new(SlowQueryOptions { threshold_ms: 200.0, ..Default::default() })
    .attach_to(&manager);
let db = manager.connection().unwrap();
# db.execute(&Schema::new(DbBackend::Sqlite).create_table_from_entity(item::Entity)).await.unwrap();

let (rows, report) = explain_queries(&db, true, |db| async move {
    item::Entity::find().filter(item::Column::Name.eq("x")).all(&db).await
})
.await;
assert!(rows.unwrap().is_empty());
assert_eq!(report.plans[0].plan_text, "SCAN item");
println!("{}", report.report());
# }
```

## Enums no PostgreSQL

O *schema sync* do SeaORM cria o tipo `ENUM` uma vez e nunca mais mexe
nele: mudou a lista de membros, o sync tenta `CREATE TYPE` de novo e o
PostgreSQL recusa. `EnumSync` roda antes. Ele lê os membros em `pg_enum`,
compara com as entidades e, para cada tipo diferente, troca o tipo:
renomeia o antigo para `<nome>__old`, cria o novo, converte cada coluna
via texto (o `DEFAULT` sai antes e volta depois) e apaga o antigo. É DDL
comum, então tudo roda numa transação, e dá para remover e reordenar
membro, coisa que `ALTER TYPE ... ADD VALUE` não faz. Tipo renomeado nas
entidades, com as colunas ainda no nome antigo, vira `ALTER TYPE ...
RENAME TO`.

O `register` do projeto gerado pelo `tempest new` serve aos dois:
`models::register(EnumSync::new()).sync(db)` e depois
`models::register(db.get_schema_builder()).sync(db)`. Fora do PostgreSQL
o `EnumSync` não faz nada: o SeaORM não grava enum no schema do SQLite.

```rust
# mod ticket {
#     use sea_orm::entity::prelude::*;
#     #[derive(Clone, Debug, PartialEq, Eq, EnumIter, DeriveActiveEnum)]
#     #[sea_orm(rs_type = "String", db_type = "Enum", enum_name = "ticket_status_enum")]
#     pub enum Status {
#         #[sea_orm(string_value = "open")]
#         Open,
#         #[sea_orm(string_value = "done")]
#         Done,
#     }
#     #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#     #[sea_orm(table_name = "ticket")]
#     pub struct Model {
#         #[sea_orm(primary_key)]
#         pub id: i32,
#         pub state: Status,
#     }
#     #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
#     pub enum Relation {}
#     impl ActiveModelBehavior for ActiveModel {}
# }
use std::collections::BTreeMap;
use tempest_rust_sdk::db::{
    EnumColumnRef, EnumSync, RegisterEntity, postgresql_replace_statements,
};

let sync = EnumSync::new().register(ticket::Entity);
assert_eq!(sync.declared()[0].name, "ticket_status_enum");
assert_eq!(sync.declared()[0].values, ["open", "done"]);

let statements = postgresql_replace_statements(
    "ticket_status_enum",
    &["open".to_owned(), "in_progress".to_owned(), "done".to_owned()],
    &[EnumColumnRef::new("ticket", "state")],
    &[],
    &BTreeMap::new(),
);
assert_eq!(statements[0], "ALTER TYPE ticket_status_enum RENAME TO ticket_status_enum__old");
assert_eq!(statements.last().unwrap(), "DROP TYPE ticket_status_enum__old");
```

!!! warning "Membro removido em uso"
    Remover um membro que ainda está em alguma linha faz a conversão
    falhar. A transação volta inteira e o `sync` devolve o erro do banco.
    Para renomear membro, aplique a mudança com `apply_enum_change` e um
    `value_map` (`antigo → novo`).

## Backup e restore

`DatabaseBackup` faz o que `tempest db backup` e `tempest db restore`
fazem no Python. No PostgreSQL chama `pg_dump`, `pg_restore` ou `psql`; o
formato vem da extensão (`.dump` é o custom `-Fc`, `.sql` é texto). Com
`Some("container")`, as ferramentas rodam dentro do container via
`docker exec -i`. No SQLite, copia o arquivo.

A senha vai em `PGPASSWORD`, nunca na linha de comando. O dump sai com
modo `0o600` numa pasta `0o700`: ele carrega hash de senha e segredo TOTP.
Sem `output`, o arquivo vai para `backups/<banco>_<AAAAMMDD-HHMMSS>.<ext>`.
O `restore` limpa antes por padrão (`--clean --if-exists`, ou recria o
schema `public` para `.sql`); `clean: false` aplica por cima.

```rust
use std::path::Path;
use tempest_rust_sdk::db::{BackupError, DatabaseBackup};

# fn main() -> Result<(), BackupError> {
let dir = std::env::temp_dir().join(format!("tempest-doc-backup-{}", std::process::id()));
std::fs::create_dir_all(&dir)?;
std::fs::write(dir.join("app.db"), b"sqlite bytes")?;
let url = format!("sqlite+aiosqlite:///{}", dir.join("app.db").display());

let backup = DatabaseBackup::new(&url, None);
let written = backup.backup(Some(&dir.join("backups/app.sqlite")), None)?;
backup.restore(&written, true)?;

let missing = DatabaseBackup::new("postgresql://app@db/shop", None)
    .restore(Path::new("nope.dump"), true)
    .unwrap_err();
assert_eq!(missing.to_string(), "backup file not found: nope.dump");
# std::fs::remove_dir_all(&dir)?;
# Ok(())
# }
```

!!! warning "Chamada bloqueante"
    `backup` e `restore` esperam o processo filho e a cópia. Em código
    async, rode dentro de `tokio::task::spawn_blocking`.

## Webhook inbox

O provedor reenvia o webhook até ver um `2xx`, e o mesmo evento pode chegar
mais de uma vez. O `WebhookInbox` é o espelho do outbox no lado de quem
recebe: a rota grava o evento cru e responde `200`; um worker processa
depois, uma vez só.

1. `record` grava por `(provider, external_id)`. A entrega repetida não grava
   nada e devolve `None`; responda `200` do mesmo jeito.
2. `claim` passa a linha de `received` para `processing` com um `UPDATE`
   condicional: dois workers não ganham a mesma linha.
3. `process` roda o handler numa transação que também marca `processed`.
   Erro devolve a linha com backoff exponencial; esgotado o `max_attempts`,
   ela fica `failed` de vez.

A tabela vem de `#[model(..., webhook_event)]`; crie junto os índices de
`webhook_event_indexes`, que trazem o `UNIQUE (provider, external_id)`.

```rust
# mod event {
#     use sea_orm::entity::prelude::*;
#     #[tempest_rust_sdk::db::model(name = "WebhookEventModel", webhook_event)]
#     #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#     #[sea_orm(table_name = "webhook_events")]
#     pub struct Model {}
#     #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
#     pub enum Relation {}
# }
# use std::sync::Arc;
# use sea_orm::{ConnectionTrait, DbBackend, Schema};
use serde_json::json;
use tempest_rust_sdk::db::{
    AsyncDatabaseManager, DatabaseOptions, WebhookEventStatusEnum, WebhookHandler, WebhookInbox,
    WebhookInboxOptions, webhook_event_indexes,
};
# #[tokio::main(flavor = "current_thread")]
# async fn main() -> Result<(), tempest_rust_sdk::AppError> {
# let manager = AsyncDatabaseManager::new("sqlite::memory:", DatabaseOptions::default());
# manager.connect().await.unwrap();
# let db = manager.connection().unwrap();
# db.execute(&Schema::new(DbBackend::Sqlite).create_table_from_entity(event::Entity)).await.unwrap();
for index in webhook_event_indexes::<event::Entity>() {
    db.execute(&index).await.unwrap();
}
let inbox: WebhookInbox<event::Entity> =
    WebhookInbox::new(db.clone(), WebhookInboxOptions::default());

let first = inbox.record("stripe", "evt_1", "charge.paid", json!({"amount": 10})).await?;
let again = inbox.record("stripe", "evt_1", "charge.paid", json!({"amount": 10})).await?;
assert!(first.is_some());
assert_eq!(again, None);

let handler: WebhookHandler<event::Model> = Arc::new(|event, _transaction| {
    Box::pin(async move {
        println!("{} {}", event.event_type, event.payload);
        Ok(())
    })
});
let report = inbox.drain_once(&handler, 100).await?;
assert_eq!(report.processed, vec![first.unwrap()]);
let stored = inbox.get(first.unwrap()).await?.unwrap();
assert_eq!(stored.status, WebhookEventStatusEnum::Processed.as_str());
# Ok(())
# }
```

`drain_once` é a varredura: devolve ao fluxo as linhas presas em
`processing` há mais de `stale_after` (o worker morreu) e processa as que
venceram.

!!! tip "Crie a tabela antes de abrir o pool"
    O SQLite resolve o `ON CONFLICT` com o schema que a conexão já leu.
    Conexão do pool aberta antes do `CREATE INDEX` responde `ON CONFLICT
    clause does not match`. Rode a migration antes de subir o serviço.

## Erros de integridade

`parse_integrity_error` lê o erro do banco e diz qual constraint recusou a
escrita: tipo, nome, tabela e colunas. Serve para responder `409
{"code": "EMAIL_TAKEN"}` sem regex própria por dialeto. No PostgreSQL os
campos estruturados do servidor (SQLSTATE, detail, constraint) valem mais
que a frase, então mensagem traduzida ainda classifica.

```rust
use tempest_rust_sdk::db::{IntegrityViolationEnum, parse_integrity_message};

let failure = parse_integrity_message("UNIQUE constraint failed: users.email");
assert_eq!(failure.kind, IntegrityViolationEnum::Unique);
assert_eq!(failure.table.as_deref(), Some("users"));
assert_eq!(failure.column(), Some("email"));
```

`describe_database_error` monta uma linha de log com constraint, tabela e
colunas, sem o texto do servidor, que pode trazer os valores da linha.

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
- `bulk_upsert` devolve as linhas escritas; o `returning="count"`/`"ids"` do Python é o `len()` e o `id` delas. Linhas com conjuntos de colunas diferentes viram mais de um `INSERT`, na mesma transação.
- `dialect_insert` não existe: o `OnConflict` do SeaORM já escreve o dialeto.
- O handler de signal é sempre `async` e recebe `SignalInstance` (o active model no `PreSave`, o model nos outros); não há herança de model para propagar o registro.
- `WebhookInbox::new` recebe `NonZeroU32` e `Duration`: `max_attempts < 1` e `stale_after <= 0` não compilam. O handler recebe a `DatabaseTransaction`; o erro dele vira o `last_error` pelo `Display`, sem o nome do tipo da exceção.
- `describe_database_error` não traz o `driver=`: o tipo do driver Rust não é o do Python.
- `SlowQueryLogger` mede pelo callback de métrica do SeaORM, por handle de conexão: um handle clonado antes do `attach` não é medido. O `params=` sai no `Debug` dos valores, não no `repr` do Python. O `QueryPlan.sql` é o SQL do SeaORM, não o do SQLAlchemy.
- `DatabaseBackup` é só a biblioteca: o grupo `tempest db` da CLI não foi portado (D45). As chamadas são síncronas, como no Python.
- `EnumSync` porta só a detecção e a troca de tipo do `enum_migrations`; a metade Alembic (render, operações de `CHECK`, hooks de autogenerate) não tem par, o schema vem do *schema sync*. O `sync` aplica sem `value_map`, como o `sync_enum_types`.

## Recapitulando

- Uma feature por driver; a URL do Python serve.
- `#[model(name = "...")]` acrescenta as colunas do `BaseModel` e preenche
  os padrões.
- `Filters` é o dicionário do Python, com as mesmas chaves e os mesmos
  erros; `Q` combina condições.
- `BaseRepository` lê, pagina, busca e escreve com as mensagens e os
  erros do Python; o cursor é o mesmo byte a byte.
- `bulk_update`, `bulk_upsert` e afins escrevem em lote com `Values` e `F`; `connect` registra signals.
- `WebhookInbox` recebe webhook uma vez só; `parse_integrity_error` diz qual constraint recusou a escrita.
- `changes_since` é o pull de delta sync; `full_text_search` ranqueia no PostgreSQL.
- `for_tenant` prende o repository a um tenant em toda leitura e escrita.
- `SlowQueryLogger` acha query lenta; `explain_queries` mostra o plano.
- `DatabaseBackup` faz backup e restore com as ferramentas do próprio banco.
- `EnumSync` atualiza os tipos `ENUM` do PostgreSQL antes do schema sync.
