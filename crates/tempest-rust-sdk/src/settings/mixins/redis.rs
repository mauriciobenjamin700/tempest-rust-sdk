//! `RedisSettings`: the Redis connection.

use crate::settings::Settings;

/// Redis connection configuration. Each field reads the variable of the
/// same name in upper case.
#[derive(Debug, Clone, PartialEq, Eq, Settings)]
pub struct RedisSettings {
    /// `REDIS_URL`: `redis://[user:pass@]host:port/db` connection URL.
    /// Default: `redis://localhost:6379/0`.
    #[settings(default = "redis://localhost:6379/0")]
    pub redis_url: String,
    /// `REDIS_DECODE_RESPONSES`: decode bytes to strings automatically;
    /// `false` for binary payloads. Default: `true`.
    #[settings(default = true)]
    pub redis_decode_responses: bool,
}
