//! Contract tests: the infrastructure fragments build, refuse and map as
//! the Python mixins.
//!
//! `tests/fixtures/settings_infra.json` is recorded by
//! `scripts/python_settings_infra_fixtures.py`. The structs below mirror its
//! classes, fragments declared in the order Python collects the fields (the
//! reverse of the base list), which is also the order the `mode="after"`
//! validators run in.
#![cfg(feature = "settings")]

use std::path::PathBuf;

use indexmap::IndexMap;
use serde_json::{Value, json};
use tempest_rust_sdk::settings::{
    BaseAppSettings, EnvironmentSettings, JwtSettings, KafkaSettings, RabbitMqSettings,
    RedisSettings, SecretStr, SessionSettings, Settings, SettingsError, SettingsSources,
    TaskIqSettings, TokenSettings, UploadSettings, WebSocketSettings,
};

const FIXTURES: &str = include_str!("fixtures/settings_infra.json");

#[derive(Debug, Settings)]
struct InfraSettings {
    #[settings(flatten)]
    redis: RedisSettings,
    #[settings(flatten)]
    rabbitmq: RabbitMqSettings,
    #[settings(flatten)]
    jwt: JwtSettings,
    #[settings(flatten)]
    upload: UploadSettings,
    #[settings(flatten)]
    token: TokenSettings,
    #[settings(flatten)]
    kafka: KafkaSettings,
    #[settings(flatten)]
    taskiq: TaskIqSettings,
    #[settings(flatten)]
    session: SessionSettings,
    #[settings(flatten)]
    websocket: WebSocketSettings,
    #[settings(flatten)]
    environment: EnvironmentSettings,
}

#[derive(Debug, Settings)]
struct GuardFirstSettings {
    #[settings(flatten)]
    environment: EnvironmentSettings,
    #[settings(flatten)]
    kafka: KafkaSettings,
}

#[derive(Debug, Settings)]
#[settings(model_validator = Self::refuse_reserved_client_id)]
struct OwnValidatorSettings {
    #[settings(flatten)]
    kafka: KafkaSettings,
    #[settings(flatten)]
    environment: EnvironmentSettings,
}

impl OwnValidatorSettings {
    fn refuse_reserved_client_id(&self) -> Result<(), String> {
        if self.kafka.kafka_client_id.as_deref() == Some("reserved") {
            return Err("KAFKA_CLIENT_ID: reserved".to_owned());
        }
        Ok(())
    }
}

/// A `.env` file of its own for one case, removed when dropped.
struct EnvFile(PathBuf);

impl EnvFile {
    fn new(label: &str, text: &str) -> Self {
        let path: PathBuf = std::env::temp_dir().join(format!(
            "tempest-settings-infra-{}-{label}.env",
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

fn fixtures() -> Value {
    serde_json::from_str(FIXTURES).expect("valid JSON")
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
fn every_build_matches_pydantic_settings() {
    let fixtures: Value = fixtures();
    let cases: &Vec<Value> = fixtures["cases"].as_array().expect("cases");
    let mut failures: Vec<String> = Vec::new();
    for (index, case) in cases.iter().enumerate() {
        let (sources, _file) = sources_of(case, &format!("case-{index}"));
        let actual: Value = match case["settings"].as_str().expect("settings") {
            "InfraSettings" => outcome::<InfraSettings>(sources),
            "GuardFirstSettings" => outcome::<GuardFirstSettings>(sources),
            "OwnValidatorSettings" => outcome::<OwnValidatorSettings>(sources),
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
        let keys = |value: &Value| -> Vec<String> {
            value["ok"]
                .as_object()
                .map(|dump| dump.keys().cloned().collect())
                .unwrap_or_default()
        };
        if actual != expected || keys(&actual) != keys(&expected) {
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
    for case in fixtures()["violations"].as_array().expect("violations") {
        let sources: SettingsSources = SettingsSources::new().with_envs(env_map(&case["env"]));
        let mut actual: Vec<String> = InfraSettings::load_from(sources)
            .expect("builds")
            .production_violations();
        actual.sort();
        let expected: Vec<String> =
            serde_json::from_value(case["expected"].clone()).expect("strings");
        assert_eq!(actual, expected, "env {}", case["env"]);
    }
}

#[test]
fn session_cookie_kwargs_match_python() {
    for case in fixtures()["kwargs"].as_array().expect("kwargs") {
        let sources: SettingsSources = SettingsSources::new().with_envs(env_map(&case["env"]));
        let settings: InfraSettings = InfraSettings::load_from(sources).expect("builds");
        assert_eq!(
            serde_json::to_value(settings.session.session_cookie_kwargs()).expect("serializes"),
            case["session_cookie_kwargs"],
            "env {}",
            case["env"]
        );
        assert_eq!(
            serde_json::to_value(settings.session.session_cookie_delete_kwargs())
                .expect("serializes"),
            case["session_cookie_delete_kwargs"],
            "env {}",
            case["env"]
        );
    }
}

#[cfg(feature = "auth")]
#[test]
fn jwt_options_match_python_jwt_kwargs() {
    for case in fixtures()["kwargs"].as_array().expect("kwargs") {
        let sources: SettingsSources = SettingsSources::new().with_envs(env_map(&case["env"]));
        let settings: InfraSettings = InfraSettings::load_from(sources).expect("builds");
        let options: tempest_rust_sdk::auth::JwtOptions =
            settings.jwt.jwt_options().expect("HMAC algorithm");
        let actual: Value = json!({
            "secret": settings.jwt.jwt_secret.get_secret_value(),
            "algorithm": options.algorithm.name(),
            "default_ttl": options.default_ttl.num_seconds(),
            "issuer": options.issuer,
        });
        assert_eq!(actual, case["jwt_kwargs"], "env {}", case["env"]);
    }
}

/// Python accepts any `JWT_ALGORITHM` string and `PyJWT` signs with it; the
/// Rust `JwtUtils` signs only with HMAC (D11), so the mapping refuses
/// `RS256` instead of building a `JwtUtils` that cannot sign.
#[cfg(feature = "auth")]
#[test]
fn jwt_options_refuse_an_algorithm_jwt_utils_cannot_sign_with() {
    let settings: JwtSettings =
        JwtSettings::load_from(SettingsSources::new().with_env("JWT_ALGORITHM", "RS256"))
            .expect("Python accepts any string");
    assert_eq!(
        settings.jwt_options(),
        Err(tempest_rust_sdk::auth::UnsupportedAlgorithmError(
            "RS256".to_owned()
        ))
    );
}

#[cfg(feature = "api")]
#[test]
fn session_cookie_kwargs_write_and_clear_the_cookie() {
    use axum::http::HeaderMap;
    use tempest_rust_sdk::api::{ClearCookieOptions, SetCookieOptions, clear_cookie, set_cookie};

    let settings: SessionSettings = SessionSettings::load_from(SettingsSources::new().with_envs([
        ("SESSION_COOKIE_SAMESITE", "strict"),
        ("SESSION_COOKIE_DOMAIN", ".example.com"),
        ("SESSION_TTL_SECONDS", "3600"),
    ]))
    .expect("builds");
    let mut headers: HeaderMap = HeaderMap::new();
    let kwargs = settings.session_cookie_kwargs();
    set_cookie(
        &mut headers,
        &kwargs.key,
        "sid-1",
        &SetCookieOptions::from(&kwargs),
    )
    .expect("writes");
    let delete = settings.session_cookie_delete_kwargs();
    clear_cookie(
        &mut headers,
        &delete.key,
        &ClearCookieOptions::from(&delete),
    )
    .expect("clears");
    let written: Vec<&str> = headers
        .get_all("set-cookie")
        .iter()
        .map(|value| value.to_str().expect("ASCII"))
        .collect();
    assert_eq!(
        written[0],
        "tempest_session=sid-1; Domain=.example.com; HttpOnly; Max-Age=3600; Path=/; \
         SameSite=strict; Secure"
    );
    assert!(
        written[1].starts_with("tempest_session=\"\"; Domain=.example.com; expires=")
            && written[1].ends_with("GMT; HttpOnly; Max-Age=0; Path=/; SameSite=strict; Secure"),
        "{}",
        written[1]
    );
}

#[test]
fn secrets_stay_out_of_debug_and_the_dump() {
    let settings: KafkaSettings = KafkaSettings::load_from(SettingsSources::new().with_envs([
        ("KAFKA_SECURITY_PROTOCOL", "SASL_SSL"),
        ("KAFKA_SASL_USERNAME", "svc"),
        ("KAFKA_SASL_PASSWORD", " hunter2 "),
    ]))
    .expect("builds");
    assert_eq!(settings.kafka_sasl_password.get_secret_value(), "hunter2");
    assert_eq!(settings.kafka_ssl_key_password, SecretStr::default());
    let debug: String = format!("{settings:?}");
    assert!(!debug.contains("hunter2"), "{debug}");
    assert!(debug.contains("SecretStr('**********')"), "{debug}");
    assert_eq!(settings.model_dump()["KAFKA_SASL_PASSWORD"], "**********");
}
