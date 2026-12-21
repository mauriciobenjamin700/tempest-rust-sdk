# Versioned artifacts

`tempest_rust_sdk::artifacts` ports `tempest_fastapi_sdk.artifacts` from
1.0.0: a "one current version per name" registry. An ONNX model, a rules
bundle or a configuration file gets many uploaded versions, and the
service serves one.

```toml
[dependencies]
tempest-rust-sdk = { version = "0.1", features = ["sqlite"] }
```

The table and the registry need `db`; `file_digest` is in every build;
`object_digest` needs `s3`.

## The table

`#[model(..., artifact_version)]` adds the columns of Python's
`ArtifactVersionMixin`: `name` (`VARCHAR(128)`, indexed), `version`
(`VARCHAR(64)`), `file_key` (`VARCHAR(512)`, the object-storage key) and
`is_current`.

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

!!! note "`is_current` is not `is_active`"
    `is_active` is `BaseModel`'s soft delete. A version can be active (not
    deleted) and not the one served. One `is_current` per name is kept by
    `activate`, not by a database constraint.

## The registry

`ArtifactRegistry` runs the pattern's three operations:

- `current(name)`: the name's current version, or `None`;
- `list_current()`: the current version of every name (`[]` when nothing
  was activated);
- `activate(id)`: clears `is_current` on the same-name siblings and sets
  it on the chosen one, in one transaction. An unknown id is the
  repository's `404`.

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

## The manifest

`build_manifest_entries` reduces the current rows to
`ArtifactManifestEntry` (`name`, `version`, `file_key`, `sha256`, `size`)
and asks a function of yours for each one's `(sha256, size)`. The final
shape (download URL, envelope) belongs to the application.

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

`file_digest(path)` and `object_digest(client, bucket, key)` read 1 MiB
chunks, never the whole file, and memoize the result in the process by
the immutable identity (the path, or `(bucket, key)`). The disk read runs
on tokio's blocking pool, as Python's `asyncio.to_thread`.

## In the admin panel

With the `admin` feature, `make_activate_artifact_action::<E>()` returns
the custom action `activate_artifact` ("Activate version"): select one
version on the list and it becomes the current one of its `name`.
Selecting none or more than one answers a warning and writes nothing.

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

## What differs

- `make_activate_artifact_action` takes its name, label and `dangerous`
  through the returned `AdminAction`'s fields, not arguments; it stamps
  `updated_at` with the panel's clock (D80).
- `activate` reads the row again after the commit, instead of the
  session's `refresh`.

## Recap

- `#[model(..., artifact_version)]` declares the table; `is_current` marks
  the version served.
- `activate` switches the current version in one transaction.
- The manifest joins the current rows and the digest you choose; digests
  are memoized by identity.
