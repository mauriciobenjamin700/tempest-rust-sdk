//! Fact stores that survive a restart: Python's `agents.fact_stores`.

#[cfg(feature = "db")]
mod database;
#[cfg(feature = "cache")]
mod redis_store;

#[cfg(feature = "db")]
pub use database::{BaseFactModel, DbFactStore, fact_indexes};
#[cfg(feature = "cache")]
pub use redis_store::{DEFAULT_FACT_PREFIX, RedisFactStore};
