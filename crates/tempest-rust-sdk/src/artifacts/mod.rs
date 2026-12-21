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
//! - [`file_digest`], always, and [`object_digest`], with `s3`: streamed
//!   SHA-256 and size, memoized by the immutable identity.
//!
//! - [`make_activate_artifact_action`], with `admin`: the custom action
//!   that makes the selected version current from the panel's list.

#[cfg(feature = "admin")]
mod action;
mod digest;
#[cfg(feature = "db")]
mod model;
#[cfg(feature = "db")]
mod registry;

#[cfg(feature = "admin")]
pub use action::make_activate_artifact_action;
pub use digest::file_digest;
#[cfg(feature = "s3")]
pub use digest::object_digest;
#[cfg(feature = "db")]
pub use model::ArtifactVersionMixin;
#[cfg(feature = "db")]
pub use registry::{
    ArtifactManifestEntry, ArtifactRegistry, ArtifactRegistryOptions, build_manifest_entries,
};
