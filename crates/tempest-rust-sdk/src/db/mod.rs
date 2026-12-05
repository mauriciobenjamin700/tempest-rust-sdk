//! Database layer on `SeaORM`: the port of `tempest_fastapi_sdk.db`.
//!
//! Behind the `db` feature, which `sqlite` and `postgres` turn on with
//! their driver.

pub mod connection;
pub mod filters;
pub mod model;
pub mod q;
mod values;

pub use connection::{
    AsyncDatabaseManager, DatabaseOptions, is_memory_sqlite_url, is_sqlite_url, normalize_url,
};
pub use filters::{
    COMPARISON_OPERATORS, FILTER_OPERATORS, Filters, build_filter_condition, escape_like,
    filters_condition, resolve_filter_key,
};
pub use model::{PrimaryKeyKind, TempestModel, stamp, utc_now};
pub use q::{Connector, Q, Where};
pub use tempest_rust_sdk_macros::model;
