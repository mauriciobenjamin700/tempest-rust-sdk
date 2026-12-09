# Versioned artifacts

`tempest_rust_sdk::artifacts` ports `tempest_fastapi_sdk.artifacts` from
0.385.0: a "one current version per name" registry. An ONNX model, a rules
bundle or a configuration file gets many uploaded versions, and the
service serves one.

```toml
[dependencies]
tempest-rust-sdk = { version = "0.1", features = ["sqlite"] }
```

The table and the registry need `db`; `file_digest` is in every build;
`object_digest` needs `minio`.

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

## What differs

- `make_activate_artifact_action` arrives with the admin panel's custom
  actions. Until then, an admin route calls `ArtifactRegistry::activate`.
- `activate` reads the row again after the commit, instead of the
  session's `refresh`.

## Recap

- `#[model(..., artifact_version)]` declares the table; `is_current` marks
  the version served.
- `activate` switches the current version in one transaction.
- The manifest joins the current rows and the digest you choose; digests
  are memoized by identity.
