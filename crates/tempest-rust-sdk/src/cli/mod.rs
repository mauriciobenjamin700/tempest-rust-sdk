//! The `tempest` command line (feature `cli`): the port of
//! `tempest_fastapi_sdk.cli` (D45).
//!
//! Two binaries share this module. `cargo install tempest-rust-sdk
//! --features cli` installs the global `tempest`, which scaffolds projects
//! (`new`, `generate`), prints secrets and checks what it can reach. A
//! service builds its own `tempest` (`src/bin/tempest.rs`, written by
//! `tempest new`) with [`Tempest`], registering what Python imports by
//! dotted path: the settings type, the user entity and its own commands.
//!
//! ```
//! use tempest_rust_sdk::cli::Tempest;
//!
//! let tempest: Tempest = Tempest::new();
//! let mut stdin: &[u8] = b"";
//! let (mut out, mut err): (Vec<u8>, Vec<u8>) = (Vec::new(), Vec::new());
//! let mut io = tempest_rust_sdk::cli::CliIo {
//!     cwd: std::env::temp_dir(),
//!     env: Default::default(),
//!     stdin: &mut stdin,
//!     stdin_interactive: false,
//!     stdout: &mut out,
//!     stderr: &mut err,
//! };
//! assert_eq!(tempest.run_with(["tempest", "secrets", "generate", "-l", "16"], &mut io), 0);
//! assert_eq!(String::from_utf8(out).unwrap().trim_end().len(), 22);
//! ```

mod checks;
mod compose;
mod doctor;
mod io;
#[cfg(feature = "mercado-pago")]
mod mercado_pago;
mod scaffold;
mod secrets;
#[cfg(all(feature = "api", feature = "auth", feature = "db"))]
mod users;

use std::process::ExitCode;
use std::sync::Arc;

pub use clap;
use clap::{CommandFactory, FromArgMatches, Parser, Subcommand};

pub use self::checks::NO_SETTINGS_HINT;
pub use self::compose::{
    MAILHOG_IMAGE, MINIO_IMAGE, MINIO_MC_IMAGE, POSTGRES_IMAGE, RABBITMQ_EXTRAS, RABBITMQ_IMAGE,
    REDIS_EXTRAS, REDIS_IMAGE, env_block_for, generate_compose, parse_extras,
};
pub use self::doctor::{CheckOutcome, DOCTOR_FAIL, DOCTOR_OK, DOCTOR_SKIP, NO_SETTINGS_DETAIL};
pub use self::io::{CliIo, read_dotenv_key};
#[cfg(all(feature = "mercado-pago", feature = "api", feature = "testing"))]
pub use self::mercado_pago::DEFAULT_FAKE_API_PORT;
#[cfg(feature = "mercado-pago")]
pub use self::mercado_pago::{DEFAULT_SECRET_ENV, DEFAULT_WEBHOOK_URL};
pub use self::scaffold::{BASE_FEATURES, ScaffoldFile, ScaffoldOptions, scaffold_files};
pub use self::secrets::{DEFAULT_SECRET_KEYS, OsSecretSource, PLACEHOLDER_MARKERS, SecretSource};
#[cfg(all(feature = "api", feature = "auth", feature = "db"))]
pub use self::users::{NO_DATABASE_URL, NO_REFRESH_TOKENS_NOTE, UserCommandOptions};
use crate::checks::CheckContext;
use crate::python;
use crate::settings::{BaseAppSettings, SettingsSources};

/// The settings a project binary loaded: Python's settings object.
pub struct LoadedSettings {
    /// The struct name, Python's `type(settings).__name__`.
    pub name: String,
    /// What the checks and `doctor` read.
    pub context: Box<dyn CheckContext>,
}

impl std::fmt::Debug for LoadedSettings {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("LoadedSettings")
            .field("name", &self.name)
            .finish_non_exhaustive()
    }
}

/// Builds the project's settings from a command's environment and `.env`.
pub type SettingsLoader = Box<dyn Fn(&CliIo<'_>) -> Result<LoadedSettings, String>>;

/// A command a project adds to its `tempest`: Python's
/// `mount_project_commands`.
pub type ProjectCommandHandler = Box<dyn Fn(&clap::ArgMatches, &mut CliIo<'_>) -> i32>;

/// The SDK's own commands.
#[derive(Debug, Parser)]
#[command(
    name = "tempest",
    about = "Tempest Rust SDK CLI — scaffold projects and operate a service.",
    disable_version_flag = true,
    arg_required_else_help = true
)]
struct Cli {
    /// Show the SDK version and exit.
    #[arg(short = 'V', long = "version")]
    version: bool,
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Show the SDK version (alias of --version).
    Version,
    /// Scaffold a new layered axum service using the SDK conventions.
    New(scaffold::NewArgs),
    /// Regenerate scaffolded artifacts in an existing project.
    Generate(scaffold::GenerateArgs),
    /// Run system checks against the project's settings.
    CheckConfig(checks::CheckConfigArgs),
    /// Connect to everything this service depends on and report back.
    Doctor(doctor::DoctorArgs),
    /// Generate and rotate application secrets.
    #[command(subcommand)]
    Secrets(secrets::SecretsCommand),
    /// Simulate Mercado Pago's webhook for a local service.
    #[cfg(feature = "mercado-pago")]
    #[command(subcommand)]
    MercadoPago(mercado_pago::MercadoPagoCommand),
    /// Seed and inspect users (writes through the project's user entity).
    #[cfg(all(feature = "api", feature = "auth", feature = "db"))]
    #[command(subcommand)]
    User(users::UserCommand),
}

/// The `tempest` command line of a binary: the SDK's commands plus what
/// the project registers.
pub struct Tempest {
    settings: Option<SettingsLoader>,
    secrets: Arc<dyn SecretSource>,
    commands: Vec<(clap::Command, ProjectCommandHandler)>,
    #[cfg(all(feature = "api", feature = "auth", feature = "db"))]
    users: Option<Box<dyn users::UserCommands>>,
}

impl std::fmt::Debug for Tempest {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Tempest")
            .field("settings", &self.settings.is_some())
            .field("commands", &self.commands.len())
            .finish_non_exhaustive()
    }
}

impl Default for Tempest {
    fn default() -> Self {
        Self::new()
    }
}

impl Tempest {
    /// The SDK's commands only: the global `tempest`.
    #[must_use]
    pub fn new() -> Self {
        Self {
            settings: None,
            secrets: Arc::new(OsSecretSource),
            commands: Vec::new(),
            #[cfg(all(feature = "api", feature = "auth", feature = "db"))]
            users: None,
        }
    }

    /// Read the project's settings as `S`, from the environment and the
    /// `.env` of the working directory: what Python finds at
    /// `src/core/settings.py`. `check-config`, `doctor` and `user` use it.
    #[must_use]
    pub fn settings<S: BaseAppSettings + 'static>(mut self) -> Self {
        self.settings = Some(Box::new(|io: &CliIo<'_>| {
            let sources: SettingsSources = SettingsSources::new()
                .with_envs(io.env.clone())
                .with_env_file(io.cwd.join(".env"));
            S::load_from(sources)
                .map(|settings| LoadedSettings {
                    name: S::TITLE.to_owned(),
                    context: Box::new(settings),
                })
                .map_err(|error| error.to_string())
        }));
        self
    }

    /// Read the settings with a loader of your own.
    #[must_use]
    pub fn settings_with(mut self, loader: SettingsLoader) -> Self {
        self.settings = Some(loader);
        self
    }

    /// Enable `tempest user` over the user entity `U`: what Python imports
    /// from `src.db.models:UserModel`.
    #[cfg(all(feature = "api", feature = "auth", feature = "db"))]
    #[must_use]
    pub fn users<U: crate::auth::service::AuthUserModel + 'static>(
        mut self,
        options: UserCommandOptions,
    ) -> Self {
        self.users = Some(Box::new(users::EntityUserCommands::<U> {
            options,
            entity: std::marker::PhantomData,
        }));
        self
    }

    /// Add a project command. One whose name collides with a built-in is
    /// skipped with a warning, so the SDK's commands always win.
    #[must_use]
    pub fn command(
        mut self,
        command: clap::Command,
        handler: impl Fn(&clap::ArgMatches, &mut CliIo<'_>) -> i32 + 'static,
    ) -> Self {
        self.commands.push((command, Box::new(handler)));
        self
    }

    /// Replace the random source of `tempest secrets`.
    #[must_use]
    pub fn secret_source(mut self, source: impl SecretSource + 'static) -> Self {
        self.secrets = Arc::new(source);
        self
    }

    /// Run with the process arguments and terminal, then exit.
    #[must_use]
    pub fn run(self) -> ExitCode {
        let code: i32 = io::with_process_io(|io| self.run_with(std::env::args_os(), io));
        ExitCode::from(u8::try_from(code).unwrap_or(1))
    }

    /// Run `args` (the program name first) against `io` and return the
    /// exit code.
    pub fn run_with<I, T>(&self, args: I, io: &mut CliIo<'_>) -> i32
    where
        I: IntoIterator<Item = T>,
        T: Into<std::ffi::OsString> + Clone,
    {
        let mut command: clap::Command = Cli::command();
        let builtin: Vec<String> = command
            .get_subcommands()
            .map(|sub| sub.get_name().to_owned())
            .collect();
        let mut mounted: Vec<usize> = Vec::new();
        for (index, (project, _)) in self.commands.iter().enumerate() {
            let name: &str = project.get_name();
            if builtin.iter().any(|taken| taken == name) {
                io.echo_err(&format!(
                    "tempest: skipping project command {} — it collides with a built-in command.",
                    python::repr_str(name)
                ));
                continue;
            }
            command = command.subcommand(project.clone());
            mounted.push(index);
        }
        let matches: clap::ArgMatches = match command.try_get_matches_from(args) {
            Ok(matches) => matches,
            Err(error) => {
                let rendered: String = error.render().to_string();
                if error.use_stderr() {
                    let _ = write!(io.stderr, "{rendered}");
                } else {
                    let _ = write!(io.stdout, "{rendered}");
                }
                return error.exit_code();
            }
        };
        if let Some((name, sub)) = matches.subcommand()
            && let Some(index) = mounted
                .iter()
                .find(|index| self.commands[**index].0.get_name() == name)
        {
            return (self.commands[*index].1)(sub, io);
        }
        let cli: Cli = match Cli::from_arg_matches(&matches) {
            Ok(cli) => cli,
            Err(error) => {
                let _ = write!(io.stderr, "{}", error.render());
                return 2;
            }
        };
        if cli.version {
            io.echo(&version_line());
            return 0;
        }
        self.dispatch(cli.command, io)
    }

    fn dispatch(&self, command: Option<Command>, io: &mut CliIo<'_>) -> i32 {
        match command {
            None => 0,
            Some(Command::Version) => {
                io.echo(&version_line());
                0
            }
            Some(Command::New(args)) => scaffold::run_new(&args, io),
            Some(Command::Generate(args)) => scaffold::run_generate(&args, io),
            Some(Command::CheckConfig(args)) => checks::run(&args, self.settings.as_ref(), io),
            Some(Command::Doctor(args)) => doctor::run(&args, self.settings.as_ref(), io),
            Some(Command::Secrets(command)) => secrets::run(&command, self.secrets.as_ref(), io),
            #[cfg(feature = "mercado-pago")]
            Some(Command::MercadoPago(command)) => mercado_pago::run(&command, io),
            #[cfg(all(feature = "api", feature = "auth", feature = "db"))]
            Some(Command::User(command)) => {
                if let Some(users) = &self.users {
                    users.run(&command, self.settings.as_ref(), io)
                } else {
                    io.echo_err(NO_USER_ENTITY);
                    2
                }
            }
        }
    }
}

/// What `tempest user` prints in a binary that registered no user entity.
pub const NO_USER_ENTITY: &str = "error: this tempest binary has no user entity. Run the project's own (cargo run --bin tempest -- user ...), built with Tempest::users.";

/// `tempest --version`: the crate and its version.
fn version_line() -> String {
    format!("tempest-rust-sdk {}", env!("CARGO_PKG_VERSION"))
}
