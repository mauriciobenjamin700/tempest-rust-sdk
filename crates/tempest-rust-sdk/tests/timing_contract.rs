//! Contract tests: `core::Timed` and the access-log `layers` summary log
//! what the Python `@timed` and `AccessLogMiddleware` log.
//!
//! `tests/fixtures/timing.json` is recorded by
//! `scripts/python_timing_fixtures.py` with a fixed clock: each case keeps
//! the exact elapsed float Python measured, which the Rust side records.

use std::io::{self, Write};
use std::sync::{Arc, Mutex, PoisonError};

use fancy_regex::Regex;
use serde_json::Value;
use tempest_rust_sdk::core::{JsonFormatter, Timed, with_layer_timings};
use tracing::Level;
use tracing_subscriber::Registry;
use tracing_subscriber::layer::SubscriberExt;

const FIXTURES: &str = include_str!("fixtures/timing.json");

#[derive(Clone, Default)]
struct Capture(Arc<Mutex<Vec<u8>>>);

impl Capture {
    fn lines(&self, rules: &[(&str, &str)]) -> Vec<String> {
        String::from_utf8(
            self.0
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone(),
        )
        .expect("UTF-8 log")
        .lines()
        .map(|line| {
            let mut normalized: String = line.to_owned();
            for (pattern, replacement) in rules {
                normalized = Regex::new(pattern)
                    .expect("valid pattern")
                    .replace_all(&normalized, fancy_regex::NoExpand(replacement))
                    .into_owned();
            }
            normalized
        })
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

const TIMESTAMP: (&str, &str) = (r#""timestamp": "[^"]*""#, r#""timestamp": "<timestamp>""#);

fn level(python: &Value) -> Level {
    match python.as_u64().expect("level") {
        10 => Level::DEBUG,
        20 => Level::INFO,
        30 => Level::WARN,
        40 => Level::ERROR,
        other => panic!("no level {other}"),
    }
}

fn timed(case: &Value) -> Timed {
    let options: &Value = &case["options"];
    let mut timed: Timed = Timed::new(case["layer"].as_str().expect("layer")).expect("layer");
    if let Some(threshold) = options["threshold_ms"].as_f64() {
        timed = timed.threshold_ms(threshold).expect("threshold");
    }
    if !options["level"].is_null() {
        timed = timed.level(level(&options["level"]));
    }
    if !options["error_level"].is_null() {
        timed = timed.error_level(level(&options["error_level"]));
    }
    if let Some(name) = options["logger_name"].as_str() {
        timed = timed.logger_name(name);
    }
    timed
}

#[tokio::test]
async fn every_timed_call_logs_the_python_line() {
    let fixtures: Value = serde_json::from_str(FIXTURES).expect("valid JSON");
    let cases: &Vec<Value> = fixtures["cases"].as_array().expect("cases");
    for case in cases {
        let capture: Capture = Capture::default();
        let writer: Capture = capture.clone();
        let subscriber =
            Registry::default().with(JsonFormatter::default().layer(move || writer.clone()));
        let _guard: tracing::subscriber::DefaultGuard =
            tracing::subscriber::set_default(subscriber);
        let elapsed_ms: f64 = case["timings"][0][1].as_f64().expect("elapsed");
        let timed: Timed = timed(case);
        let ((), timings) = with_layer_timings(async {
            timed.record(
                case["op"].as_str().expect("op"),
                elapsed_ms,
                case["error"].as_str(),
            );
        })
        .await;
        let expected: Vec<String> = case["lines"]
            .as_array()
            .expect("lines")
            .iter()
            .map(|line| line.as_str().expect("line").to_owned())
            .collect();
        assert_eq!(capture.lines(&[TIMESTAMP]), expected, "{}", case["name"]);
        assert_eq!(
            serde_json::to_value(&timings).expect("timings"),
            case["timings"],
            "{}",
            case["name"]
        );
    }
    assert_eq!(cases.len(), 7);
}

#[tokio::test]
async fn run_times_the_future_and_names_the_error() {
    #[derive(Debug)]
    struct ValueError;

    impl std::fmt::Display for ValueError {
        fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            formatter.write_str("boom")
        }
    }

    let capture: Capture = Capture::default();
    let writer: Capture = capture.clone();
    let subscriber =
        Registry::default().with(JsonFormatter::default().layer(move || writer.clone()));
    let _guard: tracing::subscriber::DefaultGuard = tracing::subscriber::set_default(subscriber);
    let timed: Timed = Timed::new("repository").expect("layer");
    let (result, timings) = with_layer_timings(async {
        timed
            .run("add", async { Err::<(), ValueError>(ValueError) })
            .await
    })
    .await;
    assert!(result.is_err());
    assert_eq!(timings[0].0, "repository");
    let lines: Vec<String> = capture.lines(&[
        TIMESTAMP,
        (r#""duration_ms": [0-9.e+-]+"#, r#""duration_ms": "<d>""#),
        (r" [0-9]+\.[0-9]ms", " <d>ms"),
    ]);
    assert_eq!(
        lines,
        vec![
            r#"{"timestamp": "<timestamp>", "level": "ERROR", "logger": "tempest.timing", "message": "repository.add error <d>ms", "layer": "repository", "op": "add", "duration_ms": "<d>", "outcome": "error", "error": "ValueError"}"#
                .to_owned()
        ]
    );
}

#[cfg(feature = "api")]
mod access_log {
    use axum::Router;
    use axum::body::Body;
    use axum::extract::{ConnectInfo, Request};
    use axum::routing::get;
    use serde_json::Value;
    use std::net::SocketAddr;
    use tempest_rust_sdk::api::{AccessLogMiddleware, AccessLogOptions};
    use tempest_rust_sdk::core::{JsonFormatter, record_layer_timing};
    use tower::ServiceExt;
    use tracing_subscriber::Registry;
    use tracing_subscriber::layer::SubscriberExt;

    use super::{Capture, FIXTURES, TIMESTAMP};

    #[tokio::test]
    async fn the_line_carries_the_python_layers_summary() {
        let fixtures: Value = serde_json::from_str(FIXTURES).expect("valid JSON");
        let calls: Vec<(String, f64)> =
            serde_json::from_value(fixtures["access"]["calls"].clone()).expect("calls");
        for (label, include) in [("with", true), ("without", false)] {
            let capture: Capture = Capture::default();
            let writer: Capture = capture.clone();
            let subscriber =
                Registry::default().with(JsonFormatter::default().layer(move || writer.clone()));
            let _guard: tracing::subscriber::DefaultGuard =
                tracing::subscriber::set_default(subscriber);
            let recorded: Vec<(String, f64)> = calls.clone();
            let app: Router = Router::new()
                .route(
                    "/work",
                    get(move || {
                        let recorded: Vec<(String, f64)> = recorded.clone();
                        async move {
                            for (layer, duration) in &recorded {
                                record_layer_timing(layer, *duration);
                            }
                            "ok"
                        }
                    }),
                )
                .layer(AccessLogMiddleware::new(AccessLogOptions {
                    include_layer_timings: include,
                    ..AccessLogOptions::default()
                }));
            let mut request: Request = Request::builder()
                .uri("/work")
                .body(Body::empty())
                .expect("request");
            let peer: SocketAddr = "10.0.0.1:5000".parse().expect("peer");
            request.extensions_mut().insert(ConnectInfo(peer));
            app.oneshot(request).await.expect("response");
            let expected: Vec<String> =
                serde_json::from_value(fixtures["access"]["lines"][label].clone()).expect("lines");
            assert_eq!(
                capture.lines(&[
                    TIMESTAMP,
                    (
                        r#""duration_ms": [0-9.e+-]+"#,
                        r#""duration_ms": "<duration>""#
                    ),
                    (r#" [0-9]+\.[0-9]ms""#, r#" <duration>ms""#),
                ]),
                expected,
                "{label}"
            );
        }
    }
}
