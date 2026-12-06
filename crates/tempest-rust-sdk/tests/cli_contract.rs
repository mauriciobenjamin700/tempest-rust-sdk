//! Contract tests: the `tempest` command line answers as the Python one.
//!
//! `tests/fixtures/cli.json` is recorded by `scripts/python_cli_fixtures.py`
//! through Typer's `CliRunner`, each case in a fresh working directory.
//! Here every case runs [`Tempest::run_with`] against a [`CliIo`] rooted at
//! a fresh directory with the recorded files and environment, and compares
//! `stdout`, `stderr`, the exit code and the files left behind. Where the
//! port differs on purpose (D11), the test pins the Rust answer instead.
#![cfg(all(feature = "cli", feature = "settings"))]

use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::{Map, Value, json};
use tempest_rust_sdk::cli::{
    CliIo, NO_SETTINGS_HINT, SecretSource, Tempest, env_block_for, generate_compose,
};

const FIXTURES: &str = include_str!("fixtures/cli.json");

static DIRECTORIES: AtomicUsize = AtomicUsize::new(0);

fn fixtures() -> Value {
    serde_json::from_str(FIXTURES).expect("fixture is valid JSON")
}

/// A fresh, empty working directory.
fn workdir(tag: &str) -> PathBuf {
    let directory: PathBuf = std::env::temp_dir().join(format!(
        "trs-cli-{tag}-{}-{}",
        std::process::id(),
        DIRECTORIES.fetch_add(1, Ordering::SeqCst)
    ));
    let _ = fs::remove_dir_all(&directory);
    fs::create_dir_all(&directory).expect("creates");
    directory
}

fn write_files(root: &Path, files: &Value) {
    for (name, text) in files.as_object().expect("files") {
        let path: PathBuf = root.join(name);
        fs::create_dir_all(path.parent().expect("parent")).expect("creates");
        fs::write(&path, text.as_str().expect("text")).expect("writes");
    }
}

/// The recorder's `snapshot`: per name, `null` or its text and octal mode.
fn snapshot(root: &Path, names: &[&str]) -> Value {
    let mut files: Map<String, Value> = Map::new();
    for name in names {
        let path: PathBuf = root.join(name);
        let entry: Value = if path.is_file() {
            let mode: u32 = fs::metadata(&path).expect("metadata").permissions().mode() & 0o7777;
            json!({"text": fs::read_to_string(&path).expect("reads"), "mode": format!("0o{mode:o}")})
        } else {
            Value::Null
        };
        files.insert((*name).to_owned(), entry);
    }
    Value::Object(files)
}

/// The recorder's fake randomness: `tok<n>_<length>` and a constant pair.
#[derive(Default)]
struct CountingSource(AtomicUsize);

impl SecretSource for CountingSource {
    fn token_urlsafe(&self, nbytes: usize) -> String {
        format!("tok{}_{nbytes}", self.0.fetch_add(1, Ordering::SeqCst) + 1)
    }

    fn vapid_keypair(&self) -> (String, String) {
        ("PUBLICKEY".to_owned(), "PRIVATEKEY".to_owned())
    }
}

struct Outcome {
    stdout: String,
    stderr: String,
    exit_code: i32,
}

fn arguments(args: &Value) -> Vec<String> {
    std::iter::once("tempest".to_owned())
        .chain(
            args.as_array()
                .expect("args")
                .iter()
                .map(|arg| arg.as_str().expect("arg").to_owned()),
        )
        .collect()
}

fn run(
    tempest: &Tempest,
    args: &[String],
    cwd: &Path,
    env: BTreeMap<String, String>,
    stdin: &str,
) -> Outcome {
    let mut input: &[u8] = stdin.as_bytes();
    let (mut stdout, mut stderr): (Vec<u8>, Vec<u8>) = (Vec::new(), Vec::new());
    let mut io: CliIo<'_> = CliIo {
        cwd: cwd.to_path_buf(),
        env,
        stdin: &mut input,
        stdin_interactive: false,
        stdout: &mut stdout,
        stderr: &mut stderr,
    };
    let exit_code: i32 = tempest.run_with(args, &mut io);
    Outcome {
        stdout: String::from_utf8(stdout).expect("utf-8"),
        stderr: String::from_utf8(stderr).expect("utf-8"),
        exit_code,
    }
}

fn last_line(text: &str) -> &str {
    text.lines()
        .rfind(|line| !line.trim().is_empty())
        .unwrap_or("")
}

const SECRETS_FILES: [&str; 6] = [
    ".env",
    ".env.bak",
    "conf/app.env",
    "conf/app.env.bak",
    "fresh.env",
    "fresh.env.bak",
];

/// The only `secrets` case whose answer differs: `init` on a file whose
/// `Y` is written `export Y=2` (D11).
fn is_export_case(case: &Value) -> bool {
    case["files_before"]
        .get("conf/app.env")
        .is_some_and(|text| text.as_str().is_some_and(|text| text.contains("export Y")))
}

fn run_secrets_case(case: &Value) -> (Outcome, Value) {
    let root: PathBuf = workdir("secrets");
    write_files(&root, &case["files_before"]);
    let tempest: Tempest = Tempest::new().secret_source(CountingSource::default());
    let outcome: Outcome = run(
        &tempest,
        &arguments(&case["args"]),
        &root,
        BTreeMap::new(),
        "",
    );
    let files: Value = snapshot(&root, &SECRETS_FILES);
    let _ = fs::remove_dir_all(&root);
    (outcome, files)
}

#[test]
fn secrets_answer_as_python() {
    let cases: Value = fixtures()["secrets"].clone();
    let mut compared: usize = 0;
    for case in cases.as_array().expect("cases") {
        if is_export_case(case) {
            continue;
        }
        let (outcome, files) = run_secrets_case(case);
        assert_eq!(
            outcome.stdout,
            case["stdout"].as_str().expect("stdout"),
            "{}",
            case["args"]
        );
        assert_eq!(
            outcome.stderr,
            case["stderr"].as_str().expect("stderr"),
            "{}",
            case["args"]
        );
        assert_eq!(
            i64::from(outcome.exit_code),
            case["exit_code"].as_i64().expect("code"),
            "{}",
            case["args"]
        );
        assert_eq!(files, case["files_after"], "{}", case["args"]);
        compared += 1;
    }
    assert_eq!(compared, 24);
}

#[test]
fn secrets_init_reads_an_exported_key_as_set() {
    let cases: Value = fixtures()["secrets"].clone();
    let case: &Value = cases
        .as_array()
        .expect("cases")
        .iter()
        .find(|case| is_export_case(case))
        .expect("the export case");
    assert_eq!(
        case["stdout"],
        "set Y (was missing)\nset Z (was missing)\nkept X (already set)\n"
    );
    assert_eq!(
        case["files_after"]["conf/app.env"]["text"],
        "  X=1\nexport Y=2\nY=tok1_48\nZ=tok2_48\n"
    );
    let (outcome, files) = run_secrets_case(case);
    assert_eq!(
        outcome.stdout,
        "set Z (was missing)\nkept X (already set)\nkept Y (already set)\n"
    );
    assert_eq!(outcome.exit_code, 0);
    assert_eq!(
        files["conf/app.env"]["text"],
        "  X=1\nexport Y=2\nZ=tok1_48\n"
    );
}

#[test]
fn secrets_reject_out_of_range_values_before_running() {
    let root: PathBuf = workdir("secrets-range");
    let tempest: Tempest = Tempest::new().secret_source(CountingSource::default());
    for args in [
        ["tempest", "secrets", "generate", "--count", "0"],
        ["tempest", "secrets", "generate", "--length", "15"],
    ] {
        let args: Vec<String> = args.iter().map(|arg| (*arg).to_owned()).collect();
        let outcome: Outcome = run(&tempest, &args, &root, BTreeMap::new(), "");
        assert_eq!(outcome.exit_code, 2);
        assert!(outcome.stdout.is_empty());
        assert!(
            outcome.stderr.starts_with("error: invalid value"),
            "{}",
            outcome.stderr
        );
    }
    let _ = fs::remove_dir_all(&root);
}

mod checks_project {
    use tempest_rust_sdk::settings::{
        CorsSettings, DatabaseSettings, JwtSettings, ServerSettings, Settings as DeriveSettings,
        TokenSettings,
    };

    /// The recorder's `CHECKS_SETTINGS`.
    #[derive(Debug, DeriveSettings)]
    pub struct Settings {
        #[settings(flatten)]
        token: TokenSettings,
        #[settings(flatten)]
        cors: CorsSettings,
        #[settings(flatten)]
        jwt: JwtSettings,
        #[settings(flatten)]
        database: DatabaseSettings,
        #[settings(flatten)]
        server: ServerSettings,
    }
}

fn project_root(tag: &str, dotenv: &Value) -> PathBuf {
    let root: PathBuf = workdir(tag);
    if let Some(text) = dotenv.as_str() {
        fs::write(root.join(".env"), text).expect("writes");
    }
    root
}

#[test]
fn check_config_answers_as_python() {
    let cases: Value = fixtures()["check_config"].clone();
    for case in cases.as_array().expect("cases") {
        let root: PathBuf = project_root("checks", &case["dotenv"]);
        let tempest: Tempest = if case["project"] == true {
            Tempest::new().settings::<checks_project::Settings>()
        } else {
            Tempest::new()
        };
        let outcome: Outcome = run(
            &tempest,
            &arguments(&case["args"]),
            &root,
            BTreeMap::new(),
            "",
        );
        let _ = fs::remove_dir_all(&root);
        let code: i64 = case["exit_code"].as_i64().expect("code");
        assert_eq!(i64::from(outcome.exit_code), code, "{}", case["args"]);
        let expected_stderr: &str = case["stderr"].as_str().expect("stderr");
        if code == 2 {
            assert!(outcome.stdout.is_empty());
            assert_eq!(last_line(&outcome.stderr), last_line(expected_stderr));
            continue;
        }
        assert_eq!(
            outcome.stdout,
            case["stdout"].as_str().expect("stdout"),
            "{}",
            case["args"]
        );
        if case["project"] == true {
            assert_eq!(outcome.stderr, expected_stderr, "{}", case["args"]);
        } else {
            assert_eq!(
                expected_stderr,
                "Could not auto-detect a settings object. Pass --settings module:attr.\n"
            );
            assert_eq!(outcome.stderr, format!("{NO_SETTINGS_HINT}\n"));
        }
    }
}

#[test]
fn compose_renders_as_python_but_the_healthcheck() {
    let python_health: &str = "      # python:3.13-slim has no curl; readiness is 503 until the DB answers.\n      test: [\"CMD\", \"python\", \"-c\", \"import urllib.request; urllib.request.urlopen('http://127.0.0.1:{port}/health/readiness', timeout=3)\"]\n";
    let rust_health: &str = "      # The runtime image ships curl; readiness is 503 until the DB answers.\n      test: [\"CMD\", \"curl\", \"-fsS\", \"http://127.0.0.1:{port}/health/readiness\"]\n";
    let python_comment: &str = "# (host/port/db must match the credentials above; asyncpg is\n# already a dependency). The prod profile's api service overrides\n";
    let rust_comment: &str = "# (host/port/db must match the credentials above; the postgres\n# feature is already enabled). The prod profile's api service overrides\n";
    let cases: Value = fixtures()["compose"].clone();
    for case in cases.as_array().expect("cases") {
        let name: &str = case["name"].as_str().expect("name");
        let extras: &str = case["extras"].as_str().expect("extras");
        let port: u16 = u16::try_from(case["port"].as_u64().expect("port")).expect("u16");
        let python_health: String = python_health.replace("{port}", &port.to_string());
        let python: &str = case["compose"].as_str().expect("compose");
        assert!(python.contains(&python_health), "{name} {extras:?}");
        let expected: String = python.replace(
            &python_health,
            &rust_health.replace("{port}", &port.to_string()),
        );
        assert_eq!(
            generate_compose(name, extras, port),
            expected,
            "{name} {extras:?}"
        );
        let block: &str = case["env_block"].as_str().expect("env_block");
        assert_eq!(
            env_block_for(extras),
            block.replace(python_comment, rust_comment),
            "{extras:?}"
        );
    }
}

#[cfg(all(feature = "sqlite", feature = "cache", feature = "queue"))]
mod doctor {
    use super::*;

    mod doctor_project {
        use tempest_rust_sdk::settings::{
            DatabaseSettings, EmailSettings, JwtSettings, ServerSettings,
            Settings as DeriveSettings,
        };

        /// The recorder's `DOCTOR_SETTINGS`.
        #[derive(Debug, DeriveSettings)]
        pub struct Settings {
            #[settings(flatten)]
            email: EmailSettings,
            #[settings(flatten)]
            jwt: JwtSettings,
            #[settings(flatten)]
            database: DatabaseSettings,
            #[settings(flatten)]
            server: ServerSettings,
        }
    }

    fn urls() -> [(&'static str, String); 2] {
        [
            (
                "<redis>",
                std::env::var("TEMPEST_TEST_REDIS_URL")
                    .expect("run with `make test`: TEMPEST_TEST_REDIS_URL"),
            ),
            (
                "<amqp>",
                std::env::var("TEMPEST_TEST_AMQP_URL")
                    .expect("run with `make test`: TEMPEST_TEST_AMQP_URL"),
            ),
        ]
    }

    fn unmask(text: &str) -> String {
        urls().iter().fold(text.to_owned(), |text, (marker, url)| {
            text.replace(marker, url)
        })
    }

    fn mask(text: &str) -> String {
        urls().iter().fold(text.to_owned(), |text, (marker, url)| {
            let masked: String = match url.split_once("://").and_then(|(scheme, rest)| {
                let (userinfo, host) = rest.split_once('@')?;
                let (user, _) = userinfo.split_once(':')?;
                Some(format!("{scheme}://{user}:***@{host}"))
            }) {
                Some(masked) => masked,
                None => url.clone(),
            };
            text.replace(url.as_str(), marker)
                .replace(&masked, &format!("{marker}masked"))
        })
    }

    /// The pydantic validation of `JWT_SECRET`'s length: Rust's loader
    /// fails the same field, with its own message.
    fn rust_report(case: &Value) -> (Vec<Value>, Outcome) {
        let root: PathBuf = project_root("doctor", &case["dotenv"]);
        let env: BTreeMap<String, String> = case["env"]
            .as_object()
            .expect("env")
            .iter()
            .map(|(name, value)| (name.clone(), unmask(value.as_str().expect("value"))))
            .collect();
        let tempest: Tempest = match &case["project"] {
            Value::Bool(true) => Tempest::new().settings::<doctor_project::Settings>(),
            Value::String(_) => {
                Tempest::new().settings_with(Box::new(|_: &CliIo<'_>| Err("boom".to_owned())))
            }
            _ => Tempest::new(),
        };
        let args: Vec<String> = ["tempest", "doctor", "--json", "--timeout", "2"]
            .iter()
            .map(|arg| (*arg).to_owned())
            .collect();
        let outcome: Outcome = run(&tempest, &args, &root, env, "");
        let _ = fs::remove_dir_all(&root);
        let report: Vec<Value> =
            serde_json::from_str::<Vec<Value>>(&outcome.stdout).expect("JSON report");
        (report, outcome)
    }

    #[test]
    fn doctor_answers_as_python() {
        let cases: Value = fixtures()["doctor"].clone();
        for case in cases.as_array().expect("cases") {
            let (report, outcome) = rust_report(case);
            let expected: Vec<&Value> = case["report"]
                .as_array()
                .expect("report")
                .iter()
                .filter(|line| line["name"] != "python")
                .collect();
            assert_eq!(report.len(), expected.len(), "{case}");
            for (line, python) in report.iter().zip(expected) {
                assert_eq!(line["name"], python["name"], "{case}");
                assert_eq!(line["status"], python["status"], "{} {case}", line["name"]);
                let detail: String = mask(line["detail"].as_str().expect("detail"));
                match line["name"].as_str().expect("name") {
                    "sdk" => assert_eq!(
                        detail,
                        format!("tempest-rust-sdk {}", env!("CARGO_PKG_VERSION"))
                    ),
                    "settings" if python["status"] == "skip" => {
                        assert!(
                            python["detail"]
                                .as_str()
                                .expect("detail")
                                .starts_with("no <root>/core/settings.py")
                        );
                        assert_eq!(detail, tempest_rust_sdk::cli::NO_SETTINGS_DETAIL);
                    }
                    _ if python["status"] == "fail" => {}
                    _ => assert_eq!(detail, python["detail"].as_str().expect("detail"), "{case}"),
                }
            }
            assert_eq!(
                i64::from(outcome.exit_code),
                case["exit_code"].as_i64().expect("code"),
                "{case}"
            );
            assert_eq!(
                last_line(&outcome.stderr),
                last_line(case["stderr"].as_str().expect("stderr")),
                "{case}"
            );
        }
    }

    #[test]
    fn doctor_drops_the_interpreter_line_and_names_the_crate() {
        let case: Value = fixtures()["doctor"][0].clone();
        assert_eq!(
            case["report"][0],
            json!({"name": "python", "status": "ok", "detail": "<python>"})
        );
        let (report, _) = rust_report(&case);
        assert_eq!(report[0]["name"], "sdk");
        assert!(report.iter().all(|line| line["name"] != "python"));
        assert_eq!(
            report[1],
            json!({"name": "settings", "status": "skip", "detail": tempest_rust_sdk::cli::NO_SETTINGS_DETAIL})
        );
    }
}

#[cfg(all(feature = "sqlite", feature = "auth", feature = "api"))]
mod user {
    use super::*;
    use chrono::{TimeZone, Utc};
    use fancy_regex::Regex;
    use sea_orm::{
        ActiveModelTrait, ColumnTrait, ConnectionTrait, DatabaseConnection, DbBackend, EntityTrait,
        QueryFilter, QueryOrder, Schema, Set,
    };
    use tempest_rust_sdk::cli::UserCommandOptions;
    use tempest_rust_sdk::db::{AsyncDatabaseManager, DatabaseOptions, user_refresh_token_model};
    use uuid::Uuid;

    mod project_user {
        use sea_orm::entity::prelude::*;

        #[tempest_rust_sdk::db::model(name = "UserModel", user)]
        #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
        #[sea_orm(table_name = "users")]
        pub struct Model {}

        #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
        pub enum Relation {}
    }

    type User = project_user::Entity;

    fn mask(text: &str) -> String {
        let uuid: Regex =
            Regex::new(r"[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}")
                .expect("regex");
        let timestamp: Regex =
            Regex::new(r"\d{4}-\d{2}-\d{2}[ T]\d{2}:\d{2}:\d{2}(\.\d+)?(\+00:00)?").expect("regex");
        let text: String = uuid.replace_all(text, "<uuid>").into_owned();
        timestamp.replace_all(&text, "<timestamp>").into_owned()
    }

    async fn connect(root: &Path) -> (AsyncDatabaseManager, DatabaseConnection) {
        let url: String = format!("sqlite+aiosqlite:///{}", root.join("app.db").display());
        let manager: AsyncDatabaseManager =
            AsyncDatabaseManager::new(&url, DatabaseOptions::default());
        manager.connect().await.expect("connects");
        let connection: DatabaseConnection = manager.connection().expect("connected");
        (manager, connection)
    }

    async fn create_tables(root: &Path) {
        let (manager, connection) = connect(root).await;
        let schema: Schema = Schema::new(DbBackend::Sqlite);
        for statement in [
            schema.create_table_from_entity(User::default()),
            schema.create_table_from_entity(user_refresh_token_model::Entity),
        ] {
            connection.execute(&statement).await.expect("creates");
        }
        let _ = manager.disconnect().await;
    }

    /// The recorder's `SEED_TOKENS`: three refresh tokens of `carl`, the
    /// third already revoked.
    async fn seed_tokens(root: &Path) {
        let (manager, connection) = connect(root).await;
        let carl = User::find()
            .filter(project_user::Column::Email.eq("carl@example.com"))
            .one(&connection)
            .await
            .expect("query");
        if let Some(carl) = carl {
            for n in 1..=3_u32 {
                let day = |year: i32| {
                    Utc.with_ymd_and_hms(year, 1, n, 0, 0, 0)
                        .single()
                        .expect("date")
                };
                user_refresh_token_model::ActiveModel {
                    id: Set(Uuid::from_u128(u128::from(n))),
                    user_id: Set(carl.id),
                    token_hash: Set(format!("hash-{n}")),
                    family_id: Set(Uuid::from_u128(0x1111_1111_1111_1111_1111_1111_1111_1111)),
                    expires_at: Set(day(2030)),
                    used_at: Set(None),
                    revoked_at: Set((n == 3).then(|| day(2026))),
                    amr: Set(None),
                    is_active: Set(true),
                    created_at: Set(day(2026)),
                    updated_at: Set(day(2026)),
                }
                .insert(&connection)
                .await
                .expect("seeds");
            }
        }
        let _ = manager.disconnect().await;
    }

    async fn table_rows(root: &Path) -> Value {
        let (manager, connection) = connect(root).await;
        let users: Vec<Value> = User::find()
            .order_by_asc(project_user::Column::Email)
            .all(&connection)
            .await
            .expect("users")
            .into_iter()
            .map(|user| {
                json!({
                    "email": user.email,
                    "is_admin": user.is_admin,
                    "is_active": user.is_active,
                    "bcrypt": user.hashed_password.starts_with("$2b$"),
                })
            })
            .collect();
        let tokens: Vec<Value> = user_refresh_token_model::Entity::find()
            .order_by_asc(user_refresh_token_model::Column::TokenHash)
            .all(&connection)
            .await
            .expect("tokens")
            .into_iter()
            .map(|token| json!({"token_hash": token.token_hash, "revoked": token.revoked_at.is_some()}))
            .collect();
        let _ = manager.disconnect().await;
        json!({"users": users, "tokens": tokens})
    }

    fn tempest() -> Tempest {
        Tempest::new().users::<User>(UserCommandOptions {
            refresh_tokens: true,
            bcrypt_rounds: Some(4),
            ..UserCommandOptions::default()
        })
    }

    #[test]
    fn user_scenario_answers_as_python() {
        let runtime: tokio::runtime::Runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        let root: PathBuf = workdir("user");
        fs::write(
            root.join(".env"),
            "DATABASE_URL=sqlite+aiosqlite:///./app.db\n",
        )
        .expect("writes");
        runtime.block_on(create_tables(&root));
        let steps: Value = fixtures()["user"].clone();
        let tempest: Tempest = tempest();
        for step in steps.as_array().expect("steps") {
            let args: Vec<String> = arguments(&step["args"]);
            let stdin: &str = step["stdin"].as_str().unwrap_or("");
            let outcome: Outcome = run(&tempest, &args, &root, BTreeMap::new(), stdin);
            let label: String = step["args"].to_string();
            let expected_stderr: &str = step["stderr"].as_str().expect("stderr");
            assert_eq!(
                i64::from(outcome.exit_code),
                step["exit_code"].as_i64().expect("code"),
                "{label}"
            );
            assert_eq!(
                mask(&outcome.stdout),
                step["stdout"].as_str().expect("stdout"),
                "{label}"
            );
            if expected_stderr.starts_with("error: could not insert user:") {
                assert!(
                    mask(&outcome.stderr).starts_with("error: could not insert user:"),
                    "{label}"
                );
            } else {
                assert_eq!(mask(&outcome.stderr), expected_stderr, "{label}");
            }
            if step["args"][1] == "create" && step["args"][3] == "carl@example.com" {
                runtime.block_on(seed_tokens(&root));
            }
            assert_eq!(runtime.block_on(table_rows(&root)), step["rows"], "{label}");
        }
        let _ = fs::remove_dir_all(&root);
    }

    fn strings(args: &[&str]) -> Vec<String> {
        std::iter::once("tempest")
            .chain(args.iter().copied())
            .map(str::to_owned)
            .collect()
    }

    #[test]
    fn user_needs_a_registered_entity_and_says_when_no_session_was_revoked() {
        let root: PathBuf = workdir("user-options");
        let global: Outcome = run(
            &Tempest::new(),
            &strings(&["user", "list"]),
            &root,
            BTreeMap::new(),
            "",
        );
        assert_eq!(global.exit_code, 2);
        assert_eq!(
            global.stderr,
            format!("{}\n", tempest_rust_sdk::cli::NO_USER_ENTITY)
        );
        let without_url: Outcome = run(
            &tempest(),
            &strings(&["user", "list"]),
            &root,
            BTreeMap::new(),
            "",
        );
        assert_eq!(without_url.exit_code, 2);
        assert_eq!(
            without_url.stderr,
            format!("{}\n", tempest_rust_sdk::cli::NO_DATABASE_URL)
        );
        fs::write(
            root.join(".env"),
            "DATABASE_URL=sqlite+aiosqlite:///./app.db\n",
        )
        .expect("writes");
        let runtime: tokio::runtime::Runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        runtime.block_on(create_tables(&root));
        let no_tokens: Tempest = Tempest::new().users::<User>(UserCommandOptions {
            bcrypt_rounds: Some(4),
            ..UserCommandOptions::default()
        });
        let created: Outcome = run(
            &no_tokens,
            &strings(&[
                "user",
                "create",
                "-e",
                "eve@example.com",
                "-p",
                "Sup3r-secret",
            ]),
            &root,
            BTreeMap::new(),
            "",
        );
        assert_eq!(created.exit_code, 0, "{}", created.stderr);
        let deactivated: Outcome = run(
            &no_tokens,
            &strings(&["user", "deactivate", "-e", "eve@example.com"]),
            &root,
            BTreeMap::new(),
            "",
        );
        assert_eq!(deactivated.exit_code, 0);
        assert!(
            deactivated
                .stdout
                .starts_with("Deactivated eve@example.com (id=")
        );
        assert_eq!(
            deactivated.stderr,
            format!("{}\n", tempest_rust_sdk::cli::NO_REFRESH_TOKENS_NOTE)
        );
        let _ = fs::remove_dir_all(&root);
    }
}
