//! The versioned-artifact table: the port of
//! `tempest_fastapi_sdk.artifacts.model`.
//!
//! The service declares the table with `#[model(..., artifact_version)]`,
//! which adds Python's `ArtifactVersionMixin` columns: `name`
//! (`VARCHAR(128)`, indexed), `version` (`VARCHAR(64)`), `file_key`
//! (`VARCHAR(512)`) and `is_current`. One logical artifact (`name`) owns
//! many versions; exactly one of them is `is_current` at a time, kept so by
//! [`ArtifactRegistry::activate`](super::ArtifactRegistry::activate), not
//! by a database constraint.
//!
//! `is_current` is deliberately not `is_active`, the soft-delete flag: a
//! version can be active (not deleted) yet not the one currently served.

use crate::db::TempestModel;

/// A table of versioned, activatable binary artifacts:
/// `ArtifactVersionMixin`. Implemented by
/// `#[model(..., artifact_version)]`.
pub trait ArtifactVersionMixin: TempestModel {
    /// The `name` column: the logical artifact key.
    fn name_column() -> Self::Column;
    /// The `is_current` column: whether the row is the version served.
    fn is_current_column() -> Self::Column;
}
