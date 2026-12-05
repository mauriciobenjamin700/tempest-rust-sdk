//! Contract tests: `#[derive(Settings)]` reads the environment as
//! `pydantic-settings` builds the Python `BaseAppSettings`.
//!
//! `tests/fixtures/settings.json` is recorded by
//! `scripts/python_settings_fixtures.py`: `.env` files as `python-dotenv`
//! reads them, settings classes built from a process environment, a `.env`
//! and constructor values, and `production_violations()`. The structs below
//! mirror those classes, fragments declared in the order Python collects
//! the fields (the reverse of the base list).
#![cfg(feature = "settings")]

use std::path::PathBuf;

use indexmap::IndexMap;
use serde_json::{Map, Value, json};
use tempest_rust_sdk::settings::{
    BaseAppSettings, CorsSettings, DatabaseSettings, DeprecatedEnv, DeprecatedEnvConverter,
    EnvironmentSettings, LogSettings, ServerSettings, Settings, SettingsError, SettingsSources,
    dotenv_values,
};

const FIXTURES: &str = include_str!("fixtures/settings.json");

#[derive(Debug, Settings)]
struct FullSettings {
    #[settings(flatten)]
    log: LogSettings,
    #[settings(flatten)]
    cors: CorsSettings,
    #[settings(flatten)]
    database: DatabaseSettings,
    #[settings(flatten)]
    server: ServerSettings,
    #[settings(flatten)]
    environment: EnvironmentSettings,
}

fn port_from_hostport(env: &DeprecatedEnv<'_>) -> Option<String> {
    let raw: &str = env.get("LEGACY_HOSTPORT")?;
    Some(raw.rsplit(':').next().unwrap_or(raw).to_owned())
}

#[derive(Debug, Settings)]
#[settings(
    deprecated_env_aliases = &[
        ("DB_URL", "DATABASE_URL"),
        ("SQL_URL", "DATABASE_URL"),
        ("ORIGINS", "CORS_ORIGINS"),
    ],
    deprecated_env_converters = &[DeprecatedEnvConverter {
        canonical: "SERVER_PORT",
        name: "port_from_hostport",
        convert: port_from_hostport,
    }],
)]
struct AliasSettings {
    #[settings(flatten)]
    cors: CorsSettings,
    #[settings(flatten)]
    database: DatabaseSettings,
    #[settings(flatten)]
    server: ServerSettings,
}

#[derive(Debug, Settings)]
#[settings(production_violations = Self::empty_api_key)]
struct AppSettings {
    #[settings(flatten)]
    database: DatabaseSettings,
    #[settings(flatten)]
    environment: EnvironmentSettings,
    app_name: String,
    #[settings(default)]
    api_key: String,
    #[settings(default)]
    features: Map<String, Value>,
    tags: Option<Vec<String>>,
    #[settings(default = 1, ge = 1, le = 64)]
    workers: i64,
}

impl AppSettings {
    fn empty_api_key(&self, mut violations: Vec<String>) -> Vec<String> {
        if self.api_key.is_empty() {
            violations.push("API_KEY: empty".to_owned());
        }
        violations
    }
}

/// A `.env` file of its own for one case, removed when dropped.
struct EnvFile(PathBuf);

impl EnvFile {
    fn new(label: &str, text: &str) -> Self {
        let path: PathBuf = std::env::temp_dir().join(format!(
            "tempest-settings-{}-{label}.env",
            std::process::id()
        ));
        std::fs::write(&path, text).expect("writes the .env");
        Self(path)
    }
}

impl Drop for EnvFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

fn env_map(value: &Value) -> IndexMap<String, String> {
    value
        .as_object()
        .expect("env object")
        .iter()
        .map(|(key, value)| (key.clone(), value.as_str().expect("string").to_owned()))
        .collect()
}

/// Python's `str(ValidationError)` without the documentation link lines.
fn without_links(text: &str) -> String {
    text.lines()
        .filter(|line| !line.starts_with("    For further information visit"))
        .collect::<Vec<&str>>()
        .join("\n")
}

fn outcome<T: BaseAppSettings>(sources: SettingsSources) -> Value {
    let (result, warnings) = T::load_with_warnings(sources);
    match result {
        Ok(settings) => json!({"ok": settings.model_dump(), "warnings": warnings}),
        Err(error) => match &error {
            SettingsError::Validation { errors, .. } => {
                json!({"errors": errors, "str": error.to_string(), "warnings": warnings})
            }
            SettingsError::Source(message) => {
                json!({"settings_error": message, "warnings": warnings})
            }
        },
    }
}

fn sources_of(case: &Value, label: &str) -> (SettingsSources, Option<EnvFile>) {
    let mut sources: SettingsSources = SettingsSources::new().with_envs(env_map(&case["env"]));
    for (key, value) in case["init"].as_object().expect("init") {
        sources = sources.with_value(key.clone(), value.clone());
    }
    let file: Option<EnvFile> = case["dotenv"]
        .as_str()
        .map(|text| EnvFile::new(label, text));
    if let Some(file) = &file {
        sources = sources.with_env_file(&file.0);
    }
    (sources, file)
}

#[test]
fn dotenv_files_read_as_python_dotenv() {
    let fixtures: Value = serde_json::from_str(FIXTURES).expect("valid JSON");
    let mut failures: Vec<String> = Vec::new();
    for (index, case) in fixtures["dotenv"]
        .as_array()
        .expect("dotenv")
        .iter()
        .enumerate()
    {
        let text: &str = case["text"].as_str().expect("text");
        let file: EnvFile = EnvFile::new(&format!("dotenv-{index}"), text);
        let parsed: IndexMap<String, Option<String>> =
            dotenv_values(&file.0, &env_map(&case["env"])).expect("reads");
        let actual: Value = Value::Object(
            parsed
                .into_iter()
                .map(|(key, value)| (key, value.map_or(Value::Null, Value::from)))
                .collect(),
        );
        let expected: &Value = &case["expected"];
        let same_order: bool = actual.as_object().map(|map| map.keys().collect::<Vec<_>>())
            == expected
                .as_object()
                .map(|map| map.keys().collect::<Vec<_>>());
        if &actual != expected || !same_order {
            failures.push(format!(
                "{text:?}\n  python: {expected}\n  rust:   {actual}"
            ));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn every_build_matches_pydantic_settings() {
    let fixtures: Value = serde_json::from_str(FIXTURES).expect("valid JSON");
    let cases: &Vec<Value> = fixtures["cases"].as_array().expect("cases");
    let mut failures: Vec<String> = Vec::new();
    for (index, case) in cases.iter().enumerate() {
        let (sources, _file) = sources_of(case, &format!("case-{index}"));
        let actual: Value = match case["settings"].as_str().expect("settings") {
            "FullSettings" => outcome::<FullSettings>(sources),
            "AliasSettings" => outcome::<AliasSettings>(sources),
            "AppSettings" => outcome::<AppSettings>(sources),
            other => panic!("no Rust settings for {other}"),
        };
        let mut expected: Value = json!({"warnings": case["warnings"]});
        for key in ["ok", "errors", "settings_error"] {
            if let Some(value) = case.get(key) {
                expected[key] = value.clone();
            }
        }
        if let Some(text) = case["str"].as_str() {
            expected["str"] = Value::from(without_links(text));
        }
        let ordered = |value: &Value| -> Vec<String> {
            value["errors"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|item| item["input"].as_object())
                .map(|input| input.keys().cloned().collect::<Vec<String>>().join(","))
                .collect()
        };
        if actual != expected || ordered(&actual) != ordered(&expected) {
            failures.push(format!(
                "case {index} {} env={} dotenv={:?} init={}\n  python: {expected}\n  rust:   {actual}",
                case["settings"], case["env"], case["dotenv"], case["init"]
            ));
        }
    }
    assert!(
        failures.is_empty(),
        "{} of {} cases differ:\n{}",
        failures.len(),
        cases.len(),
        failures.join("\n")
    );
}

#[test]
fn production_violations_match_python() {
    let fixtures: Value = serde_json::from_str(FIXTURES).expect("valid JSON");
    for case in fixtures["violations"].as_array().expect("violations") {
        let sources: SettingsSources = SettingsSources::new().with_envs(env_map(&case["env"]));
        let mut actual: Vec<String> = match case["settings"].as_str().expect("settings") {
            "FullSettings" => FullSettings::load_from(sources)
                .expect("builds")
                .production_violations(),
            "AppSettings" => AppSettings::load_from(sources)
                .expect("builds")
                .production_violations(),
            other => panic!("no Rust settings for {other}"),
        };
        actual.sort();
        let expected: Vec<String> =
            serde_json::from_value(case["expected"].clone()).expect("strings");
        assert_eq!(actual, expected, "env {}", case["env"]);
    }
}

/// Python's `re` accepts look-around, so it judges `(?=https)https://.*`
/// as accepting arbitrary origins and refuses the production build. This
/// was a D11 deviation while the check used the `regex` crate, which does
/// not compile look-around: the build passed, and `CorsLayer`, on
/// `fancy-regex`, then echoed any origin with credentials. The check now
/// uses the layer's engine and refuses as Python does.
#[test]
fn a_look_around_regex_that_accepts_any_origin_is_refused() {
    let sources: SettingsSources = SettingsSources::new().with_envs([
        ("ENV", "production"),
        ("DATABASE_URL", "postgresql://db"),
        ("CORS_ORIGINS", "[\"https://a.com\"]"),
        ("CORS_ALLOW_CREDENTIALS", "true"),
        ("CORS_ORIGIN_REGEX", "(?=https)https://.*"),
    ]);
    let error: SettingsError = FullSettings::load_from(sources).expect_err("refused");
    assert!(
        error.to_string().contains(
            "CORS_ALLOW_CREDENTIALS: true with a CORS_ORIGIN_REGEX that accepts arbitrary origins"
        ),
        "{error}"
    );
}

/// D11: Python's `json.loads` reads `NaN` (dumped as `null`); `serde_json`
/// follows RFC 8259 and refuses it, so the field reports the
/// `pydantic-settings` parse error.
#[test]
fn deviation_json_nan_is_a_parse_error() {
    let sources: SettingsSources = SettingsSources::new().with_envs([
        ("ENV", "development"),
        ("APP_NAME", "x"),
        ("FEATURES", "{\"a\": NaN}"),
    ]);
    let error: SettingsError = AppSettings::load_from(sources).expect_err("refused");
    assert_eq!(
        error,
        SettingsError::Source(
            "error parsing value for field \"FEATURES\" from source \"EnvSettingsSource\""
                .to_owned()
        )
    );
}

/// D11: a `.env` that is not UTF-8 raises `UnicodeDecodeError` in Python,
/// outside `SettingsError`. Here it is a [`SettingsError::Source`] naming
/// the file.
#[test]
fn deviation_non_utf8_env_file_is_a_source_error() {
    let path: PathBuf = std::env::temp_dir().join(format!(
        "tempest-settings-{}-invalid-utf8.env",
        std::process::id()
    ));
    std::fs::write(&path, b"ENV=development\nX=\xff\n").expect("writes");
    let outcome: Result<FullSettings, SettingsError> =
        FullSettings::load_from(SettingsSources::new().with_env_file(&path));
    let _ = std::fs::remove_file(&path);
    let Err(SettingsError::Source(message)) = outcome else {
        panic!("expected a source error, got {outcome:?}");
    };
    assert!(message.starts_with("error reading "), "{message}");
}

#[test]
fn converter_warnings_name_the_variables_it_read() {
    let sources: SettingsSources = SettingsSources::new()
        .with_env("LEGACY_HOSTPORT", "host:9100")
        .with_env("UNRELATED", "x");
    let (result, warnings) = AliasSettings::load_with_warnings(sources);
    let settings: AliasSettings = result.expect("builds");
    assert_eq!(settings.server.server_port, 9100);
    assert_eq!(
        warnings,
        vec![
            "Deprecated environment variable(s) 'LEGACY_HOSTPORT' converted to 'SERVER_PORT'; \
             migrate to 'SERVER_PORT'."
                .to_owned()
        ]
    );
}

#[cfg(feature = "db")]
#[test]
fn database_options_map_the_pool_settings() {
    let sources: SettingsSources = SettingsSources::new().with_envs([
        ("DATABASE_POOL_SIZE", "3"),
        ("DATABASE_MAX_OVERFLOW", "0"),
        ("DATABASE_SQLITE_BUSY_TIMEOUT", "2.5"),
    ]);
    let settings: DatabaseSettings = DatabaseSettings::load_from(sources).expect("builds");
    let options: tempest_rust_sdk::db::DatabaseOptions = settings.database_options();
    assert_eq!(options.pool_size, 3);
    assert_eq!(options.max_overflow, 0);
    assert_eq!(options.pool_recycle, 3600);
    assert!((options.sqlite_busy_timeout - 2.5).abs() < f64::EPSILON);
}
