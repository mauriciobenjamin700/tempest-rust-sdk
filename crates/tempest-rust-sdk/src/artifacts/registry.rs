//! [`ArtifactRegistry`] and [`build_manifest_entries`]: the port of
//! `tempest_fastapi_sdk.artifacts.registry`.
//!
//! Three operations the "one current version per name" pattern needs:
//! resolve the current version of a name, list every current version, and
//! activate one version, clearing its same-name siblings in one
//! transaction. The manifest builder reduces the current rows to
//! serialization-agnostic entries; the application picks the wire shape.

use std::fmt;
use std::future::Future;

use chrono::Utc;
use sea_orm::sea_query::Expr;
use sea_orm::{
    ActiveModelBehavior, ActiveModelTrait, ColumnTrait, ConnectionTrait, DatabaseConnection,
    DatabaseTransaction, IntoActiveModel, QueryFilter, TransactionTrait,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;

use super::model::ArtifactVersionMixin;
use crate::core::BoxError;
use crate::db::model::read_column;
use crate::db::{BaseRepository, Filters, GetOptions, ListOptions, TempestModel};
use crate::exceptions::AppError;
#[cfg(feature = "minio")]
use crate::storage::AsyncMinioClient;

/// One current-artifact row reduced to the manifest essentials:
/// `ArtifactManifestEntry`.
///
/// Serialization-agnostic on purpose: the identity and integrity fields
/// every manifest needs, leaving URL scheme, caching hints and the
/// enclosing envelope to the application.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArtifactManifestEntry {
    /// Logical artifact key.
    pub name: String,
    /// Opaque version label of the current row.
    pub version: String,
    /// Object-storage key of the current bytes.
    pub file_key: String,
    /// Hex SHA-256 of the current bytes.
    pub sha256: String,
    /// Size of the current bytes, in bytes.
    pub size: u64,
}

/// The keyword arguments of [`ArtifactRegistry::with_options`].
#[derive(Debug, Clone, Default)]
pub struct ArtifactRegistryOptions {
    /// Object-storage client for digesting or serving the stored bytes.
    /// The registry itself never uses it.
    #[cfg(feature = "minio")]
    pub minio: Option<AsyncMinioClient>,
    /// The bucket the artifact objects live in.
    pub bucket: Option<String>,
}

/// Resolve, list and activate versions of a binary artifact.
///
/// Generic over the concrete `#[model(..., artifact_version)]` table, so
/// every method returns the project's own rows. Build it per request on
/// the pool ([`BaseRepository::owned`]).
pub struct ArtifactRegistry<'c, E, C = DatabaseConnection>
where
    E: ArtifactVersionMixin,
{
    /// Data access for the artifact-version table.
    pub repository: BaseRepository<'c, E, C>,
    /// Object-storage client held for the caller (and the manifest's
    /// digest source).
    #[cfg(feature = "minio")]
    pub minio: Option<AsyncMinioClient>,
    /// The bucket the objects live in.
    pub bucket: Option<String>,
}

impl<E: ArtifactVersionMixin, C> fmt::Debug for ArtifactRegistry<'_, E, C> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ArtifactRegistry")
            .field("model", &E::MODEL_NAME)
            .field("bucket", &self.bucket)
            .finish_non_exhaustive()
    }
}

/// `{"name": name, "is_current": true}`, or only the flag.
fn current_filters(name: Option<&str>) -> Filters {
    let mut filters: Filters = Filters::new();
    if let Some(name) = name {
        filters.insert("name".to_owned(), json!(name));
    }
    filters.insert("is_current".to_owned(), Value::Bool(true));
    filters
}

impl<'c, E, C> ArtifactRegistry<'c, E, C>
where
    E: ArtifactVersionMixin,
    E::Model: IntoActiveModel<E::ActiveModel> + Send + Sync,
    E::ActiveModel: ActiveModelTrait<Entity = E> + ActiveModelBehavior + Send,
    C: ConnectionTrait + TransactionTrait<Transaction = DatabaseTransaction>,
{
    /// A registry over `repository`, without object storage.
    #[must_use]
    pub fn new(repository: BaseRepository<'c, E, C>) -> Self {
        Self::with_options(repository, ArtifactRegistryOptions::default())
    }

    /// A registry over `repository` with Python's keyword arguments.
    #[must_use]
    pub fn with_options(
        repository: BaseRepository<'c, E, C>,
        options: ArtifactRegistryOptions,
    ) -> Self {
        Self {
            repository,
            #[cfg(feature = "minio")]
            minio: options.minio,
            bucket: options.bucket,
        }
    }

    /// The current version of `name`, or `None` when none was activated.
    ///
    /// # Errors
    ///
    /// The repository's query errors.
    pub async fn current(&self, name: &str) -> Result<Option<E::Model>, AppError> {
        self.repository
            .first(&current_filters(Some(name)), ListOptions::default())
            .await
    }

    /// The current version of every artifact, one per name; empty when
    /// nothing was activated.
    ///
    /// # Errors
    ///
    /// The repository's query errors.
    pub async fn list_current(&self) -> Result<Vec<E::Model>, AppError> {
        self.repository
            .list(&current_filters(None), ListOptions::default())
            .await
    }

    /// Make one version the current one for its name.
    ///
    /// Clears `is_current` on every row of the same `name` and sets it on
    /// this one in a single transaction, so exactly one version per name
    /// is current. Both writes stamp `updated_at`, as SQLAlchemy's
    /// `onupdate` does. Returns the activated row, read again.
    ///
    /// # Errors
    ///
    /// The repository's not-found error when no version has `version_id`,
    /// and the database errors of the writes.
    pub async fn activate(&self, version_id: Uuid) -> Result<E::Model, AppError> {
        let target: E::Model = self
            .repository
            .get_by_id(version_id, GetOptions::default())
            .await?;
        let name: String = read_column::<E, String>(&target, "name").unwrap_or_default();
        let transaction: DatabaseTransaction = self.repository.transaction().await?;
        let updated_at: Expr = Expr::value(Utc::now());
        E::update_many()
            .col_expr(E::is_current_column(), Expr::value(false))
            .col_expr(<E as TempestModel>::updated_at_column(), updated_at.clone())
            .filter(E::name_column().eq(name))
            .exec(&transaction)
            .await?;
        E::update_many()
            .col_expr(E::is_current_column(), Expr::value(true))
            .col_expr(<E as TempestModel>::updated_at_column(), updated_at)
            .filter(<E as TempestModel>::id_column().eq(version_id))
            .exec(&transaction)
            .await?;
        transaction.commit().await?;
        self.repository
            .get_by_id(version_id, GetOptions::default())
            .await
    }
}

/// Build the manifest entries of a registry's current rows.
///
/// Asks `digest_source` for each current row's `(sha256, size)`: where the
/// bytes come from is the caller's choice, typically
/// [`object_digest`](super::object_digest) with a
/// [`file_digest`](super::file_digest) fallback to a bundled file. Empty
/// when nothing was activated.
///
/// # Errors
///
/// The registry's query errors and the first `digest_source` error.
pub async fn build_manifest_entries<E, C, F, Fut>(
    registry: &ArtifactRegistry<'_, E, C>,
    digest_source: F,
) -> Result<Vec<ArtifactManifestEntry>, BoxError>
where
    E: ArtifactVersionMixin,
    E::Model: IntoActiveModel<E::ActiveModel> + Send + Sync,
    E::ActiveModel: ActiveModelTrait<Entity = E> + ActiveModelBehavior + Send,
    C: ConnectionTrait + TransactionTrait<Transaction = DatabaseTransaction>,
    F: Fn(&E::Model) -> Fut,
    Fut: Future<Output = Result<(String, u64), BoxError>>,
{
    let mut entries: Vec<ArtifactManifestEntry> = Vec::new();
    for row in registry.list_current().await? {
        let (sha256, size) = digest_source(&row).await?;
        entries.push(ArtifactManifestEntry {
            name: read_column::<E, String>(&row, "name").unwrap_or_default(),
            version: read_column::<E, String>(&row, "version").unwrap_or_default(),
            file_key: read_column::<E, String>(&row, "file_key").unwrap_or_default(),
            sha256,
            size,
        });
    }
    Ok(entries)
}
