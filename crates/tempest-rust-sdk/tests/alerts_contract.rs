//! Contract tests: alerts, the Sentry `before_send` and `AlertSettings`
//! behave as the Python SDK.
//!
//! `tests/fixtures/alerts.json` is recorded by
//! `scripts/python_alerts_fixtures.py`. The notifier scenarios run on a
//! scripted clock, with a backend that logs every verb and a channel that
//! keeps every delivery, on both sides.
#![cfg(all(feature = "api", feature = "settings"))]

use std::collections::HashSet;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use chrono::{DateTime, Utc};
use indexmap::IndexMap;
use serde_json::{Value, json};
use tempest_rust_sdk::alerts::{
    ALERT_SUMMARY_MAX_LENGTH, AdminMailer, AlertChannel, AlertConfigError, AlertNotifier,
    AlertNotifierOptions, AlertSchema, AlertSourceEnum, EmailAlertChannel,
    EmailAlertChannelOptions, MakeServerErrorAlertOptions, SUPPRESSED_COUNT_TTL_SECONDS,
    ServerErrorAlertOptions, UNMATCHED_ROUTE, fingerprint_of, make_server_error_alert,
    server_error_alert, static_recipients,
};
use tempest_rust_sdk::api::{ServerError, ServerErrorCallback};
use tempest_rust_sdk::core::{
    AppErrorSeverityEnum, BoxError, BoxFuture, Clock, DEFAULT_ALERT_MAX_PER_WINDOW,
    DEFAULT_ALERT_SUBJECT_PREFIX, DEFAULT_ALERT_WINDOW_SECONDS, RedactionPolicy,
    RedactionPolicyOptions, SENTRY_FILTERED, SENTRY_META_KEY, make_sentry_before_send,
};
use tempest_rust_sdk::schemas::parse_utc;
use tempest_rust_sdk::settings::{AlertSettings, BaseAppSettings, SettingsError, SettingsSources};
use tempest_rust_sdk::throttle::{InMemoryThrottleBackend, ThrottleBackend};

const FIXTURES: &str = include_str!("fixtures/alerts.json");

fn fixtures() -> Value {
    serde_json::from_str(FIXTURES).expect("valid JSON")
}

fn strings(value: &Value) -> Vec<String> {
    value
        .as_array()
        .expect("array")
        .iter()
        .map(|item| item.as_str().expect("string").to_owned())
        .collect()
}

fn policy(options: &Value) -> Option<RedactionPolicy> {
    let options: &serde_json::Map<String, Value> = options.as_object()?;
    let mut built: RedactionPolicyOptions = RedactionPolicyOptions::default();
    for (key, value) in options {
        match key.as_str() {
            "keys" => built.keys = strings(value),
            "extra_keys" => built.extra_keys = strings(value),
            "exact_keys" => built.exact_keys = strings(value),
            "patterns" => {
                assert!(strings(value).is_empty(), "only an empty pattern list");
                built.patterns = Vec::new();
            }
            "replacement" => value
                .as_str()
                .expect("string")
                .clone_into(&mut built.replacement),
            other => panic!("unknown policy option {other}"),
        }
    }
    Some(RedactionPolicy::new(built))
}

fn source(value: &Value) -> AlertSourceEnum {
    match value.as_str().expect("source") {
        "api_server_error" => AlertSourceEnum::ApiServerError,
        "app_error" => AlertSourceEnum::AppError,
        other => panic!("unknown source {other}"),
    }
}

fn alert(fields: &Value, occurred_at: DateTime<Utc>) -> AlertSchema {
    let mut alert: AlertSchema = AlertSchema::new(
        source(&fields["source"]),
        fields["fingerprint"].as_str().expect("fingerprint"),
        fields["title"].as_str().expect("title"),
        fields["summary"].as_str().expect("summary"),
    )
    .expect("valid alert");
    alert.occurred_at = occurred_at;
    if let Some(details) = fields["details"].as_object() {
        alert.details = details
            .iter()
            .map(|(key, value)| (key.clone(), value.as_str().expect("string").to_owned()))
            .collect();
    }
    if fields["traceback"].is_array() {
        alert.traceback = strings(&fields["traceback"]);
    }
    alert.environment = fields["environment"].as_str().map(ToOwned::to_owned);
    alert.suppressed = fields["suppressed"].as_u64().unwrap_or(0);
    alert
}

fn occurred_at() -> DateTime<Utc> {
    parse_utc("2026-03-04T05:06:07.000890+00:00").expect("datetime")
}

fn without_occurred_at(alert: &AlertSchema) -> Value {
    let mut dumped: Value = serde_json::to_value(alert).expect("serializes");
    dumped
        .as_object_mut()
        .expect("object")
        .shift_remove("occurred_at");
    dumped
}

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime")
}

#[test]
fn constants_match() {
    let constants: Value = fixtures()["constants"].clone();
    assert_eq!(
        constants,
        json!({
            "DEFAULT_ALERT_WINDOW_SECONDS": DEFAULT_ALERT_WINDOW_SECONDS,
            "DEFAULT_ALERT_MAX_PER_WINDOW": DEFAULT_ALERT_MAX_PER_WINDOW,
            "DEFAULT_ALERT_SUBJECT_PREFIX": DEFAULT_ALERT_SUBJECT_PREFIX,
            "ALERT_SUMMARY_MAX_LENGTH": ALERT_SUMMARY_MAX_LENGTH,
            "ALERT_TRACEBACK_MAX_FRAMES": constants["ALERT_TRACEBACK_MAX_FRAMES"],
            "UNMATCHED_ROUTE": UNMATCHED_ROUTE,
            "SUPPRESSED_COUNT_TTL_SECONDS": SUPPRESSED_COUNT_TTL_SECONDS,
            "SENTRY_FILTERED": SENTRY_FILTERED,
            "SENTRY_META_KEY": SENTRY_META_KEY,
        })
    );
}

#[test]
fn severity_order_and_at_least_match() {
    let severity: Value = fixtures()["severity"].clone();
    let order: Vec<&str> = AppErrorSeverityEnum::MEMBERS
        .iter()
        .map(|member| member.value())
        .collect();
    assert_eq!(json!(order), severity["order"]);
    for case in severity["at_least"].as_array().expect("cases") {
        let value: AppErrorSeverityEnum =
            AppErrorSeverityEnum::from_value(case["value"].as_str().expect("value"))
                .expect("member");
        let minimum: AppErrorSeverityEnum =
            AppErrorSeverityEnum::from_value(case["minimum"].as_str().expect("minimum"))
                .expect("member");
        assert_eq!(
            json!(value.at_least(minimum)),
            case["expected"],
            "{value} at least {minimum}"
        );
    }
}

#[test]
fn fingerprints_match() {
    for case in fixtures()["fingerprints"].as_array().expect("cases") {
        let parts: Vec<String> = strings(&case["parts"]);
        let refs: Vec<&str> = parts.iter().map(String::as_str).collect();
        assert_eq!(json!(fingerprint_of(&refs)), case["expected"], "{parts:?}");
    }
}

#[test]
fn sentry_before_send_matches_with_key_order() {
    for case in fixtures()["sentry"].as_array().expect("cases") {
        let before_send = make_sentry_before_send(policy(&case["policy"]));
        let actual: Value = before_send.call(case["event"].clone());
        let expected: Value =
            serde_json::from_str(case["expected"].as_str().expect("dump")).expect("JSON");
        assert_eq!(
            serde_json::to_string(&actual).expect("serializes"),
            serde_json::to_string(&expected).expect("serializes"),
            "{}",
            case["event"]
        );
    }
}

type MailerCalls = Arc<Mutex<Vec<Value>>>;

struct FakeMailer(MailerCalls);

impl AdminMailer for FakeMailer {
    fn send<'a>(
        &'a self,
        to: &'a [String],
        subject: &'a str,
        body: &'a str,
    ) -> BoxFuture<'a, Result<(), BoxError>> {
        self.0
            .lock()
            .expect("lock")
            .push(json!({"to": to, "subject": subject, "body": body}));
        Box::pin(async { Ok(()) })
    }
}

#[test]
fn email_channel_matches() {
    let runtime: tokio::runtime::Runtime = runtime();
    for case in fixtures()["email"].as_array().expect("cases") {
        let alert: AlertSchema = alert(&case["alert"], occurred_at());
        let calls: MailerCalls = Arc::new(Mutex::new(Vec::new()));
        let channel: EmailAlertChannel = EmailAlertChannel::new(
            Arc::new(FakeMailer(Arc::clone(&calls))),
            EmailAlertChannelOptions {
                subject_prefix: case["subject_prefix"].as_str().expect("prefix").to_owned(),
            },
        );
        let recipients: Vec<String> =
            vec!["ops@example.com".to_owned(), "b@example.com".to_owned()];
        runtime
            .block_on(channel.send(&alert, &recipients))
            .expect("sends");
        let label: &Value = &case["alert"]["fingerprint"];
        assert_eq!(json!(channel.subject(&alert)), case["subject"], "{label}");
        assert_eq!(json!(channel.body(&alert)), case["body"], "{label}");
        assert_eq!(calls.lock().expect("lock")[0], case["call"], "{label}");
        assert_eq!(
            serde_json::to_value(&alert).expect("dump"),
            case["dump"],
            "{label}"
        );
    }
}

fn server_error(case: &Value) -> ServerError {
    ServerError {
        method: case["method"].as_str().expect("method").to_owned(),
        path: "/concrete/42".to_owned(),
        route: case["route"].as_str().map(ToOwned::to_owned),
        status: u16::try_from(case["status"].as_u64().expect("status")).expect("u16"),
        kind: case["kind"].as_str().expect("kind").to_owned(),
        message: case["message"].as_str().expect("message").to_owned(),
        request_id: case["request_id"].as_str().map(ToOwned::to_owned),
    }
}

#[test]
fn server_error_alerts_match() {
    let fixtures: Value = fixtures();
    for case in fixtures["server_errors"]["cases"]
        .as_array()
        .expect("cases")
    {
        let built: AlertSchema = server_error_alert(
            &server_error(case),
            &ServerErrorAlertOptions {
                policy: policy(&case["policy"]),
            },
        );
        assert_eq!(
            without_occurred_at(&built),
            case["expected"],
            "{}",
            case["exception"]
        );
    }
}

type Deliveries = Arc<Mutex<Vec<Value>>>;

struct RecordingChannel {
    fail: bool,
    deliveries: Deliveries,
}

impl AlertChannel for RecordingChannel {
    fn send<'a>(
        &'a self,
        alert: &'a AlertSchema,
        recipients: &'a [String],
    ) -> BoxFuture<'a, Result<(), BoxError>> {
        Box::pin(async move {
            if self.fail {
                return Err::<(), BoxError>("smtp down".into());
            }
            self.deliveries
                .lock()
                .expect("lock")
                .push(json!({"recipients": recipients, "alert": without_occurred_at(alert)}));
            Ok(())
        })
    }
}

#[test]
fn the_status_filter_matches() {
    let runtime: tokio::runtime::Runtime = runtime();
    for case in fixtures()["server_errors"]["filter"]
        .as_array()
        .expect("cases")
    {
        let deliveries: Deliveries = Arc::new(Mutex::new(Vec::new()));
        let notifier: AlertNotifier = AlertNotifier::new(
            Arc::new(RecordingChannel {
                fail: false,
                deliveries: Arc::clone(&deliveries),
            }),
            static_recipients(&["ops@example.com"]),
            AlertNotifierOptions::default(),
        )
        .expect("valid");
        let statuses: Option<HashSet<u16>> = case["statuses"].as_array().map(|statuses| {
            statuses
                .iter()
                .map(|status| u16::try_from(status.as_u64().expect("status")).expect("u16"))
                .collect()
        });
        let callback: ServerErrorCallback = make_server_error_alert(
            notifier,
            MakeServerErrorAlertOptions {
                statuses,
                policy: None,
            },
        );
        let status: u16 = u16::try_from(case["status"].as_u64().expect("status")).expect("u16");
        runtime
            .block_on(callback(ServerError {
                method: "GET".to_owned(),
                path: "/f".to_owned(),
                route: Some("/f".to_owned()),
                status,
                kind: "StatusError".to_owned(),
                message: "x".to_owned(),
                request_id: None,
            }))
            .expect("never fails");
        assert_eq!(
            json!(deliveries.lock().expect("lock").len()),
            case["delivered"],
            "{case}"
        );
    }
}

type Calls = Arc<Mutex<Vec<Value>>>;

struct RecordingBackend {
    inner: InMemoryThrottleBackend,
    fail: bool,
    calls: Calls,
}

impl RecordingBackend {
    fn log(&self, call: Value) -> Result<(), BoxError> {
        self.calls.lock().expect("lock").push(call);
        if self.fail {
            return Err("redis down".into());
        }
        Ok(())
    }
}

impl ThrottleBackend for RecordingBackend {
    fn incr<'a>(&'a self, name: &'a str) -> BoxFuture<'a, Result<i64, BoxError>> {
        Box::pin(async move {
            self.log(json!(["incr", name]))?;
            self.inner.incr(name).await
        })
    }

    fn expire<'a>(&'a self, name: &'a str, seconds: u64) -> BoxFuture<'a, Result<(), BoxError>> {
        Box::pin(async move {
            self.log(json!(["expire", name, seconds]))?;
            self.inner.expire(name, seconds).await
        })
    }

    fn ttl<'a>(&'a self, name: &'a str) -> BoxFuture<'a, Result<i64, BoxError>> {
        Box::pin(async move {
            self.log(json!(["ttl", name]))?;
            self.inner.ttl(name).await
        })
    }

    fn get<'a>(&'a self, name: &'a str) -> BoxFuture<'a, Result<Option<String>, BoxError>> {
        Box::pin(async move {
            self.log(json!(["get", name]))?;
            self.inner.get(name).await
        })
    }

    fn delete<'a>(&'a self, name: &'a str) -> BoxFuture<'a, Result<(), BoxError>> {
        Box::pin(async move {
            self.log(json!(["delete", name]))?;
            self.inner.delete(name).await
        })
    }
}

fn options(config: &Value, backend: Arc<dyn ThrottleBackend>) -> AlertNotifierOptions {
    let mut options: AlertNotifierOptions = AlertNotifierOptions {
        backend: Some(backend),
        ..AlertNotifierOptions::default()
    };
    for (key, value) in config.as_object().expect("config") {
        match key.as_str() {
            "enabled" => options.enabled = value.as_bool().expect("bool"),
            "window_seconds" => options.window_seconds = value.as_u64().expect("u64"),
            "max_per_window" => options.max_per_window = value.as_u64().expect("u64"),
            "environment" => options.environment = value.as_str().map(ToOwned::to_owned),
            "namespace" => value
                .as_str()
                .expect("namespace")
                .clone_into(&mut options.namespace),
            other => panic!("unknown option {other}"),
        }
    }
    options
}

#[test]
fn notifier_scenarios_match_call_by_call() {
    let runtime: tokio::runtime::Runtime = runtime();
    for scenario in fixtures()["notifier"]["scenarios"]
        .as_array()
        .expect("scenarios")
    {
        let name: &Value = &scenario["name"];
        let now: Arc<AtomicU64> = Arc::new(AtomicU64::new(1000));
        let reading: Arc<AtomicU64> = Arc::clone(&now);
        #[expect(clippy::cast_precision_loss, reason = "a test clock in whole seconds")]
        let clock: Clock = Arc::new(move || reading.load(Ordering::SeqCst) as f64);
        let calls: Calls = Arc::new(Mutex::new(Vec::new()));
        let backend: Arc<dyn ThrottleBackend> = Arc::new(RecordingBackend {
            inner: InMemoryThrottleBackend::with_clock(clock),
            fail: scenario["backend_fails"].as_bool().unwrap_or(false),
            calls: Arc::clone(&calls),
        });
        let deliveries: Deliveries = Arc::new(Mutex::new(Vec::new()));
        let channel: Arc<dyn AlertChannel> = Arc::new(RecordingChannel {
            fail: scenario["channel_fails"].as_bool().unwrap_or(false),
            deliveries: Arc::clone(&deliveries),
        });
        let recipients: Vec<String> = if scenario["recipients"].is_array() {
            strings(&scenario["recipients"])
        } else {
            vec![
                "ops@example.com".to_owned(),
                "ops@example.com".to_owned(),
                " dev@example.com ".to_owned(),
            ]
        };
        let notifier: AlertNotifier = AlertNotifier::new(
            channel,
            static_recipients(&recipients),
            options(&scenario["config"], backend),
        )
        .expect("valid");
        let mut results: Vec<Value> = Vec::new();
        for step in scenario["steps"].as_array().expect("steps") {
            if step[0] == "advance" {
                now.fetch_add(step[1].as_u64().expect("seconds"), Ordering::SeqCst);
                results.push(Value::Null);
            } else {
                let delivered: bool =
                    runtime.block_on(notifier.notify(alert(&step[1], occurred_at())));
                results.push(json!(delivered));
            }
        }
        assert_eq!(json!(results), scenario["results"], "{name}: results");
        assert_eq!(
            json!(*calls.lock().expect("lock")),
            scenario["calls"],
            "{name}: backend calls"
        );
        assert_eq!(
            json!(*deliveries.lock().expect("lock")),
            scenario["deliveries"],
            "{name}: deliveries"
        );
    }
}

#[test]
fn invalid_notifier_configs_match() {
    for case in fixtures()["notifier"]["invalid"].as_array().expect("cases") {
        let config: &Value = &case["config"];
        if config
            .as_object()
            .expect("config")
            .values()
            .any(|value| value.as_i64() < Some(0))
        {
            continue;
        }
        let mut options: AlertNotifierOptions = AlertNotifierOptions::default();
        if let Some(window) = config["window_seconds"].as_u64() {
            options.window_seconds = window;
        }
        if let Some(max) = config["max_per_window"].as_u64() {
            options.max_per_window = max;
        }
        let error: Option<String> = AlertNotifier::new(
            Arc::new(RecordingChannel {
                fail: false,
                deliveries: Arc::new(Mutex::new(Vec::new())),
            }),
            static_recipients::<&str>(&[]),
            options,
        )
        .err()
        .map(|AlertConfigError(message)| message);
        assert_eq!(json!(error), case["error"], "{config}");
    }
}

#[test]
fn static_recipients_match() {
    let runtime: tokio::runtime::Runtime = runtime();
    for case in fixtures()["recipients"].as_array().expect("cases") {
        let emails: Vec<String> = strings(&case["emails"]);
        let answered: Vec<String> = runtime
            .block_on(static_recipients(&emails)())
            .expect("answers");
        assert_eq!(json!(answered), case["expected"], "{emails:?}");
    }
}

fn without_links(text: &str) -> String {
    text.lines()
        .filter(|line| !line.starts_with("    For further information visit"))
        .collect::<Vec<&str>>()
        .join("\n")
}

#[test]
fn alert_settings_match() {
    for case in fixtures()["settings"].as_array().expect("cases") {
        let env: IndexMap<String, String> = case["env"]
            .as_object()
            .expect("env")
            .iter()
            .map(|(key, value)| (key.clone(), value.as_str().expect("string").to_owned()))
            .collect();
        let actual: Value = match AlertSettings::load_from(SettingsSources::new().with_envs(env)) {
            Ok(settings) => {
                let kwargs = settings.alert_kwargs();
                json!({
                    "env": case["env"],
                    "ok": settings.model_dump(),
                    "alert_kwargs": {
                        "enabled": kwargs.enabled,
                        "window_seconds": kwargs.window_seconds,
                        "max_per_window": kwargs.max_per_window,
                    },
                    "email_alert_kwargs": {"subject_prefix": settings.email_alert_kwargs().subject_prefix},
                    "disabled_integrations": settings.disabled_integrations(),
                })
            }
            Err(error) => match &error {
                SettingsError::Validation { errors, .. } => {
                    json!({"env": case["env"], "errors": errors, "str": error.to_string()})
                }
                SettingsError::Source(message) => {
                    json!({"env": case["env"], "settings_error": message})
                }
            },
        };
        let mut expected: Value = case.clone();
        if let Some(text) = expected["str"].as_str() {
            expected["str"] = Value::from(without_links(text));
        }
        assert_eq!(actual, expected);
    }
}
