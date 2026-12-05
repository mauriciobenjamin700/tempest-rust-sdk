//! Contract tests: the `core` layer behaves as the Python one.
//!
//! `tests/fixtures/core.json` is recorded from the Python SDK by
//! `scripts/python_core_fixtures.py`: redaction, JSON log lines byte for
//! byte, size rotation, client IP and the access-log line of each request.

use std::collections::BTreeMap;
use std::fs;
use std::io::{self, Write};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};

use chrono::{DateTime, TimeZone, Utc};
use fancy_regex::Regex;
use serde_json::{Map, Value};
use tempest_rust_sdk::core::{
    JsonFormatter, LogLevel, LogRecord, LoggingOptions, RedactCapabilityUrlOptions,
    RedactionFilter, RedactionPolicy, RedactionPolicyOptions, configure_logging, format_timestamp,
    redact_capability_url, with_request_id,
};

const FIXTURES: &str = include_str!("fixtures/core.json");

fn fixtures() -> Value {
    serde_json::from_str(FIXTURES).expect("valid fixture JSON")
}

fn strings(value: Option<&Value>) -> Option<Vec<String>> {
    value.and_then(Value::as_array).map(|items| {
        items
            .iter()
            .map(|item| item.as_str().expect("string").to_owned())
            .collect()
    })
}

fn regexes(value: Option<&Value>) -> Option<Vec<Regex>> {
    strings(value).map(|patterns| {
        patterns
            .iter()
            .map(|pattern| Regex::new(pattern).expect("valid pattern"))
            .collect()
    })
}

fn policy(options: &Value) -> RedactionPolicy {
    let defaults: RedactionPolicyOptions = RedactionPolicyOptions::default();
    RedactionPolicy::new(RedactionPolicyOptions {
        keys: strings(options.get("keys")).unwrap_or(defaults.keys),
        extra_keys: strings(options.get("extra_keys")).unwrap_or_default(),
        exact_keys: strings(options.get("exact_keys")).unwrap_or_default(),
        patterns: regexes(options.get("patterns")).unwrap_or(defaults.patterns),
        extra_patterns: regexes(options.get("extra_patterns")).unwrap_or_default(),
        replacement: options
            .get("replacement")
            .and_then(Value::as_str)
            .map_or(defaults.replacement, ToOwned::to_owned),
    })
}

fn policies(fixtures: &Value) -> BTreeMap<String, RedactionPolicy> {
    fixtures["redaction"]["policies"]
        .as_object()
        .expect("policies")
        .iter()
        .map(|(name, options)| (name.clone(), policy(options)))
        .collect()
}

#[test]
fn capability_urls_are_redacted_as_in_python() {
    let fixtures: Value = fixtures();
    let cases: &Vec<Value> = fixtures["redaction"]["capability_url"]
        .as_array()
        .expect("cases");
    for case in cases {
        let options: RedactCapabilityUrlOptions = case["replacement"].as_str().map_or_else(
            RedactCapabilityUrlOptions::default,
            |replacement| RedactCapabilityUrlOptions {
                replacement: replacement.to_owned(),
            },
        );
        let value: &str = case["value"].as_str().expect("value");
        assert_eq!(
            redact_capability_url(value, &options),
            case["expected"].as_str().expect("expected"),
            "{value}"
        );
    }
    assert!(cases.len() >= 20);
}

#[test]
fn text_is_redacted_as_in_python() {
    let fixtures: Value = fixtures();
    let policies: BTreeMap<String, RedactionPolicy> = policies(&fixtures);
    let cases: &Vec<Value> = fixtures["redaction"]["text"].as_array().expect("cases");
    for case in cases {
        let name: &str = case["policy"].as_str().expect("policy");
        let text: &str = case["text"].as_str().expect("text");
        assert_eq!(
            policies[name].redact_text(text),
            case["expected"].as_str().expect("expected"),
            "policy {name}: {text:?}"
        );
    }
    assert!(cases.len() >= 200);
}

#[test]
fn sensitive_keys_match_python() {
    let fixtures: Value = fixtures();
    let policies: BTreeMap<String, RedactionPolicy> = policies(&fixtures);
    for case in fixtures["redaction"]["keys"].as_array().expect("cases") {
        let name: &str = case["policy"].as_str().expect("policy");
        let key: &str = case["key"].as_str().expect("key");
        assert_eq!(
            policies[name].is_sensitive_key(key),
            case["expected"].as_bool().expect("expected"),
            "policy {name}: {key}"
        );
    }
}

#[test]
fn values_are_redacted_as_in_python() {
    let fixtures: Value = fixtures();
    let policies: BTreeMap<String, RedactionPolicy> = policies(&fixtures);
    for case in fixtures["redaction"]["values"].as_array().expect("cases") {
        let name: &str = case["policy"].as_str().expect("policy");
        assert_eq!(
            policies[name].redact_value(&case["value"]),
            case["expected"],
            "policy {name}: {}",
            case["value"]
        );
    }
    for case in fixtures["redaction"]["in_place"].as_array().expect("cases") {
        let name: &str = case["policy"].as_str().expect("policy");
        let mut value: Value = case["value"].clone();
        policies[name].redact_in_place(&mut value);
        assert_eq!(value, case["expected"], "policy {name}: {}", case["value"]);
    }
}

fn created(seconds: f64) -> DateTime<Utc> {
    let rendered: String = format!("{seconds:.9}");
    let (whole, fraction) = rendered.split_once('.').expect("fixed point");
    Utc.timestamp_opt(
        whole.parse::<i64>().expect("seconds"),
        fraction.parse::<u32>().expect("nanos"),
    )
    .single()
    .expect("valid timestamp")
}

fn level(name: &str) -> LogLevel {
    match name {
        "DEBUG" => LogLevel::Debug,
        "INFO" => LogLevel::Info,
        "WARNING" => LogLevel::Warning,
        "ERROR" => LogLevel::Error,
        "CRITICAL" => LogLevel::Critical,
        other => panic!("unknown level {other}"),
    }
}

fn pairs(value: &Value) -> Map<String, Value> {
    value
        .as_array()
        .expect("pairs")
        .iter()
        .map(|pair| (pair[0].as_str().expect("key").to_owned(), pair[1].clone()))
        .collect()
}

#[test]
fn redaction_filter_rewrites_the_record_as_in_python() {
    let fixtures: Value = fixtures();
    for case in fixtures["redaction"]["filter"].as_array().expect("cases") {
        let mut record: LogRecord = LogRecord {
            created: Utc::now(),
            level: LogLevel::Info,
            logger: "svc".to_owned(),
            message: case["message"].as_str().expect("message").to_owned(),
            fields: case["extra"].as_object().expect("extra").clone(),
        };
        assert!(RedactionFilter::default().filter(&mut record));
        assert_eq!(
            record.message,
            case["expected_message"].as_str().expect("message")
        );
        assert_eq!(
            Value::Object(record.fields),
            case["expected_extra"],
            "{}",
            case["message"]
        );
    }
}

#[test]
fn timestamps_render_as_python_isoformat() {
    let fixtures: Value = fixtures();
    for case in fixtures["formatter"]["timestamps"]
        .as_array()
        .expect("cases")
    {
        let seconds: f64 = case["created"].as_f64().expect("created");
        assert_eq!(
            format_timestamp(created(seconds)),
            case["expected"].as_str().expect("expected"),
            "{seconds}"
        );
    }
}

#[tokio::test]
async fn json_lines_are_byte_identical_to_python() {
    let fixtures: Value = fixtures();
    let cases: &Vec<Value> = fixtures["formatter"]["lines"].as_array().expect("cases");
    for case in cases {
        let record: LogRecord = LogRecord {
            created: created(1_700_000_000.5),
            level: level(case["levelname"].as_str().expect("level")),
            logger: case["name"].as_str().expect("name").to_owned(),
            message: case["msg"].as_str().expect("msg").to_owned(),
            fields: pairs(&case["extra"]),
        };
        let line: String = match case["request_id"].as_str() {
            Some(id) => {
                with_request_id(id.to_owned(), async {
                    JsonFormatter::default().format(&record)
                })
                .await
            }
            None => JsonFormatter::default().format(&record),
        };
        assert_eq!(line, case["expected"].as_str().expect("expected"));
    }
    assert_eq!(cases.len(), 10);
}

#[cfg(feature = "api")]
#[test]
fn client_ips_resolve_as_in_python() {
    use std::net::SocketAddr;

    use axum::extract::ConnectInfo;
    use axum::http::{HeaderMap, HeaderName, HeaderValue};
    use tempest_rust_sdk::api::{get_client_ip_from_scope, parse_client_ip};

    let fixtures: Value = fixtures();
    for case in fixtures["client_ip"]["parse"].as_array().expect("cases") {
        let value: &str = case["value"].as_str().expect("value");
        assert_eq!(
            parse_client_ip(value).as_deref(),
            case["expected"].as_str(),
            "{value:?}"
        );
    }
    for case in fixtures["client_ip"]["scope"].as_array().expect("cases") {
        let mut headers: HeaderMap = HeaderMap::new();
        for pair in case["headers"].as_array().expect("headers") {
            let name: HeaderName =
                HeaderName::from_bytes(pair[0].as_str().expect("name").as_bytes()).expect("name");
            let bytes: Vec<u8> = pair[1]
                .as_str()
                .expect("value")
                .chars()
                .map(|character| u8::try_from(u32::from(character)).expect("latin-1"))
                .collect();
            headers.append(name, HeaderValue::from_bytes(&bytes).expect("value"));
        }
        let mut extensions: axum::http::Extensions = axum::http::Extensions::new();
        if let Some(client) = case["client"].as_array() {
            let address: SocketAddr = format!(
                "{}:{}",
                client[0].as_str().expect("host"),
                client[1].as_u64().expect("port")
            )
            .parse()
            .expect("socket address");
            extensions.insert(ConnectInfo(address));
        }
        assert_eq!(
            get_client_ip_from_scope(&headers, &extensions, case["trusted"].as_str()),
            case["expected"].as_str().expect("expected"),
            "{case}"
        );
    }
}

/// The substitutions `normalize_line` of the fixture script applies, so the
/// values that change per run compare equal.
fn normalize_line(line: &str) -> String {
    let rules: [(&str, &str); 4] = [
        (
            r#""request_id": "[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[0-9a-f]{4}-[0-9a-f]{12}""#,
            r#""request_id": "<uuid4>""#,
        ),
        (r#""timestamp": "[^"]*""#, r#""timestamp": "<timestamp>""#),
        (
            r#""duration_ms": [0-9.e+-]+"#,
            r#""duration_ms": "<duration>""#,
        ),
        (r#" [0-9]+\.[0-9]ms""#, r#" <duration>ms""#),
    ];
    let mut normalized: String = line.to_owned();
    for (pattern, replacement) in rules {
        normalized = Regex::new(pattern)
            .expect("valid pattern")
            .replace_all(&normalized, fancy_regex::NoExpand(replacement))
            .into_owned();
    }
    normalized
}

fn rotate(scenario: &Value) {
    let directory: PathBuf =
        std::env::temp_dir().join(format!("tempest-rotation-{}", uuid::Uuid::new_v4()));
    configure_logging(LoggingOptions {
        level: LogLevel::Debug,
        logger_name: Some("rotation.probe".to_owned()),
        stdout: false,
        log_dir: Some(directory.clone()),
        max_bytes: scenario["max_bytes"].as_u64().expect("max_bytes"),
        backup_count: u32::try_from(scenario["backup_count"].as_u64().expect("count"))
            .expect("count"),
        ..LoggingOptions::default()
    })
    .expect("configured");
    for message in scenario["messages"].as_array().expect("messages") {
        tracing::info!(target: "rotation.probe", "{}", message.as_str().expect("message"));
    }
    tracing::error!(target: "rotation.probe", http_500 = true, "boom");
    tracing::warn!(target: "rotation.probe", "careful");
    let mut files: Map<String, Value> = Map::new();
    let mut names: Vec<String> = fs::read_dir(&directory)
        .expect("log dir")
        .map(|entry| {
            entry
                .expect("entry")
                .file_name()
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    names.sort();
    for name in names {
        let lines: Vec<Value> = fs::read_to_string(directory.join(&name))
            .expect("log file")
            .lines()
            .map(|line| Value::String(normalize_line(line)))
            .collect();
        files.insert(name, Value::Array(lines));
    }
    assert_eq!(
        Value::Object(files),
        scenario["files"],
        "{}",
        scenario["max_bytes"]
    );
    let _ = fs::remove_dir_all(&directory);
}

#[test]
fn size_rotation_matches_python() {
    let fixtures: Value = fixtures();
    let scenarios: &Vec<Value> = fixtures["rotation"].as_array().expect("scenarios");
    for scenario in scenarios {
        rotate(scenario);
    }
    assert_eq!(scenarios.len(), 4);
}

/// A writer that appends to a shared buffer, for capturing log lines.
#[derive(Clone, Default)]
struct Capture(Arc<Mutex<Vec<u8>>>);

impl Capture {
    /// Every captured line.
    fn lines(&self) -> Vec<String> {
        String::from_utf8(
            self.0
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone(),
        )
        .expect("UTF-8 log")
        .lines()
        .map(ToOwned::to_owned)
        .collect()
    }
}

impl Write for Capture {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[test]
fn a_tracing_event_becomes_the_python_line() {
    use tracing_subscriber::Registry;
    use tracing_subscriber::layer::SubscriberExt;

    let capture: Capture = Capture::default();
    let writer: Capture = capture.clone();
    let subscriber =
        Registry::default().with(JsonFormatter::default().layer(move || writer.clone()));
    tracing::subscriber::with_default(subscriber, || {
        tracing::warn!(target: "svc.orders", order_id = 7, price = 1e-05, "created {}", "now");
    });
    assert_eq!(
        capture.lines().iter().map(|line| normalize_line(line)).collect::<Vec<String>>(),
        vec![
            r#"{"timestamp": "<timestamp>", "level": "WARNING", "logger": "svc.orders", "message": "created now", "order_id": 7, "price": 1e-05}"#
                .to_owned()
        ]
    );
}

/// D11: the replacement is literal. Python feeds it to `re.sub` as a
/// template, so `\o/` raises `PatternError` and `$1` stays `$1` only by luck.
#[test]
fn the_replacement_is_written_literally() {
    for replacement in [r"\o/", "$1", r"x\ny"] {
        let policy: RedactionPolicy = RedactionPolicy::new(RedactionPolicyOptions {
            replacement: replacement.to_owned(),
            ..RedactionPolicyOptions::default()
        });
        assert_eq!(
            policy.redact_text("mail a@b.com password=1"),
            format!("mail {replacement} password={replacement}")
        );
        let options: RedactCapabilityUrlOptions = RedactCapabilityUrlOptions {
            replacement: replacement.to_owned(),
        };
        assert_eq!(
            redact_capability_url("/activate/abc?token=1", &options),
            format!("/activate/{replacement}?token={replacement}")
        );
    }
}

/// D11: a pattern that gives up at match time hides the whole text, where
/// Python would keep backtracking.
#[test]
fn a_pattern_that_gives_up_fails_closed() {
    let pattern: Regex = fancy_regex::RegexBuilder::new(r"(?<=x)(a|a)+b")
        .backtrack_limit(1)
        .build()
        .expect("valid pattern");
    let policy: RedactionPolicy = RedactionPolicy::new(RedactionPolicyOptions {
        patterns: vec![pattern],
        ..RedactionPolicyOptions::default()
    });
    assert_eq!(policy.redact_text("xaaaaaaaaaaaaaaaaaaaac"), "[REDACTED]");
}

#[cfg(feature = "api")]
mod access_log {
    use std::net::SocketAddr;
    use std::sync::Arc;

    use axum::Router;
    use axum::body::Body;
    use axum::extract::{ConnectInfo, Request};
    use axum::http::{HeaderName, StatusCode};
    use axum::response::{Json, Response};
    use axum::routing::get;
    use serde_json::{Value, json};
    use tempest_rust_sdk::api::{AccessLogMiddleware, AccessLogOptions, RequestIdMiddleware};
    use tempest_rust_sdk::core::JsonFormatter;
    use tower::ServiceExt;
    use tracing::Level;
    use tracing_subscriber::Registry;
    use tracing_subscriber::layer::SubscriberExt;

    use super::{Capture, fixtures, normalize_line};

    async fn ok() -> Json<Value> {
        Json(json!({"status": "ok"}))
    }

    #[allow(clippy::unused_async)]
    async fn boom() -> Response {
        panic!("no")
    }

    async fn unavailable() -> StatusCode {
        StatusCode::SERVICE_UNAVAILABLE
    }

    fn level(value: &Value) -> Level {
        match value.as_u64() {
            Some(10) => Level::DEBUG,
            Some(30) => Level::WARN,
            Some(40) => Level::ERROR,
            None | Some(_) => Level::INFO,
        }
    }

    fn strings(value: &Value) -> Vec<String> {
        value.as_array().map_or_else(Vec::new, |items| {
            items
                .iter()
                .map(|item| item.as_str().expect("string").to_owned())
                .collect()
        })
    }

    fn options(variant: &Value) -> AccessLogOptions {
        let options: &Value = &variant["options"];
        let defaults: AccessLogOptions = AccessLogOptions::default();
        AccessLogOptions {
            logger_name: options["logger_name"]
                .as_str()
                .map_or(defaults.logger_name, ToOwned::to_owned),
            level: level(&options["level"]),
            exempt_paths: strings(&options["exempt_paths"]),
            exempt_prefixes: strings(&options["exempt_prefixes"]),
            redact: (options["redact"] == "digits").then(|| {
                let redact: tempest_rust_sdk::api::Redactor = Arc::new(|value: &str| {
                    value
                        .chars()
                        .map(|character| {
                            if character.is_ascii_digit() {
                                '#'
                            } else {
                                character
                            }
                        })
                        .collect()
                });
                redact
            }),
            trusted_ip_header: options["trusted_ip_header"].as_str().map(ToOwned::to_owned),
            request_id_header: options["request_id_header"]
                .as_str()
                .map_or(defaults.request_id_header, ToOwned::to_owned),
            redact_capability_urls: options["redact_capability_urls"].as_bool().unwrap_or(true),
            include_layer_timings: options["include_layer_timings"].as_bool().unwrap_or(false),
        }
    }

    fn app(variant: &Value) -> Router {
        let routes: Router = Router::new()
            .route("/items/{*item_id}", get(ok))
            .route("/health", get(ok))
            .route("/api/sse/stream", get(ok))
            .route("/unavailable", get(unavailable));
        let header: String = variant["request_id_header"]
            .as_str()
            .unwrap_or("x-request-id")
            .to_ascii_lowercase();
        let request_id: RequestIdMiddleware =
            RequestIdMiddleware::with_header(HeaderName::try_from(header).expect("header"));
        let access: AccessLogMiddleware = AccessLogMiddleware::new(options(variant));
        if variant["order"] == "inner" {
            routes.layer(access).layer(request_id)
        } else {
            routes.layer(request_id).layer(access)
        }
    }

    #[tokio::test]
    async fn every_request_logs_the_python_line() {
        let fixtures: Value = fixtures();
        let peer: SocketAddr = format!(
            "{}:{}",
            fixtures["peer"][0].as_str().expect("host"),
            fixtures["peer"][1]
        )
        .parse()
        .expect("peer");
        let requests: &Vec<Value> = fixtures["access_log"].as_array().expect("requests");
        for case in requests {
            let capture: Capture = Capture::default();
            let writer: Capture = capture.clone();
            let subscriber =
                Registry::default().with(JsonFormatter::default().layer(move || writer.clone()));
            let _guard: tracing::subscriber::DefaultGuard =
                tracing::subscriber::set_default(subscriber);
            let variant: &Value = &fixtures["access_apps"][case["app"].as_str().expect("app")];
            let mut builder = Request::builder().uri(case["path"].as_str().expect("path"));
            if let Some(headers) = case["headers"].as_object() {
                for (name, value) in headers {
                    builder = builder.header(name, value.as_str().expect("header"));
                }
            }
            let mut request: Request = builder.body(Body::empty()).expect("request");
            request.extensions_mut().insert(ConnectInfo(peer));
            let response: Response = app(variant).oneshot(request).await.expect("response");
            assert_eq!(
                u64::from(response.status().as_u16()),
                case["status"].as_u64().expect("status"),
                "{case}"
            );
            let lines: Vec<String> = capture
                .lines()
                .iter()
                .map(|line| normalize_line(line))
                .collect();
            let expected: Vec<String> = case["lines"]
                .as_array()
                .expect("lines")
                .iter()
                .map(|line| line.as_str().expect("line").to_owned())
                .collect();
            assert_eq!(lines, expected, "{}", case["path"]);
        }
        assert_eq!(requests.len(), 18);
    }

    /// D11: Python never sees a `websocket` scope in this middleware; the
    /// upgrade request is skipped here for the same result.
    #[tokio::test]
    async fn a_websocket_upgrade_produces_no_line() {
        let capture: Capture = Capture::default();
        let writer: Capture = capture.clone();
        let subscriber =
            Registry::default().with(JsonFormatter::default().layer(move || writer.clone()));
        let _guard: tracing::subscriber::DefaultGuard =
            tracing::subscriber::set_default(subscriber);
        let app: Router = Router::new()
            .route("/ws", get(ok))
            .layer(AccessLogMiddleware::default());
        let request: Request = Request::builder()
            .uri("/ws")
            .header("upgrade", "WebSocket")
            .body(Body::empty())
            .expect("request");
        let response: Response = app.oneshot(request).await.expect("response");
        assert_eq!(response.status(), StatusCode::OK);
        assert!(capture.lines().is_empty());
    }

    /// D11: a panic is logged as `"error": "panic"` (Python writes the
    /// exception class name) and keeps unwinding.
    #[tokio::test]
    async fn a_panic_is_logged_as_500_and_resumed() {
        let capture: Capture = Capture::default();
        let writer: Capture = capture.clone();
        let subscriber =
            Registry::default().with(JsonFormatter::default().layer(move || writer.clone()));
        let _guard: tracing::subscriber::DefaultGuard =
            tracing::subscriber::set_default(subscriber);
        let app: Router = Router::new()
            .route("/boom", get(boom))
            .layer(AccessLogMiddleware::default());
        let request: Request = Request::builder()
            .uri("/boom")
            .body(Body::empty())
            .expect("request");
        let outcome: Result<
            Result<Response, std::convert::Infallible>,
            Box<dyn std::any::Any + Send>,
        > = tokio::spawn(app.oneshot(request))
            .await
            .map_err(tokio::task::JoinError::into_panic);
        assert!(outcome.is_err(), "the panic propagates");
        assert_eq!(
            capture.lines().iter().map(|line| normalize_line(line)).collect::<Vec<String>>(),
            vec![
                r#"{"timestamp": "<timestamp>", "level": "ERROR", "logger": "tempest.access", "message": "GET /boom 500 <duration>ms", "http_method": "GET", "http_path": "/boom", "http_query": "", "http_status": 500, "duration_ms": "<duration>", "client_ip": "unknown", "error": "panic"}"#
                    .to_owned()
            ]
        );
    }
}
