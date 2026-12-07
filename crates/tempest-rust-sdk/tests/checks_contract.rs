//! Contract tests: the system checks answer as the Python ones.
//!
//! `tests/fixtures/checks.json` is recorded by
//! `scripts/python_checks_fixtures.py`: every built-in check, the default
//! registry by tag and `run_system_checks`, against plain objects and a
//! settings class composed of the SDK mixins, then a registry of
//! hand-written checks.
#![cfg(feature = "settings")]

use indexmap::IndexMap;
use serde_json::{Map, Value, json};
use tempest_rust_sdk::checks::{
    CheckContext, CheckLevelEnum, CheckMessage, CheckMessageOptions, CheckRegistry,
    RunChecksOptions, RunSystemChecksOptions, check_bind_host, check_cors, check_database,
    check_debug, check_secrets, critical, debug, error, info, run_checks, run_system_checks,
    warning,
};
use tempest_rust_sdk::settings::{
    BaseAppSettings, CorsSettings, DatabaseSettings, JwtSettings, ServerSettings, Settings,
    SettingsSources, TokenSettings,
};

const FIXTURES: &str = include_str!("fixtures/checks.json");

#[derive(Debug, Settings)]
struct ChecksSettings {
    #[settings(flatten)]
    server: ServerSettings,
    #[settings(flatten)]
    database: DatabaseSettings,
    #[settings(flatten)]
    jwt: JwtSettings,
    #[settings(flatten)]
    cors: CorsSettings,
    #[settings(flatten)]
    token: TokenSettings,
}

type Builtin = fn(Option<&dyn CheckContext>) -> Vec<CheckMessage>;

const BUILTINS: [(&str, Builtin); 5] = [
    ("check_secrets", check_secrets),
    ("check_debug", check_debug),
    ("check_cors", check_cors),
    ("check_database", check_database),
    ("check_bind_host", check_bind_host),
];

fn dump(message: &CheckMessage) -> Value {
    json!({
        "level": message.level.value(),
        "name": message.level.name(),
        "message": message.message,
        "hint": message.hint,
        "id": message.id,
        "text": message.to_string(),
    })
}

fn dumps(messages: &[CheckMessage]) -> Value {
    Value::Array(messages.iter().map(dump).collect())
}

fn tags_of(value: &Value) -> Option<Vec<String>> {
    value.as_array().map(|tags| {
        tags.iter()
            .map(|tag| tag.as_str().expect("tag").to_owned())
            .collect()
    })
}

fn system(
    context: Option<&dyn CheckContext>,
    level: CheckLevelEnum,
    registry: Option<&CheckRegistry>,
) -> Value {
    match run_system_checks(
        context,
        RunSystemChecksOptions {
            fail_level: level,
            registry,
            ..RunSystemChecksOptions::default()
        },
    ) {
        Ok(messages) => json!({"messages": dumps(&messages)}),
        Err(failure) => json!({"error": failure.to_string(), "messages": dumps(&failure.messages)}),
    }
}

fn record_context(context: Option<&dyn CheckContext>, case: &Value) -> Value {
    let builtins: Map<String, Value> = BUILTINS
        .iter()
        .map(|(name, check)| ((*name).to_owned(), dumps(&check(context))))
        .collect();
    let by_tags: Vec<Value> = case["by_tags"]
        .as_array()
        .expect("by_tags")
        .iter()
        .map(|entry| {
            let tags: Option<Vec<String>> = tags_of(&entry["tags"]);
            let borrowed: Option<Vec<&str>> = tags
                .as_ref()
                .map(|tags| tags.iter().map(String::as_str).collect());
            let messages: Vec<CheckMessage> = run_checks(
                context,
                RunChecksOptions {
                    tags: borrowed.as_deref(),
                    registry: None,
                },
            );
            json!({"tags": entry["tags"], "messages": dumps(&messages)})
        })
        .collect();
    json!({
        "builtins": builtins,
        "by_tags": by_tags,
        "system": {
            "WARNING": system(context, CheckLevelEnum::Warning, None),
            "ERROR": system(context, CheckLevelEnum::Error, None),
        },
    })
}

fn expected(case: &Value) -> Value {
    json!({"builtins": case["builtins"], "by_tags": case["by_tags"], "system": case["system"]})
}

#[test]
fn every_context_matches_python() {
    let fixtures: Value = serde_json::from_str(FIXTURES).expect("valid JSON");
    let contexts: &Vec<Value> = fixtures["contexts"].as_array().expect("contexts");
    assert!(contexts.len() > 10);
    for case in contexts {
        let actual: Value = if case["kind"] == "namespace" {
            match case["attributes"].as_object() {
                Some(attributes) => record_context(Some(attributes as &dyn CheckContext), case),
                None => record_context(None, case),
            }
        } else {
            let env: IndexMap<String, String> = case["env"]
                .as_object()
                .expect("env")
                .iter()
                .map(|(key, value)| (key.clone(), value.as_str().expect("string").to_owned()))
                .collect();
            let settings: ChecksSettings =
                ChecksSettings::load_from(SettingsSources::new().with_envs(env)).expect("builds");
            record_context(Some(&settings as &dyn CheckContext), case)
        };
        assert_eq!(actual, expected(case), "context {}", case["attributes"]);
    }
}

fn options(hint: Option<&str>, id: Option<&str>) -> CheckMessageOptions {
    CheckMessageOptions {
        hint: hint.map(str::to_owned),
        id: id.map(str::to_owned),
    }
}

#[test]
fn a_registry_of_hand_written_checks_matches_python() {
    let fixtures: Value = serde_json::from_str(FIXTURES).expect("valid JSON");
    let registry: CheckRegistry = CheckRegistry::new();
    registry.register(
        |_| {
            vec![error(
                "boom",
                options(Some("restart it"), Some("custom.E001")),
            )]
        },
        &["a"],
    );
    registry.register(
        |_| {
            vec![
                critical("bad", options(None, None)),
                debug("noise", options(None, Some(""))),
            ]
        },
        &["b", "c"],
    );
    registry.register(|_| vec![info("plain", options(Some(""), None))], &[]);
    registry.register(
        |_| vec![warning("careful", options(None, Some("custom.W001")))],
        &["a", "c"],
    );
    let recorded: &Value = &fixtures["registry"];
    for entry in recorded["by_tags"].as_array().expect("by_tags") {
        let tags: Option<Vec<String>> = tags_of(&entry["tags"]);
        let borrowed: Option<Vec<&str>> = tags
            .as_ref()
            .map(|tags| tags.iter().map(String::as_str).collect());
        assert_eq!(
            dumps(&registry.run(None, borrowed.as_deref())),
            entry["messages"],
            "tags {}",
            entry["tags"]
        );
    }
    for level in [
        CheckLevelEnum::Debug,
        CheckLevelEnum::Info,
        CheckLevelEnum::Warning,
        CheckLevelEnum::Error,
        CheckLevelEnum::Critical,
    ] {
        assert_eq!(
            system(None, level, Some(&registry)),
            recorded["system"][level.name()],
            "{}",
            level.name()
        );
    }
    registry.clear();
    assert!(registry.run(None, None).is_empty());
}

#[test]
fn a_check_may_register_another_while_the_registry_runs() {
    let registry: &'static CheckRegistry = Box::leak(Box::new(CheckRegistry::new()));
    registry.register(
        move |_| {
            registry.register(|_| Vec::new(), &[]);
            Vec::new()
        },
        &[],
    );
    assert!(registry.run(None, None).is_empty());
    assert!(registry.run(None, None).is_empty());
}
