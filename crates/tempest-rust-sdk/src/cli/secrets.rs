//! `tempest secrets`: generate, seed and rotate application secrets.
//!
//! Port of `tempest_fastapi_sdk.cli.secrets`. `generate` prints and writes
//! nothing; `init` fills the keys a `.env` leaves unset; `rotate` replaces
//! them, backing the file up first; `vapid` writes the Web Push key pair.

use std::path::{Path, PathBuf};

use clap::{Args, Subcommand};
use indexmap::IndexMap;
use serde_json::Value;

use super::io::CliIo;
use crate::encoding::encode_base64;
use crate::python;

/// The keys `init` and `rotate` touch by default: what a Tempest service
/// signs with. Database and object-store credentials are external, not
/// values the service may regenerate.
///
/// Ported from `tempest_fastapi_sdk`'s `_DEFAULT_KEYS`.
pub const DEFAULT_SECRET_KEYS: [&str; 2] = ["JWT_SECRET", "TOKEN_SECRET"];

/// Substrings (compared lowercased) that mark a value as a template
/// stand-in rather than a secret.
///
/// Ported from `tempest_fastapi_sdk`'s `_PLACEHOLDER_MARKERS`.
pub const PLACEHOLDER_MARKERS: [&str; 6] = [
    "change-me",
    "changeme",
    "change_me",
    "your-secret",
    "placeholder",
    "todo",
];

/// The two variables of the Web Push key pair.
const VAPID_KEYS: [&str; 2] = ["VAPID_PUBLIC_KEY", "VAPID_PRIVATE_KEY"];

/// Where `tempest secrets` gets its randomness.
///
/// [`OsSecretSource`] in production; a test installs a deterministic one
/// with [`Tempest::secret_source`](super::Tempest::secret_source).
pub trait SecretSource: Send + Sync {
    /// A URL-safe token with `nbytes` bytes of entropy: Python's
    /// `secrets.token_urlsafe`.
    fn token_urlsafe(&self, nbytes: usize) -> String;

    /// A P-256 key pair as `(public, private)`, both unpadded URL-safe
    /// base64: the 65-byte uncompressed point and the 32-byte scalar.
    fn vapid_keypair(&self) -> (String, String);
}

/// The operating system's random generator.
#[derive(Debug, Clone, Copy, Default)]
pub struct OsSecretSource;

impl SecretSource for OsSecretSource {
    fn token_urlsafe(&self, nbytes: usize) -> String {
        let mut bytes: Vec<u8> = vec![0; nbytes];
        getrandom::fill(&mut bytes).expect("the operating system's random generator failed");
        encode_base64(&bytes)
    }

    fn vapid_keypair(&self) -> (String, String) {
        loop {
            let mut scalar: [u8; 32] = [0; 32];
            getrandom::fill(&mut scalar).expect("the operating system's random generator failed");
            if let Ok(secret) = p256::SecretKey::from_slice(&scalar) {
                let point = p256::elliptic_curve::sec1::ToSec1Point::to_sec1_point(
                    &secret.public_key(),
                    false,
                );
                return (encode_base64(point.as_bytes()), encode_base64(&scalar));
            }
        }
    }
}

/// `tempest secrets` sub-commands.
#[derive(Debug, Subcommand)]
pub(super) enum SecretsCommand {
    /// Print fresh secrets to stdout, writing nothing.
    Generate(GenerateArgs),
    /// Fill the secret keys a `.env` leaves unset, keeping the rest.
    Init(InitArgs),
    /// Generate fresh secrets and write them to `.env` (or print them).
    Rotate(RotateArgs),
    /// Generate the Web Push (VAPID) key pair for this service.
    Vapid(VapidArgs),
}

#[derive(Debug, Args)]
pub(super) struct GenerateArgs {
    /// Comma-separated env var names to label the output with (prints
    /// 'KEY=value' lines). Omitted, bare values are printed.
    #[arg(short = 'k', long = "keys", default_value = "")]
    keys: String,
    /// How many secrets to print. Refused together with --keys.
    #[arg(short = 'c', long = "count", default_value_t = 1, value_parser = clap::value_parser!(u32).range(1..))]
    count: u32,
    /// Bytes of entropy per secret (URL-safe encoded longer).
    #[arg(short = 'l', long = "length", default_value_t = 48, value_parser = clap::value_parser!(u32).range(16..))]
    length: u32,
    /// Print a JSON object (with --keys) or array (without).
    #[arg(long = "json")]
    json: bool,
}

#[derive(Debug, Args)]
pub(super) struct InitArgs {
    /// Comma-separated env var names to fill.
    #[arg(short = 'k', long = "keys", default_value = "JWT_SECRET,TOKEN_SECRET")]
    keys: String,
    /// Path to the .env file to fill.
    #[arg(short = 'e', long = "env", default_value = ".env")]
    env: String,
    /// Bytes of entropy per secret (URL-safe encoded longer).
    #[arg(short = 'l', long = "length", default_value_t = 48, value_parser = clap::value_parser!(u32).range(16..))]
    length: u32,
    /// Also replace keys that already hold a real value (backs the file up).
    #[arg(short = 'f', long = "force")]
    force: bool,
}

#[derive(Debug, Args)]
pub(super) struct RotateArgs {
    /// Comma-separated env var names to rotate.
    #[arg(short = 'k', long = "keys", default_value = "JWT_SECRET,TOKEN_SECRET")]
    keys: String,
    /// Path to the .env file to rewrite.
    #[arg(short = 'e', long = "env", default_value = ".env")]
    env: String,
    /// Bytes of entropy per secret (URL-safe encoded longer).
    #[arg(short = 'l', long = "length", default_value_t = 48, value_parser = clap::value_parser!(u32).range(16..))]
    length: u32,
    /// Print the generated secrets to stdout instead of writing .env.
    #[arg(long = "print")]
    print: bool,
    /// Skip writing the .env.bak backup before rewriting.
    #[arg(long = "no-backup")]
    no_backup: bool,
}

#[derive(Debug, Args)]
pub(super) struct VapidArgs {
    /// Path to the .env file to write the pair into.
    #[arg(short = 'e', long = "env", default_value = ".env")]
    env: String,
    /// Contact advertised in the VAPID JWT ('mailto:you@example.com' or
    /// `https://example.com`). Written as `VAPID_SUBJECT` when given.
    #[arg(short = 's', long = "subject", default_value = "")]
    subject: String,
    /// Print the pair to stdout instead of writing .env.
    #[arg(long = "print")]
    print: bool,
    /// Replace a VAPID key pair the .env already holds.
    #[arg(short = 'f', long = "force")]
    force: bool,
}

/// Run one `tempest secrets` command and return its exit code.
pub(super) fn run(command: &SecretsCommand, source: &dyn SecretSource, io: &mut CliIo<'_>) -> i32 {
    let outcome: Result<(), i32> = match command {
        SecretsCommand::Generate(args) => generate(args, source, io),
        SecretsCommand::Init(args) => init(args, source, io),
        SecretsCommand::Rotate(args) => rotate(args, source, io),
        SecretsCommand::Vapid(args) => vapid(args, source, io),
    };
    outcome.err().unwrap_or(0)
}

/// The non-empty names of a comma-separated `--keys`, in order.
fn split_keys(keys: &str, io: &mut CliIo<'_>) -> Result<Vec<String>, i32> {
    let names: Vec<String> = keys
        .split(',')
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(str::to_owned)
        .collect();
    if names.is_empty() {
        io.echo_err("error: --keys produced no names.");
        return Err(2);
    }
    Ok(names)
}

/// The `KEY` of a `.env` line, `export ` prefix and spaces removed.
///
/// Python keeps the prefix in the key (`export Y` is not `Y`), so a key the
/// file sets with `export` reads as missing and gets a second line (D11).
fn line_key(line: &str) -> Option<&str> {
    let stripped: &str = line.trim();
    if stripped.is_empty() || stripped.starts_with('#') {
        return None;
    }
    let (key, _) = stripped.split_once('=')?;
    let key: &str = key.trim();
    Some(key.strip_prefix("export ").map_or(key, str::trim))
}

/// `KEY -> value` for every assignment of a `.env` file, empty when the
/// file is absent: Python's `_read_env_values`, plus the `export` prefix.
fn read_env_values(path: &Path) -> IndexMap<String, String> {
    let Ok(text) = std::fs::read_to_string(path) else {
        return IndexMap::new();
    };
    text.lines()
        .filter_map(|line| {
            let key: &str = line_key(line)?;
            let (_, value) = line.split_once('=')?;
            Some((key.to_owned(), value.trim().to_owned()))
        })
        .collect()
}

/// Whether `value` still needs a real secret: missing, empty, or holding
/// one of the [`PLACEHOLDER_MARKERS`].
fn looks_unset(value: Option<&String>) -> bool {
    value.is_none_or(|value| {
        let lowered: String = value.to_lowercase();
        value.is_empty()
            || PLACEHOLDER_MARKERS
                .iter()
                .any(|marker| lowered.contains(marker))
    })
}

/// Owner-only permissions (`0600`), as Python's `_restrict`; a failure is
/// ignored, as there.
fn restrict(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
    }
    #[cfg(not(unix))]
    let _ = path;
}

/// Apply `values` to a `.env` file: existing lines replaced in place,
/// missing keys appended. Returns `(updated, appended)`.
fn rewrite_env(
    path: &Path,
    values: &IndexMap<String, String>,
) -> std::io::Result<(Vec<String>, Vec<String>)> {
    let text: String = std::fs::read_to_string(path).unwrap_or_default();
    let mut remaining: IndexMap<String, String> = values.clone();
    let mut updated: Vec<String> = Vec::new();
    let mut lines: Vec<String> = Vec::new();
    for line in text.lines() {
        let key: Option<String> = line_key(line)
            .filter(|key| remaining.contains_key(*key))
            .map(str::to_owned);
        match key.and_then(|key| remaining.shift_remove(&key).map(|value| (key, value))) {
            Some((key, value)) => {
                let export: &str = if line.trim_start().starts_with("export ") {
                    "export "
                } else {
                    ""
                };
                lines.push(format!("{export}{key}={value}"));
                updated.push(key);
            }
            None => lines.push(line.to_owned()),
        }
    }
    let appended: Vec<String> = remaining.keys().cloned().collect();
    lines.extend(
        remaining
            .iter()
            .map(|(key, value)| format!("{key}={value}")),
    );
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(path, lines.join("\n") + "\n")?;
    restrict(path);
    Ok((updated, appended))
}

/// Copy `path` to `<path>.bak`, owner-only. `None` when there is no file.
fn backup(path: &Path) -> std::io::Result<Option<PathBuf>> {
    if !path.is_file() {
        return Ok(None);
    }
    let mut name = path.as_os_str().to_owned();
    name.push(".bak");
    let target: PathBuf = PathBuf::from(name);
    std::fs::write(&target, std::fs::read(path)?)?;
    restrict(&target);
    Ok(Some(target))
}

/// The display form of a path the user typed: relative stays relative.
fn shown(typed: &str, path: &Path, io: &CliIo<'_>) -> String {
    let typed_path: &Path = Path::new(typed);
    if typed_path.is_absolute() || typed.starts_with('~') {
        return path.display().to_string();
    }
    path.strip_prefix(&io.cwd).map_or_else(
        |_| path.display().to_string(),
        |relative| relative.display().to_string(),
    )
}

fn io_error(error: &std::io::Error, io: &mut CliIo<'_>) -> i32 {
    io.echo_err(&format!("error: {error}"));
    1
}

fn report_backup(typed: &str, path: &Path, io: &mut CliIo<'_>) -> Result<(), i32> {
    match backup(path) {
        Ok(Some(target)) => {
            let line: String = format!(
                "Backed up {} -> {}",
                shown(typed, path, io),
                shown(typed, &target, io)
            );
            io.echo(&line);
            Ok(())
        }
        Ok(None) => Ok(()),
        Err(error) => Err(io_error(&error, io)),
    }
}

fn length_of(length: u32) -> usize {
    usize::try_from(length).unwrap_or(usize::MAX)
}

fn generate(args: &GenerateArgs, source: &dyn SecretSource, io: &mut CliIo<'_>) -> Result<(), i32> {
    let names: Vec<String> = if args.keys.is_empty() {
        Vec::new()
    } else {
        split_keys(&args.keys, io)?
    };
    if !names.is_empty() && args.count != 1 {
        io.echo_err("error: --count and --keys set the same thing. Pass one name per secret, or drop --keys.");
        return Err(2);
    }
    let unique: std::collections::HashSet<&String> = names.iter().collect();
    if unique.len() != names.len() {
        io.echo_err("error: --keys repeats a name.");
        return Err(2);
    }
    let length: usize = length_of(args.length);
    if !names.is_empty() {
        let values: IndexMap<String, String> = names
            .into_iter()
            .map(|name| (name, source.token_urlsafe(length)))
            .collect();
        if args.json {
            let object: serde_json::Map<String, Value> = values
                .into_iter()
                .map(|(name, value)| (name, Value::String(value)))
                .collect();
            io.echo(&python::dumps_indent(&Value::Object(object), 2, true));
        } else {
            for (name, value) in &values {
                io.echo(&format!("{name}={value}"));
            }
        }
        return Ok(());
    }
    let generated: Vec<String> = (0..args.count)
        .map(|_| source.token_urlsafe(length))
        .collect();
    if args.json {
        let array: Vec<Value> = generated.into_iter().map(Value::String).collect();
        io.echo(&python::dumps_indent(&Value::Array(array), 2, true));
    } else {
        for value in &generated {
            io.echo(value);
        }
    }
    Ok(())
}

fn init(args: &InitArgs, source: &dyn SecretSource, io: &mut CliIo<'_>) -> Result<(), i32> {
    let names: Vec<String> = split_keys(&args.keys, io)?;
    let path: PathBuf = io.resolve(&args.env);
    let current: IndexMap<String, String> = read_env_values(&path);
    let targets: Vec<String> = names
        .iter()
        .filter(|name| args.force || looks_unset(current.get(*name)))
        .cloned()
        .collect();
    let kept: Vec<String> = names
        .iter()
        .filter(|name| !targets.contains(name))
        .cloned()
        .collect();
    if targets.is_empty() {
        for name in &kept {
            io.echo(&format!("kept {name} (already set)"));
        }
        io.echo("Nothing to do.");
        return Ok(());
    }
    if args.force && targets.iter().any(|name| !looks_unset(current.get(name))) {
        report_backup(&args.env, &path, io)?;
    }
    let length: usize = length_of(args.length);
    let values: IndexMap<String, String> = targets
        .iter()
        .map(|name| (name.clone(), source.token_urlsafe(length)))
        .collect();
    let (updated, appended) = rewrite_env(&path, &values).map_err(|error| io_error(&error, io))?;
    for name in &updated {
        let reason: &str = if args.force {
            "replaced"
        } else if current.get(name).is_some_and(|value| !value.is_empty()) {
            "was placeholder"
        } else {
            "was empty"
        };
        io.echo(&format!("set {name} ({reason})"));
    }
    for name in &appended {
        io.echo(&format!("set {name} (was missing)"));
    }
    for name in &kept {
        io.echo(&format!("kept {name} (already set)"));
    }
    Ok(())
}

fn rotate(args: &RotateArgs, source: &dyn SecretSource, io: &mut CliIo<'_>) -> Result<(), i32> {
    let names: Vec<String> = split_keys(&args.keys, io)?;
    let length: usize = length_of(args.length);
    let values: IndexMap<String, String> = names
        .into_iter()
        .map(|name| (name, source.token_urlsafe(length)))
        .collect();
    if args.print {
        for (name, value) in &values {
            io.echo(&format!("{name}={value}"));
        }
        return Ok(());
    }
    let path: PathBuf = io.resolve(&args.env);
    if !args.no_backup {
        report_backup(&args.env, &path, io)?;
    }
    let (updated, appended) = rewrite_env(&path, &values).map_err(|error| io_error(&error, io))?;
    for key in &updated {
        io.echo(&format!("rotated {key}"));
    }
    for key in &appended {
        io.echo(&format!("added {key}"));
    }
    io.echo("Done. Rotating JWT_SECRET invalidates existing tokens — restart the service to load the new values.");
    Ok(())
}

fn vapid(args: &VapidArgs, source: &dyn SecretSource, io: &mut CliIo<'_>) -> Result<(), i32> {
    let path: PathBuf = io.resolve(&args.env);
    if !args.print && !args.force {
        let current: IndexMap<String, String> = read_env_values(&path);
        let existing: Vec<&str> = VAPID_KEYS
            .into_iter()
            .filter(|key| !looks_unset(current.get(*key)))
            .collect();
        if !existing.is_empty() {
            let line: String = format!(
                "error: {} already holds {}. Replacing the pair invalidates every existing browser subscription — pass --force if that is what you want.",
                shown(&args.env, &path, io),
                existing.join(", ")
            );
            io.echo_err(&line);
            return Err(1);
        }
    }
    let (public_key, private_key) = source.vapid_keypair();
    let mut values: IndexMap<String, String> = IndexMap::new();
    values.insert("VAPID_PUBLIC_KEY".to_owned(), public_key);
    values.insert("VAPID_PRIVATE_KEY".to_owned(), private_key);
    if !args.subject.is_empty() {
        values.insert("VAPID_SUBJECT".to_owned(), args.subject.clone());
    }
    if args.print {
        for (name, value) in &values {
            io.echo(&format!("{name}={value}"));
        }
        return Ok(());
    }
    report_backup(&args.env, &path, io)?;
    let (updated, appended) = rewrite_env(&path, &values).map_err(|error| io_error(&error, io))?;
    for name in updated.iter().chain(&appended) {
        io.echo(&format!("set {name}"));
    }
    io.echo("Done. Serve VAPID_PUBLIC_KEY to the browser as applicationServerKey.");
    Ok(())
}
