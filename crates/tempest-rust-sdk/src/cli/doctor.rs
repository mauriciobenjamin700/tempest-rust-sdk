//! `tempest doctor`: connect to everything the service depends on.
//!
//! Port of `tempest_fastapi_sdk.cli.doctor`. Every line is a real
//! connection; a dependency the project never configured reads `skip`,
//! never `ok`.

use std::time::Duration;

use clap::Args;
use serde_json::{Map, Value};

use super::io::CliIo;
use super::{LoadedSettings, SettingsLoader};
use crate::checks::{CheckContext, CheckLevelEnum, CheckMessage, RunChecksOptions, run_checks};
use crate::python;
#[cfg(any(feature = "db", feature = "cache", feature = "queue"))]
use crate::urls::mask_url_password;

/// `status` of a check that connected.
pub const DOCTOR_OK: &str = "ok";
/// `status` of a check that could not connect.
pub const DOCTOR_FAIL: &str = "fail";
/// `status` of a capability the project did not configure.
pub const DOCTOR_SKIP: &str = "skip";

/// The `settings` line when the binary knows no settings type.
///
/// Python's reads `no <root>/core/settings.py here — run inside the
/// project root`; a Rust binary has no file to import (D11).
pub const NO_SETTINGS_DETAIL: &str =
    "no settings registered — run the project's own tempest binary";

/// One line of the report: Python's `CheckOutcome`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckOutcome {
    /// What was checked.
    pub name: String,
    /// [`DOCTOR_OK`], [`DOCTOR_FAIL`] or [`DOCTOR_SKIP`].
    pub status: &'static str,
    /// The evidence: a version, an endpoint, or the error.
    pub detail: String,
}

impl CheckOutcome {
    fn new(name: &str, status: &'static str, detail: impl Into<String>) -> Self {
        Self {
            name: name.to_owned(),
            status,
            detail: detail.into(),
        }
    }
}

#[derive(Debug, Args)]
pub(super) struct DoctorArgs {
    /// Seconds to wait for each network probe.
    #[arg(long = "timeout", default_value_t = 10.0, value_parser = parse_timeout)]
    timeout: f64,
    /// Print the report as a JSON array instead of a table.
    #[arg(long = "json")]
    json: bool,
}

fn parse_timeout(text: &str) -> Result<f64, String> {
    let value: f64 = text
        .trim()
        .parse()
        .map_err(|_| format!("{text:?} is not a valid float."))?;
    if value < 0.1 {
        return Err(format!("{text} is not in the range x>=0.1."));
    }
    Ok(value)
}

/// A settings attribute as text: Python's `getattr(settings, name, "")`
/// read for truthiness.
fn text_attribute(context: Option<&dyn CheckContext>, name: &str) -> String {
    context
        .and_then(|context| context.attribute(name))
        .map(|value| python::str_value(&value))
        .unwrap_or_default()
}

/// The URL of a dependency: the environment variable first, then the
/// settings attribute of the same name.
fn configured_url(io: &CliIo<'_>, context: Option<&dyn CheckContext>, name: &str) -> String {
    io.var(name)
        .map_or_else(|| text_attribute(context, name), str::to_owned)
}

/// Whether a field still holds its declared default and no variable
/// overrides it: Python's `_is_untouched_default`.
fn is_untouched_default(
    io: &CliIo<'_>,
    context: &dyn CheckContext,
    field: &str,
    env_vars: &[&str],
) -> bool {
    if env_vars.iter().any(|name| io.var(name).is_some()) {
        return false;
    }
    match context.declared_default(field) {
        Some(default) => context.attribute(field).unwrap_or(Value::Null) == default,
        None => false,
    }
}

/// The `skip` of a probe whose URL is still the mixin default: Python
/// checks it after the empty URL and before the driver import.
fn untouched_url_skip(
    io: &CliIo<'_>,
    context: Option<&dyn CheckContext>,
    check: &str,
    field: &str,
    url: &str,
) -> Option<CheckOutcome> {
    (!url.is_empty()
        && context.is_some_and(|context| is_untouched_default(io, context, field, &[field])))
    .then(|| {
        CheckOutcome::new(
            check,
            DOCTOR_SKIP,
            format!("{field} is still the mixin default"),
        )
    })
}

fn settings_check(loaded: Option<&Result<LoadedSettings, String>>) -> CheckOutcome {
    match loaded {
        Some(Ok(loaded)) => CheckOutcome::new("settings", DOCTOR_OK, loaded.name.clone()),
        Some(Err(message)) => CheckOutcome::new("settings", DOCTOR_FAIL, message.clone()),
        None => CheckOutcome::new("settings", DOCTOR_SKIP, NO_SETTINGS_DETAIL),
    }
}

#[cfg(feature = "db")]
async fn database_check(url: String, cwd: &std::path::Path) -> CheckOutcome {
    use crate::db::{AsyncDatabaseManager, DatabaseOptions};

    if url.is_empty() {
        return CheckOutcome::new("database", DOCTOR_SKIP, "no DATABASE_URL");
    }
    let manager: AsyncDatabaseManager = AsyncDatabaseManager::new(
        &super::io::anchor_sqlite(&url, cwd),
        DatabaseOptions::default(),
    );
    let safe: String = mask_url_password(&url);
    if let Err(error) = manager.connect().await {
        return CheckOutcome::new(
            "database",
            DOCTOR_FAIL,
            format!("DbErr: {}", mask_url_password(&error.to_string())),
        );
    }
    let alive: bool = manager.health_check().await;
    let _ = manager.disconnect().await;
    if alive {
        CheckOutcome::new("database", DOCTOR_OK, safe)
    } else {
        CheckOutcome::new(
            "database",
            DOCTOR_FAIL,
            format!("{safe} did not answer SELECT 1"),
        )
    }
}

#[cfg(not(feature = "db"))]
#[expect(
    clippy::unused_async,
    reason = "the same shape as the probe the db feature compiles"
)]
async fn database_check(url: String, _cwd: &std::path::Path) -> CheckOutcome {
    if url.is_empty() {
        return CheckOutcome::new("database", DOCTOR_SKIP, "no DATABASE_URL");
    }
    CheckOutcome::new("database", DOCTOR_SKIP, "the db feature is not enabled")
}

#[cfg(feature = "cache")]
async fn redis_check(url: String, timeout: Duration) -> CheckOutcome {
    use crate::cache::AsyncRedisManager;
    use crate::cache::redis::aio::ConnectionManagerConfig;

    if url.is_empty() {
        return CheckOutcome::new("redis", DOCTOR_SKIP, "no REDIS_URL");
    }
    let manager: AsyncRedisManager = AsyncRedisManager::with_config(
        url.clone(),
        ConnectionManagerConfig::new()
            .set_number_of_retries(0)
            .set_connection_timeout(Some(timeout))
            .set_response_timeout(Some(timeout)),
    );
    if let Err(error) = manager.connect().await {
        return CheckOutcome::new(
            "redis",
            DOCTOR_FAIL,
            format!("CacheError: {}", mask_url_password(&error.to_string())),
        );
    }
    let alive: bool = tokio::time::timeout(timeout, manager.health_check())
        .await
        .unwrap_or(false);
    manager.disconnect();
    CheckOutcome::new(
        "redis",
        if alive { DOCTOR_OK } else { DOCTOR_FAIL },
        mask_url_password(&url),
    )
}

#[cfg(not(feature = "cache"))]
#[expect(
    clippy::unused_async,
    reason = "the same shape as the probe the cache feature compiles"
)]
async fn redis_check(url: String, _timeout: Duration) -> CheckOutcome {
    if url.is_empty() {
        return CheckOutcome::new("redis", DOCTOR_SKIP, "no REDIS_URL");
    }
    CheckOutcome::new("redis", DOCTOR_SKIP, "the cache feature is not enabled")
}

#[cfg(feature = "queue")]
async fn rabbitmq_check(url: String, timeout: Duration) -> CheckOutcome {
    use crate::queue::{MessageBroker, RabbitOptions};

    if url.is_empty() {
        return CheckOutcome::new("rabbitmq", DOCTOR_SKIP, "no RABBITMQ_URL");
    }
    let broker: MessageBroker = MessageBroker::rabbitmq(url.clone(), RabbitOptions::default());
    match tokio::time::timeout(timeout, broker.connect()).await {
        Ok(Ok(())) => {}
        Ok(Err(error)) => {
            return CheckOutcome::new(
                "rabbitmq",
                DOCTOR_FAIL,
                format!("QueueError: {}", mask_url_password(&error.to_string())),
            );
        }
        Err(_) => {
            return CheckOutcome::new(
                "rabbitmq",
                DOCTOR_FAIL,
                "TimeoutError: connecting timed out",
            );
        }
    }
    let alive: bool = broker.health_check().await;
    broker.disconnect().await;
    CheckOutcome::new(
        "rabbitmq",
        if alive { DOCTOR_OK } else { DOCTOR_FAIL },
        mask_url_password(&url),
    )
}

#[cfg(not(feature = "queue"))]
#[expect(
    clippy::unused_async,
    reason = "the same shape as the probe the queue feature compiles"
)]
async fn rabbitmq_check(url: String, _timeout: Duration) -> CheckOutcome {
    if url.is_empty() {
        return CheckOutcome::new("rabbitmq", DOCTOR_SKIP, "no RABBITMQ_URL");
    }
    CheckOutcome::new("rabbitmq", DOCTOR_SKIP, "the queue feature is not enabled")
}

/// Open the SMTP connection, read the `220` greeting and say `QUIT`.
async fn smtp_probe(host: &str, port: u16) -> std::io::Result<()> {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    let stream: tokio::net::TcpStream = tokio::net::TcpStream::connect((host, port)).await?;
    let mut reader: BufReader<tokio::net::TcpStream> = BufReader::new(stream);
    let mut greeting: String = String::new();
    reader.read_line(&mut greeting).await?;
    if !greeting.starts_with("220") {
        return Err(std::io::Error::other(format!(
            "unexpected greeting {}",
            python::repr_str(greeting.trim_end())
        )));
    }
    reader.get_mut().write_all(b"QUIT\r\n").await?;
    Ok(())
}

async fn smtp_check(io_vars: SmtpInputs, timeout: Duration) -> CheckOutcome {
    let SmtpInputs {
        host,
        port,
        enabled,
        untouched,
    } = io_vars;
    if !enabled {
        return CheckOutcome::new("smtp", DOCTOR_SKIP, "EMAIL_ENABLED=false");
    }
    if host.is_empty() {
        return CheckOutcome::new("smtp", DOCTOR_SKIP, "no SMTP_HOST");
    }
    if untouched {
        return CheckOutcome::new("smtp", DOCTOR_SKIP, "SMTP_HOST is still the mixin default");
    }
    let Ok(port_number) = u16::try_from(port) else {
        return CheckOutcome::new(
            "smtp",
            DOCTOR_FAIL,
            format!("{host}:{port} — ValueError: port out of range"),
        );
    };
    match tokio::time::timeout(timeout, smtp_probe(&host, port_number)).await {
        Ok(Ok(())) => CheckOutcome::new("smtp", DOCTOR_OK, format!("{host}:{port}")),
        Ok(Err(error)) => CheckOutcome::new(
            "smtp",
            DOCTOR_FAIL,
            format!("{host}:{port} — OSError: {error}"),
        ),
        Err(_) => CheckOutcome::new(
            "smtp",
            DOCTOR_FAIL,
            format!("{host}:{port} — TimeoutError: timed out connecting to {host} on port {port}"),
        ),
    }
}

/// What the SMTP check reads from the settings, gathered up front.
struct SmtpInputs {
    host: String,
    port: i64,
    enabled: bool,
    untouched: bool,
}

#[cfg(feature = "s3")]
async fn s3_check(inputs: S3Inputs) -> CheckOutcome {
    use crate::storage::{AsyncS3Client, S3Options};

    let client = AsyncS3Client::new(
        &inputs.endpoint,
        &inputs.access_key,
        &inputs.secret_key,
        S3Options {
            secure: inputs.secure,
            ..S3Options::default()
        },
    );
    let outcome = match client {
        Ok(client) => client.list_buckets().await,
        Err(error) => Err(error),
    };
    match outcome {
        Ok(buckets) => CheckOutcome::new(
            "s3",
            DOCTOR_OK,
            format!("{} ({} bucket(s))", inputs.endpoint, buckets.len()),
        ),
        Err(error) => CheckOutcome::new(
            "s3",
            DOCTOR_FAIL,
            format!("{} — StorageError: {error}", inputs.endpoint),
        ),
    }
}

#[cfg(not(feature = "s3"))]
#[expect(
    clippy::unused_async,
    reason = "the same shape as the probe the s3 feature compiles"
)]
async fn s3_check(_inputs: S3Inputs) -> CheckOutcome {
    CheckOutcome::new("s3", DOCTOR_SKIP, "the s3 feature is not enabled")
}

/// What the MinIO check reads from the settings, gathered up front.
#[cfg_attr(
    not(feature = "s3"),
    expect(dead_code, reason = "read by the s3 probe only")
)]
struct S3Inputs {
    endpoint: String,
    access_key: String,
    secret_key: String,
    secure: bool,
}

fn s3_skip(io: &CliIo<'_>, context: Option<&dyn CheckContext>) -> Option<CheckOutcome> {
    let endpoint: String = text_attribute(context, "STORAGE_ENDPOINT");
    let enabled: bool = context
        .and_then(|context| context.attribute("STORAGE_ENABLED"))
        .is_none_or(|value| value != Value::Bool(false));
    if !enabled {
        return Some(CheckOutcome::new(
            "s3",
            DOCTOR_SKIP,
            "STORAGE_ENABLED=false",
        ));
    }
    if endpoint.is_empty() {
        return Some(CheckOutcome::new("s3", DOCTOR_SKIP, "no STORAGE_ENDPOINT"));
    }
    if context.is_some_and(|context| {
        is_untouched_default(io, context, "STORAGE_ENDPOINT", &["STORAGE_ENDPOINT"])
    }) {
        return Some(CheckOutcome::new(
            "s3",
            DOCTOR_SKIP,
            "STORAGE_ENDPOINT is still the mixin default",
        ));
    }
    None
}

fn config_checks(context: Option<&dyn CheckContext>) -> CheckOutcome {
    let Some(context) = context else {
        return CheckOutcome::new("config checks", DOCTOR_SKIP, "no settings to check");
    };
    let messages: Vec<CheckMessage> = run_checks(Some(context), RunChecksOptions::default());
    let errors: Vec<&CheckMessage> = messages
        .iter()
        .filter(|message| message.is_serious(CheckLevelEnum::Error))
        .collect();
    if let Some(first) = errors.first() {
        return CheckOutcome::new(
            "config checks",
            DOCTOR_FAIL,
            format!("{} error(s), first: {}", errors.len(), first.message),
        );
    }
    CheckOutcome::new(
        "config checks",
        DOCTOR_OK,
        format!("no error ({} warning(s))", messages.len() - errors.len()),
    )
}

/// Every check of the report, in Python's order without its `python`
/// line (D11).
fn outcomes(
    settings_loader: Option<&SettingsLoader>,
    timeout: Duration,
    io: &CliIo<'_>,
) -> Vec<CheckOutcome> {
    let loaded: Option<Result<LoadedSettings, String>> = settings_loader.map(|load| load(io));
    let context: Option<&dyn CheckContext> = match &loaded {
        Some(Ok(loaded)) => Some(loaded.context.as_ref()),
        _ => None,
    };
    let mut report: Vec<CheckOutcome> = vec![
        CheckOutcome::new(
            "sdk",
            DOCTOR_OK,
            format!("tempest-rust-sdk {}", env!("CARGO_PKG_VERSION")),
        ),
        settings_check(loaded.as_ref()),
    ];
    let database: String = configured_url(io, context, "DATABASE_URL");
    let redis: String = configured_url(io, context, "REDIS_URL");
    let rabbitmq: String = configured_url(io, context, "RABBITMQ_URL");
    let smtp: SmtpInputs = SmtpInputs {
        host: text_attribute(context, "SMTP_HOST"),
        port: context
            .and_then(|context| context.attribute("SMTP_PORT"))
            .and_then(|value| value.as_i64())
            .unwrap_or(0),
        enabled: context
            .and_then(|context| context.attribute("EMAIL_ENABLED"))
            .is_none_or(|value| value != Value::Bool(false)),
        untouched: context
            .is_some_and(|context| is_untouched_default(io, context, "SMTP_HOST", &["SMTP_HOST"])),
    };
    let redis_skipped: Option<CheckOutcome> =
        untouched_url_skip(io, context, "redis", "REDIS_URL", &redis);
    let rabbitmq_skipped: Option<CheckOutcome> =
        untouched_url_skip(io, context, "rabbitmq", "RABBITMQ_URL", &rabbitmq);
    let s3_skipped: Option<CheckOutcome> = s3_skip(io, context);
    let s3: S3Inputs = S3Inputs {
        endpoint: text_attribute(context, "STORAGE_ENDPOINT"),
        access_key: text_attribute(context, "STORAGE_ACCESS_KEY"),
        secret_key: text_attribute(context, "STORAGE_SECRET_KEY"),
        secure: context
            .and_then(|context| context.attribute("STORAGE_SECURE"))
            .is_none_or(|value| python::is_truthy(&value)),
    };
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("a current-thread tokio runtime");
    let probes = runtime.block_on(async {
        (
            database_check(database, &io.cwd).await,
            match redis_skipped {
                Some(skipped) => skipped,
                None => redis_check(redis, timeout).await,
            },
            match rabbitmq_skipped {
                Some(skipped) => skipped,
                None => rabbitmq_check(rabbitmq, timeout).await,
            },
            smtp_check(smtp, timeout).await,
            match s3_skipped {
                Some(skipped) => skipped,
                None => s3_check(s3).await,
            },
        )
    });
    report.extend([probes.0, probes.1, probes.2, probes.3, probes.4]);
    report.push(config_checks(context));
    report
}

/// Run `doctor` and return its exit code: `1` when any check failed.
pub(super) fn run(args: &DoctorArgs, loader: Option<&SettingsLoader>, io: &mut CliIo<'_>) -> i32 {
    let report: Vec<CheckOutcome> = outcomes(loader, Duration::from_secs_f64(args.timeout), io);
    if args.json {
        let lines: Vec<Value> = report
            .iter()
            .map(|outcome| {
                let mut line: Map<String, Value> = Map::new();
                line.insert("name".to_owned(), Value::String(outcome.name.clone()));
                line.insert(
                    "status".to_owned(),
                    Value::String(outcome.status.to_owned()),
                );
                line.insert("detail".to_owned(), Value::String(outcome.detail.clone()));
                Value::Object(line)
            })
            .collect();
        io.echo(&python::dumps_indent(&Value::Array(lines), 2, true));
    } else {
        let width: usize = report
            .iter()
            .map(|outcome| outcome.name.len())
            .max()
            .unwrap_or(0);
        for outcome in &report {
            io.echo(&format!(
                "{:<4}  {:<width$}  {}",
                outcome.status.to_uppercase(),
                outcome.name,
                outcome.detail
            ));
        }
    }
    let failures: Vec<&str> = report
        .iter()
        .filter(|outcome| outcome.status == DOCTOR_FAIL)
        .map(|outcome| outcome.name.as_str())
        .collect();
    if failures.is_empty() {
        return 0;
    }
    io.echo_err(&format!(
        "{} check(s) failed: {}",
        failures.len(),
        failures.join(", ")
    ));
    1
}
