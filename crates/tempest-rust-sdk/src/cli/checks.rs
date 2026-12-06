//! `tempest check-config`: the system checks against the project's
//! settings, as a CI gate.
//!
//! Port of the `check-config` command of `tempest_fastapi_sdk.cli.main`.

use clap::Args;

use super::io::CliIo;
use super::{LoadedSettings, SettingsLoader};
use crate::checks::{CheckContext, CheckLevelEnum, CheckMessage, RunChecksOptions, run_checks};

/// What `check-config` prints when the binary knows no settings type.
///
/// Python's says `Pass --settings module:attr.`: a Rust binary cannot
/// import a module by name, so the settings come from
/// [`Tempest::settings`](super::Tempest::settings) (D11).
pub const NO_SETTINGS_HINT: &str = "Could not auto-detect a settings object. Register it with Tempest::settings in the project's own tempest binary (cargo run --bin tempest -- check-config).";

#[derive(Debug, Args)]
pub(super) struct CheckConfigArgs {
    /// Only run checks carrying one of these tags.
    #[arg(short = 't', long = "tag")]
    tag: Vec<String>,
    /// Level that makes the command exit non-zero
    /// (debug/info/warning/error/critical).
    #[arg(long = "fail-level", default_value = "error")]
    fail_level: String,
}

/// A level by name, case-insensitively: Python's `CheckLevelEnum[name.upper()]`.
pub(super) fn level_named(name: &str) -> Option<CheckLevelEnum> {
    [
        CheckLevelEnum::Debug,
        CheckLevelEnum::Info,
        CheckLevelEnum::Warning,
        CheckLevelEnum::Error,
        CheckLevelEnum::Critical,
    ]
    .into_iter()
    .find(|level| level.name() == name.to_uppercase())
}

/// Run `check-config` and return its exit code.
pub(super) fn run(
    args: &CheckConfigArgs,
    settings_loader: Option<&SettingsLoader>,
    io: &mut CliIo<'_>,
) -> i32 {
    let Some(threshold) = level_named(&args.fail_level) else {
        io.echo_err(&format!(
            "Error: Invalid value: Unknown --fail-level {}; expected one of debug/info/warning/error/critical.",
            crate::python::repr_str(&args.fail_level)
        ));
        return 2;
    };
    let loaded: Option<LoadedSettings> = match settings_loader.map(|load| load(io)) {
        Some(Ok(loaded)) => Some(loaded),
        Some(Err(message)) => {
            io.echo_err(&format!("error: {message}"));
            return 1;
        }
        None => {
            io.echo_err(NO_SETTINGS_HINT);
            None
        }
    };
    let tags: Vec<&str> = args.tag.iter().map(String::as_str).collect();
    let context: Option<&dyn CheckContext> = loaded.as_ref().map(|loaded| loaded.context.as_ref());
    let messages: Vec<CheckMessage> = run_checks(
        context,
        RunChecksOptions {
            tags: (!tags.is_empty()).then_some(tags.as_slice()),
            registry: None,
        },
    );
    for message in &messages {
        io.echo(&message.to_string());
    }
    let serious: usize = messages
        .iter()
        .filter(|message| message.is_serious(threshold))
        .count();
    if messages.is_empty() {
        io.echo("System check identified no issues.");
    } else {
        io.echo(&format!(
            "{} message(s), {serious} at/above {}.",
            messages.len(),
            threshold.name()
        ));
    }
    i32::from(serious > 0)
}
