//! `AsyncDatabaseManager`: the connection pool of an application.

use std::fmt;
use std::sync::RwLock;
use std::time::Duration;

use sea_orm::{
    ConnectOptions, ConnectionTrait, Database, DatabaseConnection, DatabaseTransaction, DbErr,
    Statement, TransactionTrait,
};

/// Substrings that make a SQLite URL an in-memory database.
///
/// Ported from `tempest_fastapi_sdk`'s `_MEMORY_URL_MARKERS`.
const MEMORY_URL_MARKERS: [&str; 2] = [":memory:", "mode=memory"];

/// Query parameters whose value is a credential.
const QUERY_SECRETS: [&str; 4] = ["password", "passwd", "pwd", "secret"];

/// Pool and SQLite settings of an [`AsyncDatabaseManager`].
///
/// The field names and defaults are the keyword arguments of the Python
/// `AsyncDatabaseManager`.
#[derive(Debug, Clone, PartialEq)]
pub struct DatabaseOptions {
    /// Log every statement.
    pub echo: bool,
    /// Connections kept open.
    pub pool_size: u32,
    /// Connections opened past `pool_size` under load.
    pub max_overflow: u32,
    /// Seconds after which a connection is replaced.
    pub pool_recycle: u64,
    /// Put a SQLite file in WAL mode, so a web process and a worker can
    /// share it.
    pub sqlite_wal: bool,
    /// Seconds a SQLite connection waits for a lock before failing.
    pub sqlite_busy_timeout: f64,
    /// Enforce foreign keys on SQLite, as PostgreSQL does.
    pub sqlite_foreign_keys: bool,
}

impl Default for DatabaseOptions {
    fn default() -> Self {
        Self {
            echo: false,
            pool_size: 10,
            max_overflow: 20,
            pool_recycle: 3600,
            sqlite_wal: true,
            sqlite_busy_timeout: 30.0,
            sqlite_foreign_keys: true,
        }
    }
}

/// Whether `db_url` is a SQLite URL.
#[must_use]
pub fn is_sqlite_url(db_url: &str) -> bool {
    scheme(db_url).is_some_and(|scheme| scheme == "sqlite")
}

/// Whether `db_url` points at an in-memory SQLite database.
#[must_use]
pub fn is_memory_sqlite_url(db_url: &str) -> bool {
    is_sqlite_url(db_url)
        && MEMORY_URL_MARKERS
            .iter()
            .any(|marker| db_url.contains(marker))
}

/// The backend of a URL, without the Python driver suffix
/// (`postgresql+asyncpg` is `postgresql`).
fn scheme(db_url: &str) -> Option<&str> {
    let (scheme, _) = db_url.split_once(':')?;
    Some(scheme.split('+').next().unwrap_or(scheme))
}

/// Turn a Python SQLAlchemy URL into the form `sqlx` reads.
///
/// The driver suffix goes (`sqlite+aiosqlite` → `sqlite`), and a SQLite
/// path loses the third slash SQLAlchemy puts before it, so
/// `sqlite+aiosqlite:///./app.db` opens `./app.db` here too. A URL already
/// in the `sqlx` form is returned unchanged.
#[must_use]
pub fn normalize_url(db_url: &str) -> String {
    let Some((scheme_part, rest)) = db_url.split_once("://") else {
        return db_url.to_owned();
    };
    let base: &str = scheme_part.split('+').next().unwrap_or(scheme_part);
    if base == "sqlite" {
        let path: &str = rest.strip_prefix('/').unwrap_or(rest);
        return format!("sqlite://{path}");
    }
    format!("{base}://{rest}")
}

/// Mask one `user:password@host` segment of an authority.
fn mask_host_segment(segment: &str) -> String {
    let Some((userinfo, host)) = segment.rsplit_once('@') else {
        return segment.to_owned();
    };
    let Some((user, _)) = userinfo.split_once(':') else {
        return segment.to_owned();
    };
    format!("{user}:***@{host}")
}

/// `url` with every password replaced by `***`: the one in the
/// authority, each host's in a host list, and a `password` / `passwd` /
/// `pwd` / `secret` query parameter.
///
/// Ported from `tempest_fastapi_sdk`'s `mask_url_password`.
fn mask_url_password(url: &str) -> String {
    let Some((scheme_part, rest)) = url.split_once("://") else {
        return url.to_owned();
    };
    let end: usize = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (authority, tail) = rest.split_at(end);
    let masked: Vec<String> = authority.split(',').map(mask_host_segment).collect();
    let tail: String = match tail.split_once('?') {
        Some((path, query)) => {
            let params: Vec<String> = query
                .split('&')
                .map(|param| match param.split_once('=') {
                    Some((key, _))
                        if QUERY_SECRETS
                            .iter()
                            .any(|secret| key.eq_ignore_ascii_case(secret)) =>
                    {
                        format!("{key}=***")
                    }
                    _ => param.to_owned(),
                })
                .collect();
            format!("{path}?{}", params.join("&"))
        }
        None => tail.to_owned(),
    };
    format!("{scheme_part}://{}{tail}", masked.join(","))
}

/// The connection pool of an application.
///
/// Created once and shared. [`connect`](Self::connect) opens the pool;
/// until then [`connection`](Self::connection) fails. On SQLite the
/// manager puts a file in WAL mode with a busy timeout and enforces
/// foreign keys; an in-memory URL becomes a shared-cache database that
/// every connection of the pool sees, instead of one private database per
/// connection.
///
/// The URL is kept private and never printed: `Debug` and
/// [`db_url_safe`](Self::db_url_safe) mask the password.
pub struct AsyncDatabaseManager {
    db_url: String,
    options: DatabaseOptions,
    /// Whether the URL is SQLite.
    pub is_sqlite: bool,
    /// Whether the URL is an in-memory SQLite database.
    pub is_memory_sqlite: bool,
    connection: RwLock<Option<DatabaseConnection>>,
}

impl fmt::Debug for AsyncDatabaseManager {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("AsyncDatabaseManager")
            .field("db_url", &self.db_url_safe())
            .field("options", &self.options)
            .field("is_connected", &self.is_connected())
            .finish_non_exhaustive()
    }
}

impl AsyncDatabaseManager {
    /// A manager for `db_url`. Opens nothing yet.
    ///
    /// Python SQLAlchemy URLs are accepted as they are
    /// (see [`normalize_url`]).
    #[must_use]
    pub fn new(db_url: &str, options: DatabaseOptions) -> Self {
        Self {
            db_url: db_url.to_owned(),
            options,
            is_sqlite: is_sqlite_url(db_url),
            is_memory_sqlite: is_memory_sqlite_url(db_url),
            connection: RwLock::new(None),
        }
    }

    /// The URL with its password masked.
    #[must_use]
    pub fn db_url_safe(&self) -> String {
        mask_url_password(&self.db_url)
    }

    /// Whether [`connect`](Self::connect) has opened the pool.
    #[must_use]
    pub fn is_connected(&self) -> bool {
        self.connection
            .read()
            .is_ok_and(|connection| connection.is_some())
    }

    /// The open pool. Cheap to clone: every clone shares it.
    ///
    /// # Errors
    ///
    /// [`DbErr::Custom`] when the manager is not connected.
    pub fn connection(&self) -> Result<DatabaseConnection, DbErr> {
        self.connection
            .read()
            .ok()
            .and_then(|connection| connection.clone())
            .ok_or_else(|| {
                DbErr::Custom(
                    "AsyncDatabaseManager is not connected. Call manager.connect().await \
                     before using the connection."
                        .to_owned(),
                )
            })
    }

    /// The connect options for this URL and these settings.
    fn connect_options(&self) -> ConnectOptions {
        let url: String = if self.is_memory_sqlite {
            format!(
                "sqlite:file:tempest_mem_{}?mode=memory&cache=shared",
                uuid::Uuid::new_v4().simple()
            )
        } else {
            normalize_url(&self.db_url)
        };
        let mut options: ConnectOptions = ConnectOptions::new(url);
        options
            .sqlx_logging(self.options.echo)
            .max_connections(self.options.pool_size + self.options.max_overflow)
            .max_lifetime(Duration::from_secs(self.options.pool_recycle))
            .test_before_acquire(true);
        if self.is_memory_sqlite {
            options
                .min_connections(1)
                .idle_timeout(None)
                .max_lifetime(None);
        }
        #[cfg(feature = "sqlite")]
        if self.is_sqlite {
            let wal: bool = self.options.sqlite_wal && !self.is_memory_sqlite;
            let busy_timeout: Duration = Duration::from_secs_f64(self.options.sqlite_busy_timeout);
            let foreign_keys: bool = self.options.sqlite_foreign_keys;
            options.map_sqlx_sqlite_opts(move |sqlite| {
                let sqlite = sqlite
                    .create_if_missing(true)
                    .busy_timeout(busy_timeout)
                    .foreign_keys(foreign_keys);
                if wal {
                    sqlite.journal_mode(sea_orm::sqlx::sqlite::SqliteJournalMode::Wal)
                } else {
                    sqlite
                }
            });
        }
        options
    }

    /// Open the pool. Does nothing when it is already open.
    ///
    /// # Errors
    ///
    /// The driver's error when the database cannot be reached.
    pub async fn connect(&self) -> Result<(), DbErr> {
        if self.is_connected() {
            return Ok(());
        }
        let opened: DatabaseConnection = Database::connect(self.connect_options()).await?;
        let duplicate: Option<DatabaseConnection> = match self.connection.write() {
            Ok(mut slot) if slot.is_none() => {
                *slot = Some(opened);
                None
            }
            _ => Some(opened),
        };
        if let Some(extra) = duplicate {
            extra.close().await?;
        }
        Ok(())
    }

    /// Close the pool. Does nothing when it is not open.
    ///
    /// # Errors
    ///
    /// The driver's error while closing.
    pub async fn disconnect(&self) -> Result<(), DbErr> {
        let taken: Option<DatabaseConnection> = self
            .connection
            .write()
            .ok()
            .and_then(|mut slot| slot.take());
        if let Some(connection) = taken {
            connection.close().await?;
        }
        Ok(())
    }

    /// Begin a transaction on the pool.
    ///
    /// # Errors
    ///
    /// [`DbErr::Custom`] when not connected, or the driver's error.
    pub async fn transaction(&self) -> Result<DatabaseTransaction, DbErr> {
        self.connection()?.begin().await
    }

    /// Whether `SELECT 1` answers `1`. Connects first when needed; every
    /// failure is `false`, for a `/health` endpoint to branch on.
    pub async fn health_check(&self) -> bool {
        if self.connect().await.is_err() {
            return false;
        }
        let Ok(connection) = self.connection() else {
            return false;
        };
        let statement: Statement =
            Statement::from_string(connection.get_database_backend(), "SELECT 1");
        matches!(
            connection.query_one_raw(statement).await,
            Ok(Some(row)) if row.try_get_by_index::<i32>(0).is_ok_and(|one| one == 1)
        )
    }
}

#[cfg(test)]
mod tests {
    use super::{is_memory_sqlite_url, mask_url_password, normalize_url};

    #[test]
    fn masks_like_python() {
        assert_eq!(
            mask_url_password("postgresql+asyncpg://user:s3cr3t@db:5432/app"),
            "postgresql+asyncpg://user:***@db:5432/app"
        );
        assert_eq!(
            mask_url_password("sqlite+aiosqlite:///./app.db"),
            "sqlite+aiosqlite:///./app.db"
        );
        assert_eq!(
            mask_url_password("postgresql://u:p@h/db?password=x&sslmode=require"),
            "postgresql://u:***@h/db?password=***&sslmode=require"
        );
        assert_eq!(
            mask_url_password("postgresql://user@h/db"),
            "postgresql://user@h/db"
        );
        assert_eq!(mask_url_password("amqp://u:p@ss@h/"), "amqp://u:***@h/");
        assert_eq!(
            mask_url_password("amqp://u:pw@h1,v:pw2@h2/"),
            "amqp://u:***@h1,v:***@h2/"
        );
    }

    #[test]
    fn python_urls_become_sqlx_urls() {
        assert_eq!(
            normalize_url("sqlite+aiosqlite:///./app.db"),
            "sqlite://./app.db"
        );
        assert_eq!(
            normalize_url("sqlite+aiosqlite:////var/app.db"),
            "sqlite:///var/app.db"
        );
        assert_eq!(
            normalize_url("postgresql+asyncpg://u:p@h/db"),
            "postgresql://u:p@h/db"
        );
        assert!(is_memory_sqlite_url("sqlite+aiosqlite:///:memory:"));
        assert!(!is_memory_sqlite_url("postgresql://h/:memory:x"));
    }
}
