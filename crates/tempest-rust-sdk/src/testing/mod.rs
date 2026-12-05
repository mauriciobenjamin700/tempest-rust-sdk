//! Test helpers: a throwaway database and model factories.
//!
//! Port of `tempest_fastapi_sdk.testing` (database and factories). Nothing
//! here depends on a test framework: call it from `#[tokio::test]`.

mod database;
mod factory;

pub use database::{TestDatabaseOptions, make_test_database};
pub use factory::{ModelFactory, seq};
