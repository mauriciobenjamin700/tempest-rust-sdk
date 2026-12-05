//! `DatabaseSettings`: the connection URL and the pool.

use crate::settings::Settings;

/// Database connection configuration. Each field reads the variable of
/// the same name in upper case.
///
/// In `ENV=production` (see
/// [`EnvironmentSettings`](super::EnvironmentSettings)) the URL must not
/// be SQLite.
#[derive(Debug, Clone, PartialEq, Settings)]
#[settings(production_violations = Self::sqlite_in_production)]
pub struct DatabaseSettings {
    /// `DATABASE_URL`: the connection URL. Python SQLAlchemy URLs are
    /// accepted. Default: `sqlite+aiosqlite:///./app.db`.
    #[settings(default = "sqlite+aiosqlite:///./app.db")]
    pub database_url: String,
    /// `DATABASE_ECHO`: log every statement (development only). Default:
    /// `false`.
    #[settings(default)]
    pub database_echo: bool,
    /// `DATABASE_POOL_SIZE`: persistent connections, at least 1. Default:
    /// `10`.
    #[settings(default = 10, ge = 1)]
    pub database_pool_size: i64,
    /// `DATABASE_MAX_OVERFLOW`: extra connections opened past the pool
    /// under load. Default: `20`.
    #[settings(default = 20, ge = 0)]
    pub database_max_overflow: i64,
    /// `DATABASE_POOL_RECYCLE`: seconds before a pooled connection is
    /// replaced. Default: `3600`.
    #[settings(default = 3600, ge = 1)]
    pub database_pool_recycle: i64,
    /// `DATABASE_SQLITE_WAL`: put SQLite in WAL mode. Ignored on other
    /// backends. Default: `true`.
    #[settings(default = true)]
    pub database_sqlite_wal: bool,
    /// `DATABASE_SQLITE_BUSY_TIMEOUT`: seconds a SQLite connection waits
    /// on a lock. Ignored on other backends. Default: `30.0`.
    #[settings(default = 30.0, ge = 0)]
    pub database_sqlite_busy_timeout: f64,
    /// `DATABASE_SQLITE_FOREIGN_KEYS`: enforce foreign keys on SQLite.
    /// Ignored on other backends. Default: `true`.
    #[settings(default = true)]
    pub database_sqlite_foreign_keys: bool,
}

impl DatabaseSettings {
    /// Refuse SQLite as the production database.
    fn sqlite_in_production(&self, mut violations: Vec<String>) -> Vec<String> {
        if crate::python::strip(&self.database_url)
            .to_lowercase()
            .starts_with("sqlite")
        {
            violations.push("DATABASE_URL: points at SQLite (the development default)".to_owned());
        }
        violations
    }

    /// These settings as the options of an
    /// [`AsyncDatabaseManager`](crate::db::AsyncDatabaseManager): the
    /// Python `database_kwargs()`, without the URL, which the manager takes
    /// apart.
    #[cfg(feature = "db")]
    #[must_use]
    pub fn database_options(&self) -> crate::db::DatabaseOptions {
        crate::db::DatabaseOptions {
            echo: self.database_echo,
            pool_size: u32::try_from(self.database_pool_size).unwrap_or(u32::MAX),
            max_overflow: u32::try_from(self.database_max_overflow).unwrap_or(u32::MAX),
            pool_recycle: u64::try_from(self.database_pool_recycle).unwrap_or(u64::MAX),
            sqlite_wal: self.database_sqlite_wal,
            sqlite_busy_timeout: self.database_sqlite_busy_timeout,
            sqlite_foreign_keys: self.database_sqlite_foreign_keys,
        }
    }
}
