//! Contract tests: `EmailSettings` and the integration exceptions behave
//! as the Python SDK.
//!
//! `tests/fixtures/email.json` (`settings`, `exceptions`) is recorded by
//! `scripts/python_email_fixtures.py`.

use serde_json::{Value, json};
use tempest_rust_sdk::{
    AppError, EmailDeliveryException, IntegrationDisabledException, MessageParams,
    default_message_catalog,
};

const FIXTURES: &str = include_str!("fixtures/email.json");

fn fixtures() -> Value {
    serde_json::from_str(FIXTURES).expect("valid JSON")
}

#[test]
fn integration_exceptions_answer_the_python_envelope() {
    let fixtures: Value = fixtures();
    let cases: [(&str, AppError); 5] = [
        (
            "disabled",
            IntegrationDisabledException::new("email").into(),
        ),
        (
            "disabled_storage",
            IntegrationDisabledException::new("storage").into(),
        ),
        (
            "disabled_message",
            IntegrationDisabledException {
                integration: "email".to_owned(),
                message: Some("Mail is off".to_owned()),
            }
            .into(),
        ),
        (
            "disabled_empty_message",
            IntegrationDisabledException {
                integration: "email".to_owned(),
                message: Some(String::new()),
            }
            .into(),
        ),
        ("delivery", EmailDeliveryException.into()),
    ];
    for (name, error) in cases {
        let expected: &Value = &fixtures["exceptions"]["responses"][name];
        assert_eq!(u64::from(error.status_code), expected["status"], "{name}");
        assert_eq!(
            error.envelope(),
            expected["body"].as_str().expect("body"),
            "{name}"
        );
    }
    let catalog = default_message_catalog();
    let params: MessageParams =
        MessageParams::from([("integration".to_owned(), "email".to_owned())]);
    assert_eq!(
        catalog.resolve("INTEGRATION_DISABLED", "pt-BR", Some(&params)),
        fixtures["exceptions"]["pt_br"]["INTEGRATION_DISABLED"]
            .as_str()
            .map(str::to_owned)
    );
    assert_eq!(
        catalog.resolve("EMAIL_UNAVAILABLE", "pt-BR", None),
        fixtures["exceptions"]["pt_br"]["EMAIL_UNAVAILABLE"]
            .as_str()
            .map(str::to_owned)
    );
}

#[cfg(feature = "settings")]
mod settings {
    use indexmap::IndexMap;
    use serde_json::{Value, json};
    use tempest_rust_sdk::settings::{
        BaseAppSettings, EmailSettings, SettingsError, SettingsSources,
    };

    fn sources(env: &Value) -> SettingsSources {
        let env: IndexMap<String, String> = env
            .as_object()
            .expect("env")
            .iter()
            .map(|(key, value)| (key.clone(), value.as_str().expect("string").to_owned()))
            .collect();
        SettingsSources::new().with_envs(env).without_env_file()
    }

    #[test]
    fn email_settings_match_python() {
        let fixtures: Value = super::fixtures();
        for case in fixtures["settings"].as_array().expect("settings") {
            match EmailSettings::load_from(sources(&case["env"])) {
                Ok(settings) => {
                    assert_eq!(Value::Object(settings.model_dump()), case["ok"], "{case}");
                    let mut violations: Vec<String> = settings.production_violations();
                    violations.sort();
                    assert_eq!(json!(violations), case["violations"], "{case}");
                    assert_eq!(
                        json!(settings.disabled_integrations()),
                        case["disabled"],
                        "{case}"
                    );
                    #[cfg(feature = "email")]
                    {
                        let mailer = settings.email_utils();
                        let kwargs: &Value = &case["email_kwargs"];
                        assert_eq!(json!(mailer.host), kwargs["host"]);
                        assert_eq!(json!(mailer.port), kwargs["port"]);
                        assert_eq!(json!(mailer.from_addr), kwargs["from_addr"]);
                        assert_eq!(json!(mailer.use_tls()), kwargs["use_tls"]);
                        assert_eq!(json!(mailer.use_starttls()), kwargs["use_starttls"]);
                        assert_eq!(json!(mailer.require_tls()), kwargs["require_tls"]);
                        assert_eq!(
                            mailer.enabled(),
                            kwargs.get("enabled").is_none_or(|value| value == true)
                        );
                    }
                }
                Err(SettingsError::Validation { errors, .. }) => {
                    assert_eq!(json!(errors), case["errors"], "{case}");
                }
                Err(other) => panic!("{other} for {case}"),
            }
        }
    }
}

#[test]
fn the_fixture_covers_every_branch() {
    let fixtures: Value = fixtures();
    let violations: Vec<Value> = fixtures["settings"]
        .as_array()
        .expect("settings")
        .iter()
        .flat_map(|case| case["violations"].as_array().cloned().unwrap_or_default())
        .collect();
    for prefix in [
        "SMTP_HOST: a development",
        "SMTP_PORT: loopback",
        "SMTP_HOST: still",
        "SMTP_FROM_ADDR",
        "SMTP_USE_SSL: both",
        "SMTP_USE_SSL: implicit",
        "SMTP_USE_TLS: STARTTLS",
    ] {
        assert!(
            violations
                .iter()
                .any(|entry| entry.as_str().unwrap_or_default().starts_with(prefix)),
            "{prefix}"
        );
    }
    assert_eq!(
        json!(
            fixtures["exceptions"]["responses"]
                .as_object()
                .map(serde_json::Map::len)
        ),
        json!(5)
    );
}
