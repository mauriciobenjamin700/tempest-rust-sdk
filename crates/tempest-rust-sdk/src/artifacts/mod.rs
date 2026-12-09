//! A registry of versioned binary artifacts: the port of
//! `tempest_fastapi_sdk.artifacts`.
//!
//! "One current version per name": a model file, a rules bundle, a
//! configuration blob uploaded many times, of which the service serves one.
//!
//! - the table, declared with `#[model(..., artifact_version)]`
//!   ([`ArtifactVersionMixin`]), and [`ArtifactRegistry`] (current version,
//!   every current version, activate one), with the `db` feature;
//! - [`build_manifest_entries`], the current rows as
//!   [`ArtifactManifestEntry`] records, with `db`;
//! - [`file_digest`], always, and [`object_digest`], with `minio`: streamed
//!   SHA-256 and size, memoized by the immutable identity.
//!
//! Python's `make_activate_artifact_action` arrives with the admin's custom
//! actions; until then, an admin route calls
//! [`ArtifactRegistry::activate`].

mod digest;
#[cfg(feature = "db")]
mod model;
#[cfg(feature = "db")]
mod registry;

pub use digest::file_digest;
#[cfg(feature = "minio")]
pub use digest::object_digest;
#[cfg(feature = "db")]
pub use model::ArtifactVersionMixin;
#[cfg(feature = "db")]
pub use registry::{
    ArtifactManifestEntry, ArtifactRegistry, ArtifactRegistryOptions, build_manifest_entries,
};
