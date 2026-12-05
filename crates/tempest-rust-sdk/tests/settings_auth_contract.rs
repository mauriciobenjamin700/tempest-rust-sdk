//! Contract tests: `AuthSettings` and `OAuthSettings` build as the Python
//! mixins do.
//!
//! `tests/fixtures/settings_auth.json` is recorded by
//! `scripts/python_settings_auth_fixtures.py`: builds from a process
//! environment and constructor values, `production_violations()`, the
//! judgment of e-mailed link templates, and the derived OAuth callbacks.
//! `EmailStandIn` stands for the `EMAIL_ENABLED` switch of `EmailSettings`.
#![cfg(feature = "settings")]

use indexmap::IndexMap;
use serde_json::{Value, json};
use tempest_rust_sdk::settings::{
    AuthLocale, AuthSettings, BaseAppSettings, EnvironmentSettings, OAuthRedirectOptions,
    OAuthSettings, Settings, SettingsError, SettingsSources,
};

const FIXTURES: &str = include_str!("fixtures/settings_auth.json");

const UNREACHABLE: &str = "e-mailed link points at a local or reserved host";

#[derive(Debug, Settings)]
#[settings(disabled_integrations = Self::email_off)]
struct EmailStandIn {
    #[settings(default = true)]
    email_enabled: bool,
}

impl EmailStandIn {
    fn email_off(&self, mut disabled: Vec<String>) -> Vec<String> {
        if !self.email_enabled {
            disabled.push("email".to_owned());
        }
        disabled
    }
}

#[derive(Debug, Settings)]
struct AuthApp {
    #[settings(flatten)]
    oauth: OAuthSettings,
    #[settings(flatten)]
    auth: AuthSettings,
    #[settings(flatten)]
    environment: EnvironmentSettings,
}

#[derive(Debug, Settings)]
struct MailedAuthApp {
    #[settings(flatten)]
    email: EmailStandIn,
    #[settings(flatten)]
    auth: AuthSettings,
    #[settings(flatten)]
    environment: EnvironmentSettings,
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

fn sources_of(case: &Value) -> SettingsSources {
    let mut sources: SettingsSources = SettingsSources::new().with_envs(env_map(&case["env"]));
    if let Some(init) = case["init"].as_object() {
        for (key, value) in init {
            sources = sources.with_value(key.clone(), value.clone());
        }
    }
    sources
}

/// Python's `str(ValidationError)` without the documentation link lines.
fn without_links(text: &str) -> String {
    text.lines()
        .filter(|line| !line.starts_with("    For further information visit"))
        .collect::<Vec<&str>>()
        .join("\n")
}

fn outcome<T: BaseAppSettings>(sources: SettingsSources) -> Value {
    match T::load_from(sources) {
        Ok(settings) => json!({"ok": settings.model_dump()}),
        Err(error) => match &error {
            SettingsError::Validation { errors, .. } => {
                json!({"errors": errors, "str": error.to_string()})
            }
            SettingsError::Source(message) => json!({"settings_error": message}),
        },
    }
}

fn build(case: &Value) -> Value {
    let sources: SettingsSources = sources_of(case);
    match case["settings"].as_str().expect("settings") {
        "AuthSettings" => outcome::<AuthSettings>(sources),
        "OAuthSettings" => outcome::<OAuthSettings>(sources),
        "AuthApp" => outcome::<AuthApp>(sources),
        "MailedAuthApp" => outcome::<MailedAuthApp>(sources),
        other => panic!("no Rust settings for {other}"),
    }
}

fn expected_of(case: &Value) -> Value {
    let mut expected: Value = json!({});
    for key in ["ok", "errors", "settings_error"] {
        if let Some(value) = case.get(key) {
            expected[key] = value.clone();
        }
    }
    if let Some(text) = case["str"].as_str() {
        expected["str"] = Value::from(without_links(text));
    }
    expected
}

/// Whether Python aborted the production guard with a `urlsplit`
/// `ValueError`: a root `value_error` that is not the guard's list.
fn is_urlsplit_abort(case: &Value) -> bool {
    case["errors"].as_array().is_some_and(|errors| {
        errors.iter().any(|item| {
            item["loc"] == json!([])
                && !item["ctx"]["error"]
                    .as_str()
                    .unwrap_or_default()
                    .starts_with("ENV=production")
        })
    })
}

#[test]
fn every_build_matches_pydantic_settings() {
    let fixtures: Value = fixtures();
    let cases: &Vec<Value> = fixtures["cases"].as_array().expect("cases");
    let mut failures: Vec<String> = Vec::new();
    let mut compared: usize = 0;
    for (index, case) in cases.iter().enumerate() {
        if is_urlsplit_abort(case) {
            continue;
        }
        compared += 1;
        let actual: Value = build(case);
        let expected: Value = expected_of(case);
        if actual != expected {
            failures.push(format!(
                "case {index} {} env={} init={}\n  python: {expected}\n  rust:   {actual}",
                case["settings"], case["env"], case["init"]
            ));
        }
    }
    assert_eq!(
        compared + 1,
        cases.len(),
        "one urlsplit abort, pinned below"
    );
    assert!(
        failures.is_empty(),
        "{} of {} cases differ:\n{}",
        failures.len(),
        cases.len(),
        failures.join("\n")
    );
}

/// D11: a link template `urlsplit` cannot parse raises `ValueError` inside
/// Python's production guard, and the build fails with that message alone
/// (`Value error, Invalid IPv6 URL`), hiding every other violation. A Rust
/// hook cannot raise, so the template is refused as an unreachable host in
/// the guard's list.
#[test]
fn deviation_unparsable_link_is_an_unreachable_host() {
    let fixtures: Value = fixtures();
    let case: &Value = fixtures["cases"]
        .as_array()
        .expect("cases")
        .iter()
        .find(|case| is_urlsplit_abort(case))
        .expect("the urlsplit case");
    assert_eq!(case["errors"][0]["msg"], "Value error, Invalid IPv6 URL");
    let error: SettingsError = AuthApp::load_from(sources_of(case)).expect_err("refused");
    assert_eq!(
        error.to_string(),
        format!(
            "1 validation error for AuthApp\n  Value error, ENV=production refuses development \
             values:\n- AUTH_PASSWORD_RESET_URL_TEMPLATE: {UNREACHABLE} [type=value_error]"
        )
    );
}

#[test]
fn production_violations_match_python() {
    for case in fixtures()["violations"].as_array().expect("violations") {
        let sources: SettingsSources = sources_of(case);
        let mut actual: Vec<String> = match case["settings"].as_str().expect("settings") {
            "AuthSettings" => AuthSettings::load_from(sources)
                .expect("builds")
                .production_violations(),
            "AuthApp" => AuthApp::load_from(sources)
                .expect("builds")
                .production_violations(),
            "MailedAuthApp" => MailedAuthApp::load_from(sources)
                .expect("builds")
                .production_violations(),
            other => panic!("no Rust settings for {other}"),
        };
        actual.sort();
        let expected: Vec<String> =
            serde_json::from_value(case["expected"].clone()).expect("strings");
        assert_eq!(actual, expected, "{} env {}", case["settings"], case["env"]);
    }
}

#[test]
fn email_links_are_judged_as_python() {
    let fixtures: Value = fixtures();
    let links: &Vec<Value> = fixtures["links"].as_array().expect("links");
    let mut failures: Vec<String> = Vec::new();
    for case in links {
        let template: &str = case["template"].as_str().expect("template");
        let settings: AuthSettings = AuthSettings::load_from(
            SettingsSources::new()
                .with_value(
                    "AUTH_PASSWORD_RESET_URL_TEMPLATE",
                    "https://app.acme.io/reset?token={token}",
                )
                .with_value(
                    "AUTH_EMAIL_CHANGE_URL_TEMPLATE",
                    "https://app.acme.io/confirm-email/{token}",
                )
                .with_value(
                    "AUTH_EMAIL_VERIFICATION_URL_TEMPLATE",
                    "https://app.acme.io/verify-email/{token}",
                )
                .with_value("AUTH_ACTIVATION_URL_TEMPLATE", template),
        )
        .expect("builds");
        let mut actual: Vec<String> = settings.production_violations();
        actual.sort();
        let expected: Vec<String> = match case.get("expected") {
            Some(expected) => serde_json::from_value(expected.clone()).expect("strings"),
            None => vec![format!("AUTH_ACTIVATION_URL_TEMPLATE: {UNREACHABLE}")],
        };
        if actual != expected {
            failures.push(format!(
                "{template:?}\n  python: {expected:?} {}\n  rust:   {actual:?}",
                case.get("error").map_or_else(String::new, Value::to_string)
            ));
        }
    }
    assert!(
        failures.is_empty(),
        "{} of {} templates differ:\n{}",
        failures.len(),
        links.len(),
        failures.join("\n")
    );
}

#[test]
fn oauth_callbacks_match_python() {
    for case in fixtures()["redirects"].as_array().expect("redirects") {
        let settings: OAuthSettings = OAuthSettings::load_from(sources_of(case)).expect("builds");
        let options: OAuthRedirectOptions = match case["prefix"].as_str() {
            Some(prefix) => OAuthRedirectOptions {
                prefix: prefix.to_owned(),
            },
            None => OAuthRedirectOptions::default(),
        };
        let provider: &str = case["provider"].as_str().expect("provider");
        assert_eq!(
            settings.oauth_redirect_uri(provider, &options),
            case["redirect_uri"],
            "{case}"
        );
        assert_eq!(
            serde_json::to_value(settings.google_kwargs(&options)).expect("serializes"),
            case["google"],
            "{case}"
        );
        assert_eq!(
            serde_json::to_value(settings.github_kwargs(&options)).expect("serializes"),
            case["github"],
            "{case}"
        );
    }
}

#[derive(Debug, Settings)]
struct Inner {
    #[settings(flatten)]
    auth: AuthSettings,
}

#[derive(Debug, Settings)]
struct Outer {
    #[settings(flatten)]
    inner: Inner,
    #[settings(flatten)]
    email: EmailStandIn,
}

/// D25: a fragment's rule sees the integrations the **outermost** struct
/// switched off, however deep it is embedded, as a Python mixin sees every
/// attribute of the composed class. The fragment alone sees its own list.
#[test]
fn a_nested_fragment_sees_the_outer_switch() {
    let sources = || SettingsSources::new().with_env("EMAIL_ENABLED", "false");
    let outer: Outer = Outer::load_from(sources()).expect("builds");
    assert_eq!(outer.disabled_integrations(), ["email"]);
    assert!(outer.production_violations().is_empty());
    assert_eq!(outer.inner.production_violations().len(), 4);
    let auth: AuthSettings = AuthSettings::load_from(sources()).expect("builds");
    assert_eq!(auth.production_violations().len(), 4);
}

#[test]
fn auth_locale_normalizes_loosely() {
    assert_eq!(AuthLocale::normalize(" EN_us "), AuthLocale::EnUs);
    assert_eq!(AuthLocale::normalize("pt-PT"), AuthLocale::PtBr);
    assert_eq!(AuthLocale::matching("fr"), None);
    assert_eq!(AuthLocale::normalize("fr"), AuthLocale::PtBr);
    assert_eq!(AuthLocale::EnUs.as_str(), "en-US");
}

#[cfg(feature = "api")]
#[test]
fn cookie_samesite_converts_to_the_cookie_helper() {
    use tempest_rust_sdk::api::SameSite;
    use tempest_rust_sdk::settings::CookieSameSite;
    assert_eq!(SameSite::from(CookieSameSite::None), SameSite::None);
    assert_eq!(SameSite::from(CookieSameSite::Strict), SameSite::Strict);
    assert_eq!(SameSite::from(CookieSameSite::Lax), SameSite::Lax);
}
