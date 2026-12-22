//! Contract tests: the integration fragments build, validate and refuse
//! production values as the Python mixins do.
//!
//! `tests/fixtures/settings_integ.json` is recorded by
//! `scripts/python_settings_integ_fixtures.py`: composed settings classes
//! built from a process environment, with the dump, the errors, the
//! production violations, the disabled integrations and every
//! `*_kwargs()`; VAPID subjects; private storage endpoints. The structs
//! below mirror those classes, fragments declared in the order Python
//! collects the fields (the reverse of the base list).
#![cfg(feature = "settings")]

use indexmap::IndexMap;
use serde::Serialize;
use serde_json::{Map, Value, json};
use tempest_rust_sdk::settings::{
    ApifySettings, BaseAppSettings, EnvironmentSettings, GenAiSettings, GmapsScraperSettings,
    GoogleDriveSettings, GooglePlacesSettings, HostBridgeSettings, HostedGenAiError,
    HostedGenAiSettings, LinkedInSettings, MercadoPagoSettings, OpenPixSettings, PushSettings,
    RevenueCatSettings, Settings, SettingsError, SettingsSources, StorageSettings,
    VAPID_SUBJECT_PATTERN, WebPushSettings, ZapSettings, check_vapid_subject,
    is_valid_vapid_subject,
};

const FIXTURES: &str = include_str!("fixtures/settings_integ.json");

/// The `(model, provider)` calls of `hosted_kwargs` the fixture records.
const HOSTED_CALLS: [(&str, Option<&str>); 10] = [
    ("claude-haiku-5-5", None),
    (" GPT-5 ", None),
    ("o3-mini", None),
    ("gemini-3-pro", None),
    ("deepseek-v4", None),
    ("my-finetune", None),
    ("my-finetune", Some("openai")),
    ("my-finetune", Some("mistral")),
    ("claude-x", Some("")),
    ("claude-x", Some("google")),
];

#[derive(Debug, Settings)]
struct PushEnv {
    #[settings(flatten)]
    push: PushSettings,
    #[settings(flatten)]
    environment: EnvironmentSettings,
}

#[derive(Debug, Settings)]
struct StorageEnv {
    #[settings(flatten)]
    storage: StorageSettings,
    #[settings(flatten)]
    environment: EnvironmentSettings,
}

#[derive(Debug, Settings)]
struct GenAIEnv {
    #[settings(flatten)]
    genai: GenAiSettings,
    #[settings(flatten)]
    hosted: HostedGenAiSettings,
    #[settings(flatten)]
    environment: EnvironmentSettings,
}

#[derive(Debug, Settings)]
struct PaymentsEnv {
    #[settings(flatten)]
    revenuecat: RevenueCatSettings,
    #[settings(flatten)]
    mercado_pago: MercadoPagoSettings,
    #[settings(flatten)]
    openpix: OpenPixSettings,
    #[settings(flatten)]
    environment: EnvironmentSettings,
}

#[derive(Debug, Settings)]
struct HostBridgeEnv {
    #[settings(flatten)]
    hostbridge: HostBridgeSettings,
    #[settings(flatten)]
    environment: EnvironmentSettings,
}

#[derive(Debug, Settings)]
struct ScrapingEnv {
    #[settings(flatten)]
    gmaps: GmapsScraperSettings,
    #[settings(flatten)]
    places: GooglePlacesSettings,
    #[settings(flatten)]
    drive: GoogleDriveSettings,
    #[settings(flatten)]
    zap: ZapSettings,
    #[settings(flatten)]
    linkedin: LinkedInSettings,
    #[settings(flatten)]
    apify: ApifySettings,
    #[settings(flatten)]
    environment: EnvironmentSettings,
}

#[derive(Debug, Settings)]
struct ChainA {
    #[settings(flatten)]
    revenuecat: RevenueCatSettings,
    #[settings(flatten)]
    hostbridge: HostBridgeSettings,
    #[settings(flatten)]
    webpush: WebPushSettings,
    #[settings(flatten)]
    environment: EnvironmentSettings,
}

#[derive(Debug, Settings)]
struct ChainB {
    #[settings(flatten)]
    environment: EnvironmentSettings,
    #[settings(flatten)]
    revenuecat: RevenueCatSettings,
    #[settings(flatten)]
    webpush: WebPushSettings,
    #[settings(flatten)]
    hostbridge: HostBridgeSettings,
}

#[derive(Debug, Settings)]
#[settings(model_validator = Self::refuse_public_key)]
struct OwnCheck {
    #[settings(flatten)]
    webpush: WebPushSettings,
}

impl OwnCheck {
    fn refuse_public_key(&self) -> Result<(), String> {
        if self.webpush.vapid_public_key == "refuse" {
            return Err("VAPID_PUBLIC_KEY: refused by the class".to_owned());
        }
        Ok(())
    }
}

fn to_json<T: Serialize>(value: &T) -> Value {
    serde_json::to_value(value).expect("serializes")
}

fn or_error<T: Serialize>(result: Result<T, HostedGenAiError>) -> Value {
    match result {
        Ok(value) => to_json(&value),
        Err(error) => json!({"error": error.to_string()}),
    }
}

/// What the settings derive from their fields, as the fixture records it.
trait Extras: BaseAppSettings {
    fn fragments(&self, extras: &mut Map<String, Value>);

    fn extras(&self) -> Value {
        let mut violations: Vec<String> = self.production_violations();
        violations.sort();
        let mut extras: Map<String, Value> = Map::new();
        extras.insert("violations".to_owned(), json!(violations));
        extras.insert("disabled".to_owned(), json!(self.disabled_integrations()));
        self.fragments(&mut extras);
        Value::Object(extras)
    }
}

fn webpush(settings: &WebPushSettings, extras: &mut Map<String, Value>) {
    extras.insert(
        "webpush_kwargs".to_owned(),
        to_json(&settings.webpush_kwargs()),
    );
    extras.insert(
        "webpush_enabled".to_owned(),
        json!(settings.webpush_enabled()),
    );
}

fn hostbridge(settings: &HostBridgeSettings, extras: &mut Map<String, Value>) {
    extras.insert(
        "hostbridge_kwargs".to_owned(),
        to_json(&settings.hostbridge_kwargs()),
    );
    extras.insert(
        "remote_hostbridge_kwargs".to_owned(),
        to_json(&settings.remote_hostbridge_kwargs()),
    );
}

impl Extras for WebPushSettings {
    fn fragments(&self, extras: &mut Map<String, Value>) {
        webpush(self, extras);
    }
}

impl Extras for PushEnv {
    fn fragments(&self, extras: &mut Map<String, Value>) {
        webpush(&self.push.webpush, extras);
        let firebase = &self.push.firebase;
        extras.insert(
            "firebase_kwargs".to_owned(),
            to_json(&firebase.firebase_kwargs()),
        );
        extras.insert(
            "firebase_enabled".to_owned(),
            json!(firebase.firebase_enabled()),
        );
        extras.insert(
            "push".to_owned(),
            json!([
                self.push.web_enabled(),
                self.push.mobile_enabled(),
                self.push.enabled()
            ]),
        );
    }
}

impl Extras for StorageEnv {
    fn fragments(&self, extras: &mut Map<String, Value>) {
        let storage: &StorageSettings = &self.storage;
        extras.insert(
            "storage_kwargs".to_owned(),
            to_json(&storage.storage_kwargs()),
        );
        extras.insert(
            "local_storage_kwargs".to_owned(),
            to_json(&storage.local_storage_kwargs()),
        );
        extras.insert(
            "private_plain_http_allowed".to_owned(),
            json!(storage.private_plain_http_allowed()),
        );
        extras.insert(
            "local_storage_violations".to_owned(),
            json!(storage.local_storage_violations()),
        );
    }
}

impl Extras for GenAIEnv {
    fn fragments(&self, extras: &mut Map<String, Value>) {
        let hosted: &HostedGenAiSettings = &self.hosted;
        extras.insert(
            "genai_effective_api_key".to_owned(),
            json!(hosted.genai_effective_api_key()),
        );
        extras.insert(
            "anthropic_kwargs".to_owned(),
            to_json(&hosted.anthropic_kwargs()),
        );
        extras.insert("openai_kwargs".to_owned(), or_error(hosted.openai_kwargs()));
        extras.insert(
            "openai_speech_kwargs".to_owned(),
            or_error(hosted.openai_speech_kwargs()),
        );
        extras.insert(
            "deepseek_kwargs".to_owned(),
            to_json(&hosted.deepseek_kwargs()),
        );
        extras.insert("gemini_kwargs".to_owned(), or_error(hosted.gemini_kwargs()));
        let calls: Vec<Value> = HOSTED_CALLS
            .iter()
            .map(|(model, provider)| or_error(hosted.hosted_kwargs(model, *provider)))
            .collect();
        extras.insert("hosted_kwargs".to_owned(), Value::Array(calls));
    }
}

impl Extras for PaymentsEnv {
    fn fragments(&self, extras: &mut Map<String, Value>) {
        extras.insert(
            "openpix_kwargs".to_owned(),
            to_json(&self.openpix.openpix_kwargs()),
        );
        extras.insert(
            "mercado_pago_kwargs".to_owned(),
            to_json(&self.mercado_pago.mercado_pago_kwargs()),
        );
        extras.insert(
            "revenuecat_kwargs".to_owned(),
            to_json(&self.revenuecat.revenuecat_kwargs()),
        );
    }
}

impl Extras for HostBridgeEnv {
    fn fragments(&self, extras: &mut Map<String, Value>) {
        hostbridge(&self.hostbridge, extras);
    }
}

impl Extras for ScrapingEnv {
    fn fragments(&self, extras: &mut Map<String, Value>) {
        extras.insert(
            "apify_http_kwargs".to_owned(),
            to_json(&self.apify.apify_http_kwargs()),
        );
        extras.insert(
            "linkedin_oauth_kwargs".to_owned(),
            to_json(&self.linkedin.linkedin_oauth_kwargs()),
        );
        extras.insert(
            "linkedin_http_kwargs".to_owned(),
            to_json(&self.linkedin.linkedin_http_kwargs("member-token")),
        );
        extras.insert(
            "zap_http_kwargs".to_owned(),
            to_json(&self.zap.zap_http_kwargs()),
        );
        extras.insert(
            "zap_webhook_secret".to_owned(),
            json!(self.zap.zap_webhook_secret()),
        );
        extras.insert(
            "google_drive_kwargs".to_owned(),
            to_json(&self.drive.google_drive_kwargs()),
        );
        extras.insert(
            "google_places_http_kwargs".to_owned(),
            to_json(&self.places.google_places_http_kwargs()),
        );
        extras.insert(
            "gmaps_scraper_http_kwargs".to_owned(),
            to_json(&self.gmaps.gmaps_scraper_http_kwargs()),
        );
    }
}

impl Extras for ChainA {
    fn fragments(&self, extras: &mut Map<String, Value>) {
        hostbridge(&self.hostbridge, extras);
        webpush(&self.webpush, extras);
    }
}

impl Extras for OwnCheck {
    fn fragments(&self, extras: &mut Map<String, Value>) {
        webpush(&self.webpush, extras);
    }
}

impl Extras for ChainB {
    fn fragments(&self, extras: &mut Map<String, Value>) {
        hostbridge(&self.hostbridge, extras);
        webpush(&self.webpush, extras);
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

fn outcome<T: Extras>(sources: SettingsSources) -> Value {
    let (result, warnings) = T::load_with_warnings(sources);
    match result {
        Ok(settings) => json!({
            "ok": settings.model_dump(),
            "extras": settings.extras(),
            "warnings": warnings,
        }),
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

#[test]
fn every_build_matches_the_python_mixins() {
    let fixtures: Value = serde_json::from_str(FIXTURES).expect("valid JSON");
    let cases: &Vec<Value> = fixtures["cases"].as_array().expect("cases");
    let mut failures: Vec<String> = Vec::new();
    for (index, case) in cases.iter().enumerate() {
        let sources: SettingsSources = SettingsSources::new().with_envs(env_map(&case["env"]));
        let actual: Value = match case["settings"].as_str().expect("settings") {
            "PushEnv" => outcome::<PushEnv>(sources),
            "WebPushSettings" => outcome::<WebPushSettings>(sources),
            "StorageEnv" => outcome::<StorageEnv>(sources),
            "GenAIEnv" => outcome::<GenAIEnv>(sources),
            "PaymentsEnv" => outcome::<PaymentsEnv>(sources),
            "HostBridgeEnv" => outcome::<HostBridgeEnv>(sources),
            "ScrapingEnv" => outcome::<ScrapingEnv>(sources),
            "ChainA" => outcome::<ChainA>(sources),
            "ChainB" => outcome::<ChainB>(sources),
            "OwnCheck" => outcome::<OwnCheck>(sources),
            other => panic!("no Rust settings for {other}"),
        };
        let mut expected: Value = json!({"warnings": case["warnings"]});
        for key in ["ok", "extras", "errors", "settings_error"] {
            if let Some(value) = case.get(key) {
                expected[key] = value.clone();
            }
        }
        if let Some(text) = case["str"].as_str() {
            expected["str"] = Value::from(without_links(text));
        }
        let ordered = |value: &Value| -> Vec<String> {
            value["ok"]
                .as_object()
                .map(|dump| dump.keys().cloned().collect())
                .unwrap_or_default()
        };
        if actual != expected || ordered(&actual) != ordered(&expected) {
            failures.push(format!(
                "case {index} {} env={}\n  python: {expected}\n  rust:   {actual}",
                case["settings"], case["env"]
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
fn vapid_subjects_match_py_vapid() {
    let fixtures: Value = serde_json::from_str(FIXTURES).expect("valid JSON");
    assert_eq!(
        fixtures["vapid_subject_pattern"].as_str(),
        Some(VAPID_SUBJECT_PATTERN)
    );
    for case in fixtures["vapid"].as_array().expect("vapid") {
        let subject: &str = case["subject"].as_str().expect("subject");
        let error: Value = check_vapid_subject(subject, "VAPID_SUBJECT")
            .err()
            .map_or(Value::Null, Value::from);
        assert_eq!(
            json!({"valid": is_valid_vapid_subject(subject), "error": error}),
            json!({"valid": case["valid"], "error": case["error"]}),
            "subject {subject:?}"
        );
    }
}

#[test]
fn private_endpoints_match_python() {
    let fixtures: Value = serde_json::from_str(FIXTURES).expect("valid JSON");
    for case in fixtures["private_endpoints"].as_array().expect("endpoints") {
        let endpoint: &str = case["endpoint"].as_str().expect("endpoint");
        assert_eq!(
            Value::from(StorageSettings::is_private_endpoint(endpoint)),
            case["private"],
            "endpoint {endpoint:?}"
        );
    }
}

#[test]
fn linkedin_version_takes_ascii_digits_only() {
    let fixtures: Value = serde_json::from_str(FIXTURES).expect("valid JSON");
    let python: &Value = &fixtures["deviations"]["linkedin_unicode_digits"];
    let version: &str = "\u{ff12}\u{ff10}\u{ff12}\u{ff15}\u{ff10}\u{ff15}";
    let sources: SettingsSources = SettingsSources::new()
        .with_envs([("ENV", "development"), ("LINKEDIN_API_VERSION", version)]);
    let Err(SettingsError::Validation { errors, .. }) = ScrapingEnv::load_from(sources) else {
        panic!("a full-width version is refused");
    };
    assert_eq!(
        serde_json::to_value(&errors).expect("json"),
        python["errors"]
    );
}

#[test]
fn secrets_never_print() {
    let sources: SettingsSources = SettingsSources::new().with_envs([
        ("HOST_BRIDGE_URL", "http://agent:8765"),
        ("HOST_BRIDGE_TOKEN", "token-value"),
        (
            "STORAGE_BUCKET_CREDENTIALS",
            r#"{"docs": {"access_key": "AK", "secret_key": "bucket-secret"}}"#,
        ),
    ]);
    let hostbridge: HostBridgeSettings =
        HostBridgeSettings::load_from(sources.clone()).expect("builds");
    let storage: StorageSettings = StorageSettings::load_from(sources).expect("builds");
    let printed: String = format!("{hostbridge:?} {storage:?}");
    assert!(!printed.contains("token-value"), "{printed}");
    assert!(!printed.contains("bucket-secret"), "{printed}");
    assert!(printed.contains("SecretStr('**********')"), "{printed}");
    assert_eq!(hostbridge.host_bridge_token.to_string(), "**********");
    assert_eq!(hostbridge.remote_hostbridge_kwargs().token, "token-value");
    assert_eq!(
        storage.storage_bucket_credentials["docs"]
            .secret_key
            .get_secret_value(),
        "bucket-secret"
    );
}

#[test]
fn removed_minio_env_vars_refuse_startup() {
    let sources: SettingsSources =
        SettingsSources::new().with_envs([("MINIO_ENDPOINT", "old:9000")]);
    let Err(SettingsError::Source(message)) = StorageSettings::load_from(sources) else {
        panic!("MINIO_ENDPOINT is a removed env var and must fail startup");
    };
    assert!(
        message.contains("MINIO_ENDPOINT -> STORAGE_ENDPOINT"),
        "{message}"
    );
}

#[test]
fn the_kwargs_debug_masks_the_secret() {
    use tempest_rust_sdk::settings::{ApifyHttpKwargs, LinkedInHttpKwargs, LinkedInOAuthKwargs};

    let secret: String = "s3cr3t-value".to_owned();
    let printed: [String; 3] = [
        format!(
            "{:?}",
            ApifyHttpKwargs {
                api_token: secret.clone(),
                base_url: "https://api.apify.com/v2".to_owned(),
                timeout: 120.0,
            }
        ),
        format!(
            "{:?}",
            LinkedInOAuthKwargs {
                client_id: "app".to_owned(),
                client_secret: secret.clone(),
                timeout: 30.0,
                enabled: true,
            }
        ),
        format!(
            "{:?}",
            LinkedInHttpKwargs {
                access_token: secret.clone(),
                api_version: "202505".to_owned(),
                timeout: 30.0,
            }
        ),
    ];
    for text in printed {
        assert!(!text.contains(&secret), "{text}");
        assert!(text.contains("timeout"), "{text}");
    }
}
