//! Database backup and restore through each backend's own tooling: the
//! port of `tempest_fastapi_sdk.db.backup`.
//!
//! - **PostgreSQL** runs `pg_dump` / `pg_restore` (custom `-Fc` format) or
//!   `psql` (plain `.sql`), the format picked from the file extension:
//!   `.dump` is custom, `.sql` is plain. With a Docker container the tools
//!   run inside it through `docker exec -i`.
//! - **SQLite** copies the database file; a restore overwrites the target.
//!
//! The driver suffix (`+asyncpg`, `+aiosqlite`) is ignored. The password
//! goes in the `PGPASSWORD` environment variable, never on the command
//! line, so it does not show in `ps`. A dump is a full copy of the
//! database (password hashes, TOTP seeds), so it is written owner-only
//! ([`BACKUP_FILE_MODE`]) in an owner-only directory ([`BACKUP_DIR_MODE`]).
//!
//! The calls block on the child process and the file copy: from async
//! code, run them in `tokio::task::spawn_blocking`.

use std::collections::BTreeMap;
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Output, Stdio};

/// Mode of a backup directory [`DatabaseBackup::backup`] creates.
pub const BACKUP_DIR_MODE: u32 = 0o700;

/// Mode of every dump [`DatabaseBackup::backup`] writes: owner-only,
/// whatever the process umask is.
pub const BACKUP_FILE_MODE: u32 = 0o600;

/// The environment added to a tool's: `PGPASSWORD` when the URL has one.
type ToolEnv = BTreeMap<&'static str, String>;

/// The SQL a clean plain-format restore runs before the dump.
const RESET_PUBLIC_SCHEMA: &str = "DROP SCHEMA IF EXISTS public CASCADE; CREATE SCHEMA public;";

/// Why a backup or restore failed. Each variant names the Python exception
/// it stands for, with the same message.
#[derive(Debug)]
pub enum BackupError {
    /// `BackupToolMissingError`: a client tool is not on `PATH`.
    ToolMissing(String),
    /// `UnsupportedBackupBackendError`: neither PostgreSQL nor SQLite.
    UnsupportedBackend(String),
    /// `FileNotFoundError`: the file to restore does not exist.
    SourceNotFound(String),
    /// `RuntimeError`: a tool failed, or the SQLite file is missing or in
    /// memory.
    Failed(String),
    /// An I/O error of the SDK's own file handling.
    Io(io::Error),
}

impl BackupError {
    /// The name of the Python exception.
    #[must_use]
    pub const fn python_name(&self) -> &'static str {
        match self {
            Self::ToolMissing(_) => "BackupToolMissingError",
            Self::UnsupportedBackend(_) => "UnsupportedBackupBackendError",
            Self::SourceNotFound(_) => "FileNotFoundError",
            Self::Failed(_) => "RuntimeError",
            Self::Io(_) => "OSError",
        }
    }
}

impl fmt::Display for BackupError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ToolMissing(message)
            | Self::UnsupportedBackend(message)
            | Self::SourceNotFound(message)
            | Self::Failed(message) => formatter.write_str(message),
            Self::Io(error) => error.fmt(formatter),
        }
    }
}

impl std::error::Error for BackupError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            _ => None,
        }
    }
}

impl From<io::Error> for BackupError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

/// The parts of a database URL, as SQLAlchemy's `make_url` reads them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct UrlParts {
    backend: String,
    username: Option<String>,
    password: Option<String>,
    host: Option<String>,
    port: Option<String>,
    database: Option<String>,
}

/// Split `url` into its parts; the user and password are percent-decoded.
fn parse_url(url: &str) -> UrlParts {
    let (scheme, rest): (&str, &str) = url.split_once("://").unwrap_or((url, ""));
    let backend: String = scheme.split('+').next().unwrap_or(scheme).to_owned();
    let (authority, database): (&str, Option<&str>) = match rest.split_once('/') {
        Some((authority, path)) => (authority, Some(path)),
        None => (rest, None),
    };
    let database: Option<String> = database
        .map(|path| path.split('?').next().unwrap_or(path))
        .filter(|path| !path.is_empty())
        .map(str::to_owned);
    let (userinfo, hostport): (Option<&str>, &str) = match authority.rsplit_once('@') {
        Some((userinfo, hostport)) => (Some(userinfo), hostport),
        None => (None, authority),
    };
    let (username, password): (Option<String>, Option<String>) = match userinfo {
        Some(info) => match info.split_once(':') {
            Some((user, password)) => (
                Some(crate::schemas::link_headers::unquote(user)),
                Some(crate::schemas::link_headers::unquote(password)),
            ),
            None => (Some(crate::schemas::link_headers::unquote(info)), None),
        },
        None => (None, None),
    };
    let (host, port): (&str, Option<&str>) = match hostport.rsplit_once(':') {
        Some((host, port))
            if !port.is_empty() && port.bytes().all(|byte| byte.is_ascii_digit()) =>
        {
            (host, Some(port))
        }
        _ => (hostport, None),
    };
    let host: &str = host.trim_start_matches('[').trim_end_matches(']');
    UrlParts {
        backend,
        username: username.filter(|name| !name.is_empty()),
        password: password.filter(|secret| !secret.is_empty()),
        host: (!host.is_empty()).then(|| host.to_owned()),
        port: port.map(str::to_owned),
        database,
    }
}

/// `path` as Python's `pathlib` prints it: `./` segments dropped.
fn display(path: &Path) -> String {
    let parts: Vec<String> = path
        .components()
        .filter(|component| !matches!(component, Component::CurDir))
        .map(|component| component.as_os_str().to_string_lossy().into_owned())
        .collect();
    if parts.is_empty() {
        return ".".to_owned();
    }
    let joined: String = parts.join("/");
    if path.has_root() {
        format!("/{}", joined.trim_start_matches('/'))
    } else {
        joined
    }
}

/// The absolute path of `name` on `PATH`, Python's `_require_tool`.
fn require_tool(name: &str) -> Result<PathBuf, BackupError> {
    let found: Option<PathBuf> = std::env::var_os("PATH").and_then(|paths| {
        std::env::split_paths(&paths)
            .map(|directory| directory.join(name))
            .find(|candidate| is_executable(candidate))
    });
    found.ok_or_else(|| {
        BackupError::ToolMissing(format!(
            "'{name}' not found on PATH. Install the PostgreSQL client tools to back up / \
             restore a Postgres database."
        ))
    })
}

/// Whether `path` is an executable file.
fn is_executable(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        path.metadata()
            .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
    }
    #[cfg(not(unix))]
    {
        path.is_file()
    }
}

/// Create `dest` empty and owner-only, and its directory owner-only.
fn open_backup_file(dest: &Path) -> Result<(), BackupError> {
    let mut directory = fs::DirBuilder::new();
    directory.recursive(true);
    let mut file = OpenOptions::new();
    file.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
        directory.mode(BACKUP_DIR_MODE);
        file.mode(BACKUP_FILE_MODE);
    }
    if let Some(parent) = dest
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        directory.create(parent)?;
    }
    drop(file.open(dest)?);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(dest, fs::Permissions::from_mode(BACKUP_FILE_MODE))?;
    }
    Ok(())
}

/// The tool name of a command line: its first argument's file name.
fn tool_name(args: &[String]) -> String {
    args.first()
        .and_then(|first| Path::new(first).file_name())
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// The `RuntimeError` of a failed command.
fn failure(args: &[String], output: &Output, with_stdout: bool) -> BackupError {
    let stderr: String = String::from_utf8_lossy(&output.stderr).trim().to_owned();
    let detail: String = if stderr.is_empty() && with_stdout {
        String::from_utf8_lossy(&output.stdout).trim().to_owned()
    } else {
        stderr
    };
    BackupError::Failed(format!(
        "{} failed (exit {}): {detail}",
        tool_name(args),
        output.status.code().unwrap_or(-1)
    ))
}

/// A command for `args` with `env` added to the inherited environment.
fn command(args: &[String], env: &BTreeMap<&str, String>) -> Command {
    let mut command = Command::new(&args[0]);
    command
        .args(&args[1..])
        .envs(env.iter().map(|(key, value)| (*key, value)));
    command
}

/// Run `args`, failing on a non-zero exit. Python's `_run`.
fn run(args: &[String], env: &BTreeMap<&str, String>) -> Result<(), BackupError> {
    let output: Output = command(args, env).stdin(Stdio::null()).output()?;
    if output.status.success() {
        Ok(())
    } else {
        Err(failure(args, &output, true))
    }
}

/// Run `args` with stdout written to `dest`, removed on failure.
fn run_to_file(
    args: &[String],
    dest: &Path,
    env: &BTreeMap<&str, String>,
) -> Result<(), BackupError> {
    let handle: File = OpenOptions::new().write(true).truncate(true).open(dest)?;
    let output: Output = command(args, env)
        .stdin(Stdio::null())
        .stdout(handle)
        .stderr(Stdio::piped())
        .output()?;
    if output.status.success() {
        return Ok(());
    }
    let _ = fs::remove_file(dest);
    Err(failure(args, &output, false))
}

/// Run `args` with `source` as stdin.
fn run_from_file(
    args: &[String],
    source: &Path,
    env: &BTreeMap<&str, String>,
) -> Result<(), BackupError> {
    let output: Output = command(args, env).stdin(File::open(source)?).output()?;
    if output.status.success() {
        Ok(())
    } else {
        Err(failure(args, &output, false))
    }
}

/// Backs up and restores one database. Python's `DatabaseBackup`.
#[derive(Debug, Clone)]
pub struct DatabaseBackup {
    url: UrlParts,
    docker_container: Option<String>,
}

impl DatabaseBackup {
    /// A backup of the database at `database_url`; with
    /// `docker_container`, the PostgreSQL tools run inside that container.
    #[must_use]
    pub fn new(database_url: &str, docker_container: Option<String>) -> Self {
        Self {
            url: parse_url(database_url),
            docker_container,
        }
    }

    /// The backend name: `"postgresql"`, `"sqlite"`, or another.
    #[must_use]
    pub fn backend(&self) -> &str {
        &self.url.backend
    }

    /// The PostgreSQL connection flags and the `PGPASSWORD` environment.
    fn pg_conn(&self, include_host: bool) -> (Vec<String>, ToolEnv) {
        let mut args: Vec<String> = Vec::new();
        let flags: [(&str, &Option<String>, bool); 4] = [
            ("-h", &self.url.host, include_host),
            ("-p", &self.url.port, include_host),
            ("-U", &self.url.username, true),
            ("-d", &self.url.database, true),
        ];
        for (flag, value, wanted) in flags {
            if let (true, Some(value)) = (wanted, value) {
                args.extend([flag.to_owned(), value.clone()]);
            }
        }
        let mut env: ToolEnv = BTreeMap::new();
        if let Some(password) = &self.url.password {
            env.insert("PGPASSWORD", password.clone());
        }
        (args, env)
    }

    /// `backups/<db>_<UTC stamp>.<ext>`.
    fn default_output(&self, plain: bool) -> PathBuf {
        let (stem, ext): (String, &str) = if self.url.backend == "sqlite" {
            let database: &str = self.url.database.as_deref().unwrap_or("database");
            let stem: String = Path::new(database).file_stem().map_or_else(
                || "database".to_owned(),
                |stem| stem.to_string_lossy().into_owned(),
            );
            (stem, "sqlite")
        } else {
            let stem: String = self
                .url
                .database
                .clone()
                .unwrap_or_else(|| "database".to_owned());
            (stem, if plain { "sql" } else { "dump" })
        };
        let stamp: String = chrono::Utc::now().format("%Y%m%d-%H%M%S").to_string();
        Path::new("backups").join(format!("{stem}_{stamp}.{ext}"))
    }

    /// The `docker exec` prefix for `tool`, the flags and the environment.
    fn docker_pg(
        &self,
        container: &str,
        tool: &str,
    ) -> Result<(Vec<String>, Vec<String>, ToolEnv), BackupError> {
        let docker: PathBuf = require_tool("docker")?;
        let (conn, env) = self.pg_conn(false);
        let prefix: Vec<String> = vec![
            docker.to_string_lossy().into_owned(),
            "exec".to_owned(),
            "-i".to_owned(),
            "-e".to_owned(),
            "PGPASSWORD".to_owned(),
            container.to_owned(),
            tool.to_owned(),
        ];
        Ok((prefix, conn, env))
    }

    /// Dump the database to `output`, or to
    /// `backups/<db>_<stamp>.<ext>`, and return the path written.
    ///
    /// On PostgreSQL `plain` picks the format; `None` infers it from the
    /// extension (`.sql` is plain). SQLite ignores it.
    ///
    /// # Errors
    ///
    /// [`BackupError`] with the Python message: the tool is missing or
    /// failed (the partial dump is removed), the SQLite file is missing or
    /// in memory, or the backend is not supported.
    pub fn backup(
        &self,
        output: Option<&Path>,
        plain: Option<bool>,
    ) -> Result<PathBuf, BackupError> {
        let plain: bool = plain.unwrap_or_else(|| {
            output.is_some_and(|path| path.extension().is_some_and(|ext| ext == "sql"))
        });
        let dest: PathBuf = output.map_or_else(|| self.default_output(plain), Path::to_path_buf);
        let format: Vec<String> = if plain {
            Vec::new()
        } else {
            vec!["-Fc".to_owned()]
        };
        match self.url.backend.as_str() {
            "postgresql" => {
                if let Some(container) = &self.docker_container {
                    let (prefix, conn, env) = self.docker_pg(container, "pg_dump")?;
                    open_backup_file(&dest)?;
                    run_to_file(&[prefix, format, conn].concat(), &dest, &env)?;
                } else {
                    let tool: PathBuf = require_tool("pg_dump")?;
                    let (conn, env) = self.pg_conn(true);
                    open_backup_file(&dest)?;
                    let args: Vec<String> = [
                        vec![tool.to_string_lossy().into_owned()],
                        format,
                        vec!["-f".to_owned(), dest.to_string_lossy().into_owned()],
                        conn,
                    ]
                    .concat();
                    if let Err(error) = run(&args, &env) {
                        let _ = fs::remove_file(&dest);
                        return Err(error);
                    }
                }
            }
            "sqlite" => {
                let source: PathBuf = self.sqlite_path()?;
                if !source.is_file() {
                    return Err(BackupError::Failed(format!(
                        "SQLite database file not found: {}",
                        display(&source)
                    )));
                }
                open_backup_file(&dest)?;
                let mut reader: File = File::open(&source)?;
                let mut writer: File = OpenOptions::new().write(true).truncate(true).open(&dest)?;
                io::copy(&mut reader, &mut writer)?;
            }
            backend => {
                return Err(BackupError::UnsupportedBackend(format!(
                    "backup is not supported for backend '{backend}'."
                )));
            }
        }
        Ok(dest)
    }

    /// Restore the database from `source`.
    ///
    /// `clean` drops the existing objects first (`--clean --if-exists` for
    /// a custom dump, a reset of the `public` schema for a `.sql`). On
    /// SQLite the file is copied over the database, which is always clean.
    ///
    /// # Errors
    ///
    /// [`BackupError`] with the Python message: `source` is missing, a
    /// tool is missing or failed, or the backend is not supported.
    pub fn restore(&self, source: &Path, clean: bool) -> Result<(), BackupError> {
        if !source.is_file() {
            return Err(BackupError::SourceNotFound(format!(
                "backup file not found: {}",
                display(source)
            )));
        }
        match self.url.backend.as_str() {
            "postgresql" => self.pg_restore(source, clean),
            "sqlite" => {
                let dest: PathBuf = self.sqlite_path()?;
                if let Some(parent) = dest
                    .parent()
                    .filter(|parent| !parent.as_os_str().is_empty())
                {
                    fs::create_dir_all(parent)?;
                }
                fs::copy(source, &dest)?;
                Ok(())
            }
            backend => Err(BackupError::UnsupportedBackend(format!(
                "restore is not supported for backend '{backend}'."
            ))),
        }
    }

    /// The PostgreSQL restore, local or in the container.
    fn pg_restore(&self, source: &Path, clean: bool) -> Result<(), BackupError> {
        let is_sql: bool = source.extension().is_some_and(|ext| ext == "sql");
        let stop: Vec<String> = vec!["-v".to_owned(), "ON_ERROR_STOP=1".to_owned()];
        let reset: Vec<String> = vec!["-c".to_owned(), RESET_PUBLIC_SCHEMA.to_owned()];
        let clean_flags: Vec<String> = if clean {
            vec!["--clean".to_owned(), "--if-exists".to_owned()]
        } else {
            Vec::new()
        };
        let no_owner: Vec<String> = vec!["--no-owner".to_owned()];
        if let Some(container) = &self.docker_container {
            if is_sql {
                let (prefix, conn, env) = self.docker_pg(container, "psql")?;
                if clean {
                    run(
                        &[prefix.clone(), conn.clone(), stop.clone(), reset].concat(),
                        &env,
                    )?;
                }
                return run_from_file(&[prefix, conn, stop].concat(), source, &env);
            }
            let (prefix, conn, env) = self.docker_pg(container, "pg_restore")?;
            return run_from_file(
                &[prefix, no_owner, clean_flags, conn].concat(),
                source,
                &env,
            );
        }
        let (conn, env) = self.pg_conn(true);
        let source_arg: String = source.to_string_lossy().into_owned();
        if is_sql {
            let psql: Vec<String> = vec![require_tool("psql")?.to_string_lossy().into_owned()];
            if clean {
                run(
                    &[psql.clone(), conn.clone(), stop.clone(), reset].concat(),
                    &env,
                )?;
            }
            let file: Vec<String> = vec!["-f".to_owned(), source_arg];
            return run(&[psql, conn, stop, file].concat(), &env);
        }
        let tool: Vec<String> = vec![require_tool("pg_restore")?.to_string_lossy().into_owned()];
        run(
            &[tool, no_owner, clean_flags, conn, vec![source_arg]].concat(),
            &env,
        )
    }

    /// The SQLite database file.
    fn sqlite_path(&self) -> Result<PathBuf, BackupError> {
        match self.url.database.as_deref() {
            None | Some(":memory:") => Err(BackupError::Failed(
                "cannot back up an in-memory SQLite database.".to_owned(),
            )),
            Some(database) => Ok(PathBuf::from(database)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{UrlParts, display, parse_url};
    use std::path::Path;

    #[test]
    fn urls_split_like_make_url() {
        assert_eq!(
            parse_url("postgresql+asyncpg://alice:s%40cret@db.local:5433/shop?ssl=true"),
            UrlParts {
                backend: "postgresql".to_owned(),
                username: Some("alice".to_owned()),
                password: Some("s@cret".to_owned()),
                host: Some("db.local".to_owned()),
                port: Some("5433".to_owned()),
                database: Some("shop".to_owned()),
            }
        );
        assert_eq!(
            parse_url("sqlite+aiosqlite:////var/app.db")
                .database
                .as_deref(),
            Some("/var/app.db")
        );
        assert_eq!(parse_url("sqlite://").database, None);
        assert_eq!(
            parse_url("postgresql://[::1]:5432/db").host.as_deref(),
            Some("::1")
        );
        assert_eq!(display(Path::new("./data/app.db")), "data/app.db");
        assert_eq!(display(Path::new("/var/./app.db")), "/var/app.db");
    }
}
