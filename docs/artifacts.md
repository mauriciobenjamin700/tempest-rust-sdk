# Artefatos versionados

`tempest_rust_sdk::artifacts` é o porte de `tempest_fastapi_sdk.artifacts`
da 1.0.0: um registro de "uma versão atual por nome". Um modelo ONNX, um
pacote de regras ou um arquivo de configuração ganha várias versões
enviadas, e o serviço serve uma.

```toml
[dependencies]
tempest-rust-sdk = { version = "0.2", features = ["sqlite"] }
```

A tabela e o registro pedem `db`; `file_digest` está em todo build;
`object_digest` pede `s3`.

## A tabela

`#[model(..., artifact_version)]` acrescenta as colunas do
`ArtifactVersionMixin` do Python: `name` (`VARCHAR(128)`, com índice),
`version` (`VARCHAR(64)`), `file_key` (`VARCHAR(512)`, a chave no object
storage) e `is_current`.

```rust
mod model_version {
    use sea_orm::entity::prelude::*;
    use tempest_rust_sdk::db::model;

    #[model(name = "ModelVersion", artifact_version)]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "model_versions")]
    pub struct Model {}

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}
```

!!! note "`is_current` não é `is_active`"
    `is_active` é o soft delete do `BaseModel`. Uma versão pode estar ativa
    (não apagada) e não ser a servida. Quem garante uma só `is_current` por
    nome é o `activate`, não uma constraint do banco.

## O registro

`ArtifactRegistry` faz as três operações do padrão:

- `current(name)`: a versão atual do nome, ou `None`;
- `list_current()`: a versão atual de cada nome (`[]` quando nada foi
  ativado);
- `activate(id)`: limpa `is_current` dos irmãos do mesmo nome e marca a
  escolhida, numa transação só. Id inexistente é o `404` do repository.

```rust
# mod model_version {
#     use sea_orm::entity::prelude::*;
#     #[tempest_rust_sdk::db::model(name = "ModelVersion", artifact_version)]
#     #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#     #[sea_orm(table_name = "model_versions")]
#     pub struct Model {}
#     #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
#     pub enum Relation {}
# }
use sea_orm::DatabaseConnection;
use tempest_rust_sdk::AppError;
use tempest_rust_sdk::artifacts::ArtifactRegistry;
use tempest_rust_sdk::db::BaseRepository;
use uuid::Uuid;

async fn publish(db: DatabaseConnection, version: Uuid) -> Result<String, AppError> {
    let registry = ArtifactRegistry::new(BaseRepository::<model_version::Entity>::owned(db));
    let current = registry.activate(version).await?;
    Ok(current.version)
}
```

## O manifesto

`build_manifest_entries` reduz as linhas atuais a `ArtifactManifestEntry`
(`name`, `version`, `file_key`, `sha256`, `size`) e pergunta o
`(sha256, tamanho)` de cada uma a uma função sua. O formato final (URL de
download, envelope) é da aplicação.

```rust
# mod model_version {
#     use sea_orm::entity::prelude::*;
#     #[tempest_rust_sdk::db::model(name = "ModelVersion", artifact_version)]
#     #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#     #[sea_orm(table_name = "model_versions")]
#     pub struct Model {}
#     #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
#     pub enum Relation {}
# }
use sea_orm::DatabaseConnection;
use tempest_rust_sdk::artifacts::{
    ArtifactManifestEntry, ArtifactRegistry, build_manifest_entries, file_digest,
};
use tempest_rust_sdk::core::BoxError;
use tempest_rust_sdk::db::BaseRepository;

async fn manifest(db: DatabaseConnection) -> Result<Vec<ArtifactManifestEntry>, BoxError> {
    let registry = ArtifactRegistry::new(BaseRepository::<model_version::Entity>::owned(db));
    build_manifest_entries(&registry, |row: &model_version::Model| {
        let path = format!("bundled/{}", row.file_key);
        async move { Ok::<_, BoxError>(file_digest(path).await?) }
    })
    .await
}
```

`file_digest(caminho)` e `object_digest(cliente, bucket, chave)` leem em
blocos de 1 MiB, nunca o arquivo inteiro, e memorizam o resultado no
processo pela identidade imutável (o caminho, ou `(bucket, chave)`). A
leitura do disco roda no pool de bloqueio do tokio, como o
`asyncio.to_thread` do Python.

## No painel admin

Com a feature `admin`, `make_activate_artifact_action::<E>()` devolve a
ação customizada `activate_artifact` ("Activate version"): selecione uma
versão na lista e ela vira a atual do seu `name`. Selecionar zero ou mais
de uma volta com aviso e não grava nada.

```rust
mod version {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "ModelVersion", artifact_version)]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "model_versions")]
    pub struct Model {}

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

use tempest_rust_sdk::admin::{AdminModel, AdminModelOptions};
use tempest_rust_sdk::artifacts::make_activate_artifact_action;

fn main() {
    let mut activate = make_activate_artifact_action::<version::Entity>();
    activate.label = "Ativar versão".to_owned();
    let versions = AdminModel::new::<version::Entity>(AdminModelOptions {
        actions: vec![activate],
        ..AdminModelOptions::default()
    })
    .expect("valid options");
    assert!(versions.get_action("activate_artifact").is_some());
}
```

## O que ficou diferente

- `make_activate_artifact_action` recebe nome, rótulo e `dangerous` pelos
  campos da `AdminAction` devolvida, não por argumentos; carimba
  `updated_at` com o relógio do painel (D80).
- `activate` relê a linha depois do commit, em vez do `refresh` da sessão.

## Recapitulando

- `#[model(..., artifact_version)]` declara a tabela; `is_current` marca a
  versão servida.
- `activate` troca a versão atual numa transação.
- O manifesto junta as linhas atuais e o digest que você escolhe; os
  digests são memorizados por identidade.
