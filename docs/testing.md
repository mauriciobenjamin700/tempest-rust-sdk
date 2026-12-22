# Testes

O módulo `testing` (feature `testing`, que inclui a `sqlite`) traz o que todo
teste de serviço repete: um banco com as tabelas criadas, só daquele teste, e
uma fábrica de linhas com valores padrão. Não depende de framework de teste;
chame de dentro do `#[tokio::test]`.

```toml
[dev-dependencies]
tempest-rust-sdk = { version = "0.0.0", features = ["testing"] }
tokio = { version = "1", features = ["macros", "rt"] }
```

## Um banco por teste

`make_test_database` abre o banco e cria as tabelas que você registrar no
`SchemaBuilder` do SeaORM, em ordem de chave estrangeira. O SQLite em memória
é **privado** a cada chamada, então os testes rodam em paralelo sem ver as
linhas uns dos outros, e o banco some quando o manager sai de escopo.

```rust
use sea_orm::entity::prelude::*;
use tempest_rust_sdk::testing::{TestDatabaseOptions, make_test_database};

mod product {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "ProductModel")]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "product")]
    pub struct Model {
        pub name: String,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

# tokio::runtime::Runtime::new().unwrap().block_on(async {
let database = make_test_database(&TestDatabaseOptions::default(), |schema| {
    schema.register(product::Entity)
})
.await
.expect("banco");
let connection = database.connection().expect("conectado");
assert_eq!(product::Entity::find().count(&connection).await.expect("count"), 0);
# });
```

`TestDatabaseOptions` troca a URL (um arquivo, um PostgreSQL de teste), liga o
`echo` e desliga as chaves estrangeiras do SQLite (`foreign_keys: false`).
Arquivo SQLite nunca fica em modo WAL, como no Python.

## Fábrica de linhas

`ModelFactory` recebe os valores padrão como **função do índice** da linha, um
contador da fábrica. É assim que coluna única ganha valor diferente por
linha. Cada chamada recebe um closure que sobrescreve campos daquela linha.

```rust
use sea_orm::Set;
use sea_orm::entity::prelude::*;
use tempest_rust_sdk::testing::{ModelFactory, TestDatabaseOptions, make_test_database, seq};

mod user {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "UserModel")]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "user")]
    pub struct Model {
        #[sea_orm(unique)]
        pub email: String,
        pub is_admin: bool,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

# tokio::runtime::Runtime::new().unwrap().block_on(async {
let database = make_test_database(&TestDatabaseOptions::default(), |schema| {
    schema.register(user::Entity)
})
.await
.expect("banco");
let connection = database.connection().expect("conectado");

let email = seq("user{n}@example.com", 0);
let users = ModelFactory::new(move |n| user::ActiveModel {
    email: Set(email(n)),
    is_admin: Set(false),
    ..Default::default()
});

let alice: user::Model = users
    .create(&connection, |row| row.is_admin = Set(true))
    .await
    .expect("alice");
let batch: Vec<user::Model> = users.create_many(&connection, 3, |_| {}).await.expect("lote");
let draft: user::ActiveModel = users.build(|_| {});

assert_eq!(alice.email, "user0@example.com");
assert_eq!(batch[2].email, "user3@example.com");
# let _ = draft;
# });
```

- `build`: a próxima linha, sem inserir.
- `create`: monta e insere. Dentro de uma transação, a linha some no
  rollback, como o `flush` do Python.
- `create_many`: `count` linhas, cada uma com o seu índice.

A fábrica não inventa valor: coluna obrigatória sem padrão falha no insert.

!!! note "`seq` só troca `{n}`"
    O `seq` do Python usa `str.format`, que também interpreta `{{`. Aqui só
    `{n}` é trocado, e o resto do texto fica como está.

## Recapitulando

- `make_test_database` dá a cada teste um banco com as tabelas criadas.
- `ModelFactory` monta linhas com padrões por índice e sobrescrita por
  chamada.
- `seq("user{n}@x.com", 0)` gera o valor único mais comum.

Para substituir terceiros (WhatsApp, e-mail, storage) e testar o painel, siga
para [Fakes e verificações de teste](testing-fakes.md).
