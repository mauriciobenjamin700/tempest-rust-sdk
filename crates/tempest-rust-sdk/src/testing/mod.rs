//! Test helpers: a throwaway database, model factories, and stand-ins for
//! the third parties a service talks to.
//!
//! Port of `tempest_fastapi_sdk.testing`. Nothing here depends on a test
//! framework: call it from `#[tokio::test]`. The `testing` feature turns on
//! no integration: each helper appears together with the feature of what it
//! helps to test ([`fakes`] lists them).

#[cfg(feature = "admin")]
mod admin;
mod database;
mod factory;
#[cfg(any(
    feature = "email",
    feature = "geo",
    feature = "http",
    feature = "storage"
))]
pub mod fakes;
mod privacy;
#[cfg(feature = "openapi")]
mod schemas;

#[cfg(feature = "admin")]
pub use admin::{
    AdminLoginError, AdminLoginOptions, AdminLoginResponse, CSRF_FIELD_PATTERN, admin_csrf_token,
    admin_login,
};
pub use database::{TestDatabaseOptions, make_test_database};
pub use factory::{ModelFactory, seq};
pub use privacy::assert_subject_graph_valid;
#[cfg(feature = "openapi")]
pub use schemas::{
    LEAF_METADATA, NESTED_METADATA, SchemaMetadataFinding, assert_schema_metadata,
    schema_metadata_findings,
};
