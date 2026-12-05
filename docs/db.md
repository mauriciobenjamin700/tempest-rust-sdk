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

!!! note "O repository vem a seguir"
    `BaseRepository`, com `paginate`, `cursor_paginate` e as escritas, é a
    próxima fatia. Até lá, `filters_condition` e `Q::resolve` entregam a
    condição para uma consulta do SeaORM.

## Recapitulando

- Uma feature por driver; a URL do Python serve.
- `#[model(name = "...")]` acrescenta as colunas do `BaseModel` e preenche
  os padrões.
- `Filters` é o dicionário do Python, com as mesmas chaves e os mesmos
  erros; `Q` combina condições.
