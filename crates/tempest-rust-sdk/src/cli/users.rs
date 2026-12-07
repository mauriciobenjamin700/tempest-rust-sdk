//! `tempest user`: seed and inspect users from the command line.
//!
//! Port of the `create`, `list`, `show`, `activate`, `deactivate`,
//! `delete`, `sessions`, `promote` and `revoke` commands of
//! `tempest_fastapi_sdk.cli.user`, over the project's user entity given to
//! [`Tempest::users`](super::Tempest::users) (D45).

use std::marker::PhantomData;
use std::path::PathBuf;

use chrono::{DateTime, Utc};
use clap::{Args, Subcommand};
use sea_orm::sea_query::{Expr, ValueType};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, ConnectionTrait, DatabaseConnection, DbErr, EntityTrait,
    IdenStatic, Iterable, ModelTrait, QueryFilter, QueryOrder, TransactionTrait, Value as SqlValue,
};
use serde_json::{Map, Value};
use uuid::Uuid;

use super::io::{CliIo, anchor_sqlite, read_dotenv_key};
use super::{LoadedSettings, SettingsLoader};
use crate::auth::service::{AuthUserModel, revoke_user_refresh_tokens};
use crate::auth::{PasswordPolicy, PasswordUtils, check_password_policy};
use crate::db::model::utc_now;
use crate::db::user_refresh_token_model as refresh_tokens;
use crate::db::{AsyncDatabaseManager, DatabaseOptions};
use crate::python;

/// The message `user` commands print when no `DATABASE_URL` is found.
///
/// Ported from `tempest_fastapi_sdk`'s `_resolve_database_url` (user).
pub const NO_DATABASE_URL: &str = "error: DATABASE_URL not set and no usable settings or .env here. Run inside the project root or export DATABASE_URL.";

/// How the `user` commands treat the tables around the user table.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct UserCommandOptions {
    /// The service stores refresh tokens in the SDK's
    /// `user_refresh_tokens` table: `deactivate` and `delete` revoke or
    /// remove them, and `sessions` lists them. Python finds the table at
    /// `src.db.models:UserRefreshTokenModel`; a Rust binary is told.
    pub refresh_tokens: bool,
    /// The password rules `create` enforces. `None` reads the
    /// `AUTH_PASSWORD_*` fields of the registered settings, falling back to
    /// [`PasswordPolicy::default`], as Python does.
    pub password_policy: Option<PasswordPolicy>,
    /// The bcrypt cost of new hashes; `None` is 12.
    pub bcrypt_rounds: Option<u32>,
}

/// `tempest user` sub-commands.
#[derive(Debug, Subcommand)]
pub(super) enum UserCommand {
    /// Create one user row and print its id.
    Create(CreateArgs),
    /// Print one row per user: id, email, admin, active.
    List(ListArgs),
    /// Print every column of one user, found by email.
    Show(ShowArgs),
    /// Set `is_active=True` for an existing user.
    Activate(EmailArgs),
    /// Set `is_active=False` and revoke the user's sessions.
    Deactivate(EmailArgs),
    /// Delete one user row, found by email.
    Delete(DeleteArgs),
    /// List (or revoke) the DB-backed sessions of one user.
    Sessions(SessionsArgs),
    /// Set `is_admin=True` for an existing user.
    Promote(EmailArgs),
    /// Set `is_admin=False` for an existing user.
    Revoke(EmailArgs),
}

#[derive(Debug, Args)]
pub(super) struct CreateArgs {
    /// Email, normalized to lowercase, must be unique.
    #[arg(short = 'e', long = "email")]
    email: String,
    /// Password. Omit to read it from stdin (avoids leaving the secret in
    /// shell history).
    #[arg(short = 'p', long = "password")]
    password: Option<String>,
    /// Make the user an administrator.
    #[arg(long = "admin", overrides_with = "no_admin")]
    admin: bool,
    /// Make the user a regular account.
    #[arg(long = "no-admin", overrides_with = "admin")]
    no_admin: bool,
    /// Name of the audit event. Accepted for Python parity; needs an audit
    /// table, which the Rust command does not write yet.
    #[arg(long = "event")]
    event: Option<String>,
}

#[derive(Debug, Args)]
pub(super) struct ListArgs {
    /// List only users with `is_admin=True`.
    #[arg(long = "admin")]
    admin: bool,
}

#[derive(Debug, Args)]
pub(super) struct ShowArgs {
    /// Email of the user to print.
    #[arg(short = 'e', long = "email")]
    email: String,
    /// Print the row as a JSON object instead of aligned pairs.
    #[arg(long = "json")]
    json: bool,
}

#[derive(Debug, Args)]
pub(super) struct EmailArgs {
    /// Email of the user.
    #[arg(short = 'e', long = "email")]
    email: String,
}

#[derive(Debug, Args)]
pub(super) struct DeleteArgs {
    /// Email of the user to delete.
    #[arg(short = 'e', long = "email")]
    email: String,
    /// Confirm the deletion. Required outside an interactive terminal.
    #[arg(short = 'y', long = "yes")]
    yes: bool,
}

#[derive(Debug, Args)]
pub(super) struct SessionsArgs {
    /// Email of the user whose sessions to inspect.
    #[arg(short = 'e', long = "email")]
    email: String,
    /// Revoke every active refresh token instead of listing them.
    #[arg(long = "revoke")]
    revoke: bool,
}

/// The `user` commands of one user entity, behind a trait object so the
/// [`Tempest`](super::Tempest) builder is not generic.
pub(super) trait UserCommands {
    fn run(
        &self,
        command: &UserCommand,
        settings: Option<&SettingsLoader>,
        io: &mut CliIo<'_>,
    ) -> i32;
}

/// The `user` commands over the entity `U`.
pub(super) struct EntityUserCommands<U> {
    pub(super) options: UserCommandOptions,
    pub(super) entity: PhantomData<fn() -> U>,
}

/// Why a command stopped: the exit code, its message already printed.
type Exit = i32;

fn no_user(email: &str, io: &mut CliIo<'_>) -> Exit {
    io.echo_err(&format!(
        "error: no user found with email {}.",
        python::repr_str(email)
    ));
    1
}

fn db_error(error: &DbErr, io: &mut CliIo<'_>) -> Exit {
    io.echo_err(&format!("error: {error}"));
    1
}

/// `DATABASE_URL` from the environment, the settings, then `.env`, a
/// relative SQLite path anchored at the working directory.
fn database_url(settings: Option<&SettingsLoader>, io: &mut CliIo<'_>) -> Result<String, Exit> {
    if let Some(url) = io.var("DATABASE_URL") {
        return Ok(anchor_sqlite(url, &io.cwd));
    }
    let from_settings: Option<String> = settings
        .and_then(|load| load(io).ok())
        .and_then(|loaded: LoadedSettings| loaded.context.attribute("DATABASE_URL"))
        .map(|value| python::str_value(&value))
        .filter(|url| !url.is_empty());
    if let Some(url) = from_settings {
        return Ok(anchor_sqlite(&url, &io.cwd));
    }
    let env_file: PathBuf = io.cwd.join(".env");
    if let Some(url) = read_dotenv_key(&env_file, "DATABASE_URL") {
        return Ok(anchor_sqlite(&url, &io.cwd));
    }
    io.echo_err(NO_DATABASE_URL);
    Err(2)
}

/// The settings' `AUTH_PASSWORD_*` policy, or the defaults: Python's
/// `_resolve_password_policy`.
fn settings_policy(settings: Option<&SettingsLoader>, io: &CliIo<'_>) -> PasswordPolicy {
    let Some(Ok(loaded)) = settings.map(|load| load(io)) else {
        return PasswordPolicy::default();
    };
    let read = |name: &str| loaded.context.attribute(name);
    match (
        read("AUTH_PASSWORD_MIN_LENGTH").and_then(|value| value.as_u64()),
        read("AUTH_PASSWORD_MAX_BYTES").and_then(|value| value.as_u64()),
        read("AUTH_PASSWORD_REQUIRE_COMPLEXITY").and_then(|value| value.as_bool()),
    ) {
        (Some(min_length), Some(max_bytes), Some(require_complexity)) => PasswordPolicy {
            min_length: usize::try_from(min_length).unwrap_or(usize::MAX),
            max_bytes: usize::try_from(max_bytes).unwrap_or(usize::MAX),
            require_complexity,
        },
        _ => PasswordPolicy::default(),
    }
}

/// The plaintext of `--password`, or two lines read from stdin, checked
/// against the policy: Python's `_read_password`.
///
/// The prompt cannot switch the terminal echo off (no `unsafe`, no
/// terminal crate), so it warns as Python's `getpass` fallback does (D11).
fn read_password(
    password: Option<&str>,
    policy: &PasswordPolicy,
    io: &mut CliIo<'_>,
) -> Result<String, Exit> {
    let plain: String = if let Some(password) = password.filter(|password| !password.is_empty()) {
        password.to_owned()
    } else {
        io.echo_err("Warning: Password input may be echoed.");
        let first: String = io.prompt("Password: ").unwrap_or_default();
        io.echo_err("Warning: Password input may be echoed.");
        let confirm: String = io.prompt("Confirm: ").unwrap_or_default();
        if first != confirm {
            io.echo_err("error: passwords do not match.");
            return Err(2);
        }
        first
    };
    if let Some(violation) = check_password_policy(&plain, policy) {
        io.echo_err(&format!("error: {}.", violation.message));
        return Err(2);
    }
    Ok(plain)
}

/// Python's `str()` of a column value.
fn value_text(value: &SqlValue) -> String {
    match json_value(value) {
        Value::Null => "None".to_owned(),
        Value::Bool(true) => "True".to_owned(),
        Value::Bool(false) => "False".to_owned(),
        Value::String(text) => text,
        other => python::repr_value(&other),
    }
}

fn datetime_text(value: &DateTime<Utc>) -> String {
    python::isoformat(value).replacen('T', " ", 1)
}

/// A column value as `json.dumps(default=str)` sees it.
fn json_value(value: &SqlValue) -> Value {
    match value {
        SqlValue::Bool(flag) => flag.map_or(Value::Null, Value::Bool),
        SqlValue::String(text) => text
            .as_ref()
            .map_or(Value::Null, |text| Value::String(text.clone())),
        SqlValue::Uuid(id) => id
            .as_ref()
            .map_or(Value::Null, |id| Value::String(id.to_string())),
        SqlValue::ChronoDateTimeUtc(at) => at
            .as_ref()
            .map_or(Value::Null, |at| Value::String(datetime_text(at))),
        SqlValue::TinyInt(number) => number.map_or(Value::Null, Value::from),
        SqlValue::SmallInt(number) => number.map_or(Value::Null, Value::from),
        SqlValue::Int(number) => number.map_or(Value::Null, Value::from),
        SqlValue::BigInt(number) => number.map_or(Value::Null, Value::from),
        SqlValue::Unsigned(number) => number.map_or(Value::Null, Value::from),
        SqlValue::BigUnsigned(number) => number.map_or(Value::Null, Value::from),
        SqlValue::Double(number) => number.map_or(Value::Null, Value::from),
        SqlValue::Float(number) => number.map_or(Value::Null, Value::from),
        other => Value::String(format!("{other:?}")),
    }
}

/// The columns of `U` in the order Python's mapper lists a
/// `BaseUserModel`: the user columns, the project's own, then the base
/// columns (`id`, `is_active`, `created_at`, `updated_at`).
fn show_columns<U: AuthUserModel>() -> Vec<U::Column> {
    let base: [String; 4] = [
        U::id_column(),
        U::is_active_column(),
        U::created_at_column(),
        U::updated_at_column(),
    ]
    .map(|column| column.as_str().to_owned());
    let (tail, head): (Vec<U::Column>, Vec<U::Column>) =
        U::Column::iter().partition(|column| base.iter().any(|name| name == column.as_str()));
    head.into_iter().chain(tail).collect()
}

impl<U: AuthUserModel> EntityUserCommands<U> {
    async fn connect(url: &str) -> Result<(AsyncDatabaseManager, DatabaseConnection), DbErr> {
        let manager: AsyncDatabaseManager =
            AsyncDatabaseManager::new(url, DatabaseOptions::default());
        manager.connect().await?;
        let connection: DatabaseConnection = manager.connection()?;
        Ok((manager, connection))
    }

    async fn find<C: ConnectionTrait>(
        connection: &C,
        email: &str,
    ) -> Result<Option<U::Model>, DbErr> {
        U::find()
            .filter(U::email_column().eq(email.to_lowercase()))
            .one(connection)
            .await
    }

    fn id_of(model: &U::Model) -> String {
        value_text(&model.get(U::id_column()))
    }

    fn uuid_of(model: &U::Model) -> Uuid {
        <Uuid as ValueType>::try_from(model.get(U::id_column())).unwrap_or_default()
    }

    async fn set_column<C: ConnectionTrait>(
        connection: &C,
        id: Uuid,
        column: U::Column,
        value: bool,
    ) -> Result<(), DbErr> {
        U::update_many()
            .col_expr(column, Expr::value(value))
            .col_expr(U::updated_at_column(), Expr::value(utc_now()))
            .filter(U::id_column().eq(id))
            .exec(connection)
            .await
            .map(|_| ())
    }

    async fn create(
        &self,
        args: &CreateArgs,
        settings: Option<&SettingsLoader>,
        io: &mut CliIo<'_>,
    ) -> Result<(), Exit> {
        if args.event.is_some() {
            io.echo_err("error: --event needs --audit-model.");
            return Err(2);
        }
        let policy: PasswordPolicy = self
            .options
            .password_policy
            .unwrap_or_else(|| settings_policy(settings, io));
        let password: String = read_password(args.password.as_deref(), &policy, io)?;
        let is_admin: bool = if args.admin {
            true
        } else if args.no_admin || !io.stdin_interactive {
            false
        } else {
            io.prompt("Should this user be an administrator? [y/N]: ")
                .is_some_and(|answer| matches!(answer.trim().to_lowercase().as_str(), "y" | "yes"))
        };
        let url: String = database_url(settings, io)?;
        let hashed: String = PasswordUtils::new(self.options.bcrypt_rounds.unwrap_or(12), true)
            .hash(&password)
            .map_err(|violation| {
                io.echo_err(&format!("error: {}.", violation.message));
                2
            })?;
        let (manager, connection) = Self::connect(&url)
            .await
            .map_err(|error| db_error(&error, io))?;
        let id: Uuid = Uuid::new_v4();
        let now: DateTime<Utc> = utc_now();
        let mut active: U::ActiveModel = <U::ActiveModel as ActiveModelTrait>::default();
        active.set(U::id_column(), id.into());
        active.set(U::email_column(), args.email.trim().to_lowercase().into());
        active.set(U::hashed_password_column(), hashed.into());
        active.set(U::is_admin_column(), is_admin.into());
        active.set(U::is_active_column(), true.into());
        active.set(U::created_at_column(), now.into());
        active.set(U::updated_at_column(), now.into());
        let inserted: Result<(), DbErr> = U::insert(active)
            .exec_without_returning(&connection)
            .await
            .map(|_| ());
        let _ = manager.disconnect().await;
        if let Err(error) = inserted {
            io.echo_err(&format!("error: could not insert user: {error}"));
            return Err(1);
        }
        let role: &str = if is_admin { "admin" } else { "user" };
        io.echo(&format!("Created {role}: {} (id={id})", args.email));
        Ok(())
    }

    async fn list(args: &ListArgs, url: &str, io: &mut CliIo<'_>) -> Result<(), Exit> {
        let (manager, connection) = Self::connect(url)
            .await
            .map_err(|error| db_error(&error, io))?;
        let mut query = U::find();
        if args.admin {
            query = query.filter(U::is_admin_column().eq(true));
        }
        let rows: Result<Vec<U::Model>, DbErr> = query.all(&connection).await;
        let _ = manager.disconnect().await;
        let rows: Vec<U::Model> = rows.map_err(|error| db_error(&error, io))?;
        if rows.is_empty() {
            io.echo("(no users)");
            return Ok(());
        }
        for row in &rows {
            let admin: bool =
                <bool as ValueType>::try_from(row.get(U::is_admin_column())).unwrap_or(false);
            let is_active: bool =
                <bool as ValueType>::try_from(row.get(U::is_active_column())).unwrap_or(false);
            io.echo(&format!(
                "{}  {}  {}  {}",
                Self::id_of(row),
                value_text(&row.get(U::email_column())),
                if admin { "+admin" } else { "      " },
                if is_active { "active" } else { "inactive" }
            ));
        }
        Ok(())
    }

    async fn show(args: &ShowArgs, url: &str, io: &mut CliIo<'_>) -> Result<(), Exit> {
        let (manager, connection) = Self::connect(url)
            .await
            .map_err(|error| db_error(&error, io))?;
        let found: Result<Option<U::Model>, DbErr> = Self::find(&connection, &args.email).await;
        let _ = manager.disconnect().await;
        let Some(row) = found.map_err(|error| db_error(&error, io))? else {
            return Err(no_user(&args.email, io));
        };
        let printable: Vec<(String, SqlValue)> = show_columns::<U>()
            .into_iter()
            .map(|column| {
                let name: String = column.as_str().to_owned();
                let value: SqlValue = if column.as_str() == U::hashed_password_column().as_str() {
                    SqlValue::String(Some("(redacted)".to_owned()))
                } else {
                    row.get(column)
                };
                (name, value)
            })
            .collect();
        if args.json {
            let object: Map<String, Value> = printable
                .iter()
                .map(|(name, value)| (name.clone(), json_value(value)))
                .collect();
            io.echo(&python::dumps_indent(&Value::Object(object), 2, true));
            return Ok(());
        }
        let width: usize = printable
            .iter()
            .map(|(name, _)| name.len())
            .max()
            .unwrap_or(0);
        for (name, value) in &printable {
            io.echo(&format!("{name:<width$}  {}", value_text(value)));
        }
        Ok(())
    }

    async fn set_active(
        &self,
        email: &str,
        is_active: bool,
        url: &str,
        io: &mut CliIo<'_>,
    ) -> Result<(), Exit> {
        let (manager, connection) = Self::connect(url)
            .await
            .map_err(|error| db_error(&error, io))?;
        let outcome: Result<Option<(String, u64)>, DbErr> = async {
            let transaction = connection.begin().await?;
            let Some(row) = Self::find(&transaction, email).await? else {
                return Ok(None);
            };
            let id: Uuid = Self::uuid_of(&row);
            Self::set_column(&transaction, id, U::is_active_column(), is_active).await?;
            let mut revoked: u64 = 0;
            if !is_active && self.options.refresh_tokens {
                revoked = revoke_user_refresh_tokens(&transaction, id, utc_now())
                    .await
                    .map_err(|error| DbErr::Custom(error.to_string()))?;
            }
            transaction.commit().await?;
            Ok(Some((Self::id_of(&row), revoked)))
        }
        .await;
        let _ = manager.disconnect().await;
        let Some((id, revoked)) = outcome.map_err(|error| db_error(&error, io))? else {
            return Err(no_user(email, io));
        };
        let verb: &str = if is_active {
            "Activated"
        } else {
            "Deactivated"
        };
        io.echo(&format!("{verb} {} (id={id})", email.to_lowercase()));
        if is_active {
            return Ok(());
        }
        if self.options.refresh_tokens {
            io.echo(&format!("Revoked {revoked} active refresh token(s)."));
        } else {
            io.echo_err(NO_REFRESH_TOKENS_NOTE);
        }
        Ok(())
    }

    async fn set_admin(
        email: &str,
        is_admin: bool,
        url: &str,
        io: &mut CliIo<'_>,
    ) -> Result<(), Exit> {
        let (manager, connection) = Self::connect(url)
            .await
            .map_err(|error| db_error(&error, io))?;
        let outcome: Result<Option<String>, DbErr> = async {
            let Some(row) = Self::find(&connection, email).await? else {
                return Ok(None);
            };
            Self::set_column(
                &connection,
                Self::uuid_of(&row),
                U::is_admin_column(),
                is_admin,
            )
            .await?;
            Ok(Some(Self::id_of(&row)))
        }
        .await;
        let _ = manager.disconnect().await;
        let Some(id) = outcome.map_err(|error| db_error(&error, io))? else {
            return Err(no_user(email, io));
        };
        let verb: &str = if is_admin {
            "Promoted"
        } else {
            "Revoked admin from"
        };
        io.echo(&format!("{verb} {} (id={id})", email.to_lowercase()));
        Ok(())
    }

    async fn delete(&self, args: &DeleteArgs, url: &str, io: &mut CliIo<'_>) -> Result<(), Exit> {
        let (manager, connection) = Self::connect(url)
            .await
            .map_err(|error| db_error(&error, io))?;
        let outcome: Result<Option<String>, DbErr> = async {
            let transaction = connection.begin().await?;
            let Some(row) = Self::find(&transaction, &args.email).await? else {
                return Ok(None);
            };
            let id: Uuid = Self::uuid_of(&row);
            if self.options.refresh_tokens {
                refresh_tokens::Entity::delete_many()
                    .filter(refresh_tokens::Column::UserId.eq(id))
                    .exec(&transaction)
                    .await?;
            }
            U::delete_many()
                .filter(U::id_column().eq(id))
                .exec(&transaction)
                .await?;
            transaction.commit().await?;
            Ok(Some(Self::id_of(&row)))
        }
        .await;
        let _ = manager.disconnect().await;
        let Some(id) = outcome.map_err(|error| db_error(&error, io))? else {
            return Err(no_user(&args.email, io));
        };
        io.echo(&format!("Deleted {} (id={id})", args.email.to_lowercase()));
        Ok(())
    }

    async fn sessions(args: &SessionsArgs, url: &str, io: &mut CliIo<'_>) -> Result<(), Exit> {
        let (manager, connection) = Self::connect(url)
            .await
            .map_err(|error| db_error(&error, io))?;
        let outcome: Result<Option<SessionsOutcome>, DbErr> = async {
            let Some(row) = Self::find(&connection, &args.email).await? else {
                return Ok(None);
            };
            let id: Uuid = Self::uuid_of(&row);
            if args.revoke {
                let transaction = connection.begin().await?;
                let revoked: u64 = revoke_user_refresh_tokens(&transaction, id, utc_now())
                    .await
                    .map_err(|error| DbErr::Custom(error.to_string()))?;
                transaction.commit().await?;
                return Ok(Some(SessionsOutcome::Revoked(revoked)));
            }
            let tokens: Vec<refresh_tokens::Model> = refresh_tokens::Entity::find()
                .filter(refresh_tokens::Column::UserId.eq(id))
                .order_by_desc(refresh_tokens::Column::CreatedAt)
                .all(&connection)
                .await?;
            Ok(Some(SessionsOutcome::Listed(tokens)))
        }
        .await;
        let _ = manager.disconnect().await;
        match outcome.map_err(|error| db_error(&error, io))? {
            None => Err(no_user(&args.email, io)),
            Some(SessionsOutcome::Revoked(revoked)) => {
                io.echo(&format!("Revoked {revoked} active refresh token(s)."));
                Ok(())
            }
            Some(SessionsOutcome::Listed(tokens)) => {
                io.echo("ID  FAMILY  CREATED  EXPIRES  STATE");
                for token in &tokens {
                    io.echo(&format!(
                        "{}  {}  {}  {}  {}",
                        token.id,
                        token.family_id,
                        datetime_text(&token.created_at),
                        datetime_text(&token.expires_at),
                        if token.revoked_at.is_some() {
                            "revoked"
                        } else {
                            "active"
                        }
                    ));
                }
                Ok(())
            }
        }
    }
}

/// What `sessions` found.
enum SessionsOutcome {
    Revoked(u64),
    Listed(Vec<refresh_tokens::Model>),
}

/// The note `deactivate` prints when the binary registers no refresh-token
/// table: Python's names the model path it looked for (D11).
pub const NO_REFRESH_TOKENS_NOTE: &str = "note: this tempest binary registers no refresh-token table, so no session was revoked. Set UserCommandOptions::refresh_tokens if the service stores them.";

impl<U: AuthUserModel> UserCommands for EntityUserCommands<U> {
    fn run(
        &self,
        command: &UserCommand,
        settings: Option<&SettingsLoader>,
        io: &mut CliIo<'_>,
    ) -> i32 {
        if let UserCommand::Delete(args) = command
            && !args.yes
        {
            if !io.stdin_interactive {
                io.echo_err("error: deleting a user is irreversible. Pass --yes to confirm.");
                return 1;
            }
            let question: String =
                format!("Delete {} permanently? [y/N]: ", args.email.to_lowercase());
            let confirmed: bool = io
                .prompt(&question)
                .is_some_and(|answer| matches!(answer.trim().to_lowercase().as_str(), "y" | "yes"));
            if !confirmed {
                io.echo_err("Aborted.");
                return 1;
            }
        }
        if let UserCommand::Sessions(_) = command
            && !self.options.refresh_tokens
        {
            io.echo_err("error: this tempest binary registers no refresh-token table. Set UserCommandOptions::refresh_tokens if the service stores them.");
            return 2;
        }
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("a current-thread tokio runtime");
        let outcome: Result<(), Exit> = runtime.block_on(async {
            if let UserCommand::Create(args) = command {
                return self.create(args, settings, io).await;
            }
            let url: String = database_url(settings, io)?;
            match command {
                UserCommand::Create(_) => Ok(()),
                UserCommand::List(args) => Self::list(args, &url, io).await,
                UserCommand::Show(args) => Self::show(args, &url, io).await,
                UserCommand::Activate(args) => self.set_active(&args.email, true, &url, io).await,
                UserCommand::Deactivate(args) => {
                    self.set_active(&args.email, false, &url, io).await
                }
                UserCommand::Delete(args) => self.delete(args, &url, io).await,
                UserCommand::Sessions(args) => Self::sessions(args, &url, io).await,
                UserCommand::Promote(args) => Self::set_admin(&args.email, true, &url, io).await,
                UserCommand::Revoke(args) => Self::set_admin(&args.email, false, &url, io).await,
            }
        });
        outcome.err().unwrap_or(0)
    }
}
