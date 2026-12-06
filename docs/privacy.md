# Privacidade: exportar e apagar o titular

A LGPD (art. 18) e o GDPR (art. 15 e 17) dão ao titular o direito de pedir
**tudo** o que o serviço guarda sobre ele e de pedir que **tudo** seja
apagado. O módulo `privacy` é o porte do `tempest_fastapi_sdk.privacy` e tem
duas metades, uma por lugar onde o dado pessoal mora:

- `SubjectGraph` (feature `db`) lê do esquema as tabelas que o `DELETE` da
  linha raiz do titular alcança por `ON DELETE CASCADE`, exporta as linhas
  dele sem as colunas secretas, apaga com prova e lista as chaves
  estrangeiras que quebrariam a exclusão;
- `SubjectObjectStorage` (feature `storage`) guarda todo arquivo do titular
  sob um prefixo só e apaga o prefixo em lote.

```toml
[dependencies]
tempest-rust-sdk = { version = "0.0.0", features = ["sqlite", "storage"] }
```

O Python não tem extra para o módulo: o grafo vem com o SQLAlchemy e o
storage com o cliente. No Rust, cada metade vem com a feature de que depende.

## O esquema vira grafo

Apagar fica barato quando o banco faz o trabalho: toda tabela com linhas do
titular declara uma chave estrangeira com `ON DELETE CASCADE` em direção à
linha raiz (o usuário), e apagar essa linha remove o resto. O
`SubjectGraph` lê esse desenho de volta.

O SQLAlchemy tem um `MetaData` com todas as tabelas; o `SeaORM` não. Aqui o
esquema é uma lista de `TableMetadata`, um por tabela, lido da entidade com
`TableMetadata::of::<Entity>()`: as colunas (tipo, nulidade, chave primária)
e toda relação `belongs_to` que gera chave estrangeira, com o `on_delete`.

```rust
use sea_orm::entity::prelude::*;
use tempest_rust_sdk::privacy::{SubjectGraph, SubjectGraphOptions, TableMetadata};

mod user {
    use sea_orm::entity::prelude::*;

    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "users")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i32,
        pub email: String,
        pub password_hash: String,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    impl ActiveModelBehavior for ActiveModel {}
}

mod order {
    use sea_orm::entity::prelude::*;

    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "orders")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i32,
        pub user_id: i32,
        pub total: f64,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {
        #[sea_orm(
            belongs_to = "super::user::Entity",
            from = "Column::UserId",
            to = "super::user::Column::Id",
            on_delete = "Cascade"
        )]
        User,
    }

    impl ActiveModelBehavior for ActiveModel {}
}

# fn main() {
let graph: SubjectGraph = SubjectGraph::new(
    [TableMetadata::of::<user::Entity>(), TableMetadata::of::<order::Entity>()],
    "users",
    SubjectGraphOptions::default(),
)
.unwrap();

assert_eq!(graph.tables(), ["users", "orders"]);
assert!(graph.violations().is_empty());
assert_eq!(graph.exported_columns("users").unwrap(), ["id", "email"]);
# }
```

`tables()` é o fecho: a raiz primeiro e depois, em largura, cada tabela que
chega à anterior por uma chave em cascata (empate pela ordem do nome). Uma
tabela nova com cascata até a raiz entra no fecho, e portanto na exportação,
sem configuração.

!!! tip "A chave que mora na migration"
    As tabelas do SDK (`user_token_model` e companhia) não declaram relação:
    a chave estrangeira fica na migration, para não depender da entidade de
    usuário do serviço. Para essas, acrescente a chave à mão com
    `TableMetadata::of::<E>().with_foreign_key(ForeignKeyMetadata::new("user_id", "users", "id", Some(OnDeleteAction::Cascade)))`.

## O que fica fora da exportação

Coluna secreta não sai na exportação. É secreta quando:

- o nome contém um dos `secret_markers` (padrão `DEFAULT_SECRET_MARKERS`:
  `hash`, `secret`, `password`, sem diferenciar maiúsculas);
- está marcada com `TableMetadata::with_secret("coluna")`, o
  `info={"secret": True}` do Python;
- está em `SubjectGraphOptions::secret_columns` para a tabela;
- é binária (`Vec<u8>`) e `exclude_binary` está ligado (padrão): um blob não
  é dado que o titular lê, e em base64 vira só volume.

Os valores saem como o `_jsonable` do Python: data e hora em ISO 8601, UUID e
decimal como texto (`"19.90"`, com a escala da coluna), bytes em base64, JSON
como JSON.

## Exportar e apagar

`export`, `count` e `erase` recebem qualquer `ConnectionTrait`: o pool ou
uma transação.

```rust
# use sea_orm::entity::prelude::*;
# use sea_orm::{ActiveValue::Set, TransactionTrait};
# use tempest_rust_sdk::privacy::{SubjectGraph, SubjectGraphOptions, SubjectValues, TableMetadata};
# use tempest_rust_sdk::testing::{TestDatabaseOptions, make_test_database};
# mod user {
#     use sea_orm::entity::prelude::*;
#     #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#     #[sea_orm(table_name = "users")]
#     pub struct Model {
#         #[sea_orm(primary_key)]
#         pub id: i32,
#         pub email: String,
#     }
#     #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
#     pub enum Relation {}
#     impl ActiveModelBehavior for ActiveModel {}
# }
# mod order {
#     use sea_orm::entity::prelude::*;
#     #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#     #[sea_orm(table_name = "orders")]
#     pub struct Model {
#         #[sea_orm(primary_key)]
#         pub id: i32,
#         pub user_id: i32,
#     }
#     #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
#     pub enum Relation {
#         #[sea_orm(belongs_to = "super::user::Entity", from = "Column::UserId", to = "super::user::Column::Id", on_delete = "Cascade")]
#         User,
#     }
#     impl ActiveModelBehavior for ActiveModel {}
# }
# fn main() {
# tokio::runtime::Runtime::new().unwrap().block_on(async {
# let database = make_test_database(&TestDatabaseOptions::default(), |schema| {
#     schema.register(user::Entity).register(order::Entity)
# })
# .await
# .unwrap();
# let connection = database.connection().unwrap();
# user::ActiveModel { id: Set(1), email: Set("ana@example.com".to_owned()) }.insert(&connection).await.unwrap();
# order::ActiveModel { id: Set(7), user_id: Set(1) }.insert(&connection).await.unwrap();
let graph: SubjectGraph = SubjectGraph::new(
    [TableMetadata::of::<user::Entity>(), TableMetadata::of::<order::Entity>()],
    "users",
    SubjectGraphOptions::default(),
)
.unwrap();

let exported = graph.export(&connection, 1, &SubjectValues::new()).await.unwrap();
assert_eq!(exported["orders"][0]["id"], 7);

let transaction = connection.begin().await.unwrap();
let proof = graph.erase(&transaction, 1, &SubjectValues::new()).await.unwrap();
assert!(proof.values().all(|count| *count == 0));
transaction.commit().await.unwrap();
# });
# }
```

`erase` apaga a linha raiz (o banco cascateia o resto) e devolve `count`,
que deve ser `0` em toda tabela. Ele **não** confirma: rode numa transação e
desfaça quando a prova não vier limpa. No SQLite as chaves estrangeiras
precisam estar ligadas, como as conexões do SDK fazem.

### Titular identificado por valor

Um convite enviado **para** o titular guarda o e-mail dele em
`invites.to_email`, mas a chave aponta para quem enviou. `value_matches`
declara essas colunas, e `SubjectValues` traz os valores:

```rust
use std::collections::BTreeMap;
use tempest_rust_sdk::privacy::{SubjectGraphOptions, SubjectValues};

let options = SubjectGraphOptions {
    value_matches: BTreeMap::from([("invites.to_email".to_owned(), "email".to_owned())]),
    ..SubjectGraphOptions::default()
};
let values = SubjectValues::new().with("email", "ana@example.com");
assert!(values.get("email").is_some());
# let _ = options;
```

Passe os mesmos `values` para `export`, `count` e `erase`: sem eles a linha
que é do titular só por valor não é contada, e a prova diz `0` com ela ainda
gravada.

## O que quebra a exclusão

`violations()` lista, ordenado, toda chave estrangeira que aponta para o
fecho sem cascatear: `NO ACTION` e `RESTRICT` fazem o `DELETE` da raiz
falhar, e um `SET NULL` deixa a linha sem dono. O `SET NULL` só é aceito
quando está em `retained` com o motivo (uma nota fiscal que a lei manda
guardar) e a coluna aceita `NULL`. Entrada de `retained` ou `value_matches`
que não aponta para nada também é relatada, para a lista não apodrecer.
Transforme em teste:

```rust
# use tempest_rust_sdk::privacy::{SubjectGraph, SubjectGraphOptions, TableMetadata, ColumnMetadata};
# use sea_orm::sea_query::ColumnType;
# let users = TableMetadata { name: "users".into(), columns: vec![ColumnMetadata { name: "id".into(), column_type: ColumnType::Integer, nullable: false, primary_key: true, secret: false }], foreign_keys: vec![] };
let graph = SubjectGraph::new([users], "users", SubjectGraphOptions::default()).unwrap();
assert_eq!(graph.violations(), Vec::<String>::new());
```

## Arquivos do titular

`SubjectObjectStorage` guarda cada objeto em `<prefixo>/<titular>/<nome>`,
sobre qualquer `SubjectStorageClient` (`LocalObjectStorageClient` ou, com
`minio`, `AsyncMinioClient`). O prefixo do titular termina em `/`: o titular
`1` nunca casa com os objetos do `10`. Nome com `..`, segmento vazio ou `/`
no começo é recusado antes de chegar ao store.

```rust
use std::sync::Arc;
use tempest_rust_sdk::privacy::{
    SubjectObjectStorage, SubjectObjectStorageOptions, SubjectPutOptions, SubjectReadOptions,
};
use tempest_rust_sdk::storage::{LocalObjectStorageClient, LocalStorageOptions};

# tokio::runtime::Runtime::new().unwrap().block_on(async {
# let directory = std::env::temp_dir().join(format!("privacy-doc-pt-{}", std::process::id()));
let client = LocalObjectStorageClient::new(
    &directory,
    "https://api.example.com",
    "segredo",
    LocalStorageOptions::default(),
)
.unwrap();
let storage = SubjectObjectStorage::new(
    Arc::new(client),
    SubjectObjectStorageOptions { prefix: "users".to_owned(), ..Default::default() },
)
.unwrap();

let key = storage.put(42, "avatar.png", &b"PNG"[..], SubjectPutOptions::default()).await.unwrap();
assert_eq!(key, "users/42/avatar.png");
assert_eq!(storage.names(42).await.unwrap(), ["avatar.png"]);
let head = storage.read(42, "avatar.png", SubjectReadOptions { max_bytes: Some(2) }).await.unwrap();
assert_eq!(head, b"PN");
assert_eq!(storage.delete_all(42).await.unwrap(), 1);
assert!(storage.key(42, "../outro").is_err());
# std::fs::remove_dir_all(&directory).ok();
# });
```

`presign`, `presign_put` e `presign_post` assinam links para um objeto do
titular, com o prefixo fixado pelo servidor. `delete_all` lista o prefixo e
apaga em lote; se o store recusar alguma chave, devolve
`StorageError::SubjectErasure` com cada chave recusada (as outras já foram
apagadas).

## Diferente do Python

- No SQLite, o Python lê uma coluna `DateTime(timezone=True)` sem fuso e
  exporta `"2026-01-02T03:04:05.123456"`; o Rust exporta
  `"2026-01-02T03:04:05.123456+00:00"`, como os dois fazem no PostgreSQL.
- Uma entrada de `value_matches` na tabela raiz é relatada por
  `violations()` e ignorada por `erase`; no Python ela passa calada e o
  `erase` apaga **outro** titular cujo valor coincide (D11).
- `presign*` são síncronos (assinar não faz I/O); `put` recebe bytes, não
  arquivo; `SECRET_INFO_KEY` vira `ColumnMetadata::secret`.

## Recapitulando

- `TableMetadata::of::<E>()` lê a entidade; `with_foreign_key` acrescenta a
  chave da migration.
- `SubjectGraph::tables` é o fecho em cascata; `violations` é o guard de CI.
- `export` sai sem segredo; `erase` apaga e devolve a prova, sem confirmar.
- `SubjectObjectStorage` mantém os arquivos do titular sob um prefixo e os
  apaga em lote.
