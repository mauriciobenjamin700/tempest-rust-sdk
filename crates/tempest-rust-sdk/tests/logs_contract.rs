//! Contract tests: the log reader and `make_logs_router` answer as the
//! Python ones.
//!
//! `tests/fixtures/logs.json` is recorded by
//! `scripts/python_logs_fixtures.py`. Every scenario starts from the same
//! log directory, written here from the fixture's `files` (text and
//! modification time).
#![cfg(feature = "api")]

use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, UNIX_EPOCH};

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{Method, Request};
use axum::response::Response;
use chrono::{DateTime, Utc};
use serde_json::{Map, Value, json};
use tempest_rust_sdk::api::{
    ExceptionHandlerOptions, LogsRouterOptions, make_logs_router, register_exception_handlers,
    route_dependency,
};
use tempest_rust_sdk::{
    ForbiddenException, LogSource, ReadLogEntriesOptions, RenderMarkdownOptions, read_log_entries,
    render_entries_json, render_entries_markdown, resolve_log_files, rotated_log_files,
};
use tower::ServiceExt;

const FIXTURES: &str = include_str!("fixtures/logs.json");

static DIRECTORIES: AtomicU32 = AtomicU32::new(0);

fn fixtures() -> Value {
    serde_json::from_str(FIXTURES).expect("valid JSON")
}

/// A fresh directory holding the fixture's files.
fn log_directory(files: &Value) -> PathBuf {
    let directory: PathBuf = std::env::temp_dir().join(format!(
        "trs-logs-{}-{}",
        std::process::id(),
        DIRECTORIES.fetch_add(1, Ordering::SeqCst)
    ));
    let _ = fs::remove_dir_all(&directory);
    fs::create_dir_all(&directory).expect("creates");
    for (name, spec) in files.as_object().expect("files") {
        let path: PathBuf = directory.join(name);
        fs::write(&path, spec["text"].as_str().expect("text")).expect("writes");
        let mtime = UNIX_EPOCH + Duration::from_secs(spec["mtime"].as_u64().expect("mtime"));
        File::options()
            .write(true)
            .open(&path)
            .expect("opens")
            .set_modified(mtime)
            .expect("sets mtime");
    }
    directory
}

fn listing(directory: &Path) -> Value {
    let mut entries: Vec<(String, u64)> = fs::read_dir(directory)
        .expect("lists")
        .map(|entry| {
            let entry = entry.expect("entry");
            (
                entry.file_name().into_string().expect("utf-8"),
                entry.metadata().expect("metadata").len(),
            )
        })
        .collect();
    entries.sort();
    Value::Array(
        entries
            .into_iter()
            .map(|(name, size)| json!([name, size]))
            .collect(),
    )
}

fn names(paths: &[PathBuf]) -> Value {
    Value::Array(
        paths
            .iter()
            .map(|path| Value::from(path.file_name().expect("name").to_str().expect("utf-8")))
            .collect(),
    )
}

fn source(name: &str) -> LogSource {
    [
        ("all", LogSource::All),
        ("debug", LogSource::Debug),
        ("info", LogSource::Info),
        ("warning", LogSource::Warning),
        ("error", LogSource::Error),
        ("critical", LogSource::Critical),
        ("500", LogSource::Http500),
    ]
    .into_iter()
    .find(|(candidate, _)| *candidate == name)
    .map(|(_, source)| source)
    .expect("source")
}

fn entries_value(entries: &[Map<String, Value>]) -> Value {
    Value::Array(entries.iter().cloned().map(Value::Object).collect())
}

fn instant(value: &Value) -> Option<DateTime<Utc>> {
    value.as_str().map(|text| {
        DateTime::parse_from_rfc3339(text)
            .expect("rfc3339")
            .with_timezone(&Utc)
    })
}

#[test]
fn the_functions_match_python() {
    let fixtures: Value = fixtures();
    let directory: PathBuf = log_directory(&fixtures["files"]);
    let recorded: &Value = &fixtures["functions"];
    for (name, expected) in recorded["rotated"].as_object().expect("rotated") {
        assert_eq!(
            names(&rotated_log_files(&directory.join(name))),
            *expected,
            "{name}"
        );
    }
    assert_eq!(
        names(&rotated_log_files(&directory.join("nope").join("info.log"))),
        recorded["rotated_missing_directory"]
    );
    for (name, expected) in recorded["resolve"].as_object().expect("resolve") {
        let read: Vec<PathBuf> = resolve_log_files(&directory, source(name), false).expect("set");
        let clear: Vec<PathBuf> = resolve_log_files(&directory, source(name), true).expect("set");
        assert_eq!(
            json!({"read": names(&read), "clear": names(&clear)}),
            *expected,
            "{name}"
        );
    }
    for read in recorded["reads"].as_array().expect("reads") {
        let options: &Value = &read["options"];
        let result = read_log_entries(
            &directory,
            source(read["source"].as_str().expect("source")),
            &ReadLogEntriesOptions {
                q: options["q"].as_str().map(str::to_owned),
                start: instant(&options["start"]),
                end: instant(&options["end"]),
                max_records_per_file: options["max_records_per_file"]
                    .as_u64()
                    .map_or(tempest_rust_sdk::DEFAULT_MAX_RECORDS_PER_FILE, |cap| {
                        usize::try_from(cap).expect("fits")
                    }),
            },
        )
        .expect("reads");
        assert_eq!(entries_value(&result.entries), read["entries"], "{options}");
        assert_eq!(
            Value::from(result.truncated),
            read["truncated"],
            "{options}"
        );
    }
    let unset = read_log_entries(
        Path::new(""),
        LogSource::All,
        &ReadLogEntriesOptions::default(),
    )
    .expect("reads");
    assert_eq!(entries_value(&unset.entries), recorded["unset_read"]);
    let errors = read_log_entries(
        &directory,
        LogSource::Error,
        &ReadLogEntriesOptions::default(),
    )
    .expect("reads")
    .entries;
    let markdown: String = render_entries_markdown(
        &errors,
        &RenderMarkdownOptions {
            source: "error".to_owned(),
            query: Some("boom".to_owned()),
            truncated_from: Some(10),
        },
    );
    assert_eq!(markdown, recorded["markdown"].as_str().expect("markdown"));
    let warnings = read_log_entries(
        &directory,
        LogSource::Warning,
        &ReadLogEntriesOptions::default(),
    )
    .expect("reads")
    .entries;
    assert_eq!(
        render_entries_markdown(&warnings, &RenderMarkdownOptions::default()),
        recorded["markdown_plain"].as_str().expect("markdown")
    );
    assert_eq!(
        render_entries_markdown(
            &[],
            &RenderMarkdownOptions {
                query: Some(String::new()),
                ..RenderMarkdownOptions::default()
            }
        ),
        recorded["markdown_empty"].as_str().expect("markdown")
    );
    assert_eq!(
        render_entries_json(&errors),
        recorded["json"].as_str().expect("json")
    );
    assert_eq!(
        render_entries_json(&[]),
        recorded["json_empty"].as_str().expect("json")
    );
    fs::remove_dir_all(&directory).expect("cleans");
}

#[test]
fn refused_routers_match_python() {
    let fixtures: Value = fixtures();
    for case in fixtures["construction"].as_array().expect("construction") {
        let kwargs: &Value = &case["kwargs"];
        let text = |key: &str, fallback: &str| kwargs[key].as_str().unwrap_or(fallback).to_owned();
        let defaults: LogsRouterOptions = LogsRouterOptions::default();
        let options: LogsRouterOptions = LogsRouterOptions {
            log_dir: PathBuf::from(text("log_dir", "logs")),
            token_secret: text("token_secret", ""),
            allow_unauthenticated: kwargs["allow_unauthenticated"].as_bool().unwrap_or(false),
            prefix: text("prefix", &defaults.prefix),
            header_name: text("header_name", &defaults.header_name),
            ..defaults
        };
        let refused = make_logs_router(options).expect_err("refused");
        assert_eq!(
            refused.to_string(),
            case["error"].as_str().expect("error"),
            "{kwargs}"
        );
    }
}

fn router(directory: &Path, config: &Value) -> Router {
    let defaults: LogsRouterOptions = LogsRouterOptions::default();
    let dependencies = if config["dependencies"].as_bool() == Some(true) {
        vec![route_dependency(|parts| {
            let admin: bool = parts
                .headers
                .get("x-role")
                .is_some_and(|role| role == "admin");
            async move {
                if admin {
                    Ok(())
                } else {
                    Err(ForbiddenException::default().into())
                }
            }
        })]
    } else {
        Vec::new()
    };
    let options: LogsRouterOptions = LogsRouterOptions {
        log_dir: directory.to_path_buf(),
        token_secret: config["token_secret"].as_str().unwrap_or("").to_owned(),
        allow_unauthenticated: config["allow_unauthenticated"].as_bool().unwrap_or(false),
        dependencies,
        prefix: config["prefix"]
            .as_str()
            .unwrap_or(&defaults.prefix)
            .to_owned(),
        header_name: config["header_name"]
            .as_str()
            .unwrap_or(&defaults.header_name)
            .to_owned(),
        default_page_size: config["default_page_size"]
            .as_i64()
            .unwrap_or(defaults.default_page_size),
        max_page_size: config["max_page_size"]
            .as_i64()
            .unwrap_or(defaults.max_page_size),
        max_records_per_file: config["max_records_per_file"]
            .as_u64()
            .map_or(defaults.max_records_per_file, |cap| {
                usize::try_from(cap).expect("fits")
            }),
    };
    register_exception_handlers(
        make_logs_router(options).expect("builds"),
        ExceptionHandlerOptions::default(),
    )
}

async fn send(app: &Router, request: &Value) -> Value {
    let mut builder = Request::builder()
        .method(
            Method::from_bytes(request["method"].as_str().expect("method").as_bytes())
                .expect("method"),
        )
        .uri(request["url"].as_str().expect("url"));
    for (name, value) in request["headers"].as_object().expect("headers") {
        builder = builder.header(name, value.as_str().expect("header"));
    }
    let response: Response = app
        .clone()
        .oneshot(builder.body(Body::empty()).expect("request"))
        .await
        .expect("infallible");
    let header = |name: &str| {
        response
            .headers()
            .get(name)
            .map(|value| value.to_str().expect("ascii").to_owned())
    };
    let (status, content_type, cache_control) = (
        response.status().as_u16(),
        header("content-type"),
        header("cache-control"),
    );
    let body: Vec<u8> = to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("body")
        .to_vec();
    json!({
        "status": status,
        "content_type": content_type,
        "cache_control": cache_control,
        "body": String::from_utf8(body).expect("utf-8"),
    })
}

#[tokio::test]
async fn every_request_matches_python() {
    let fixtures: Value = fixtures();
    let configs: [(&str, Value); 4] = [
        (
            "token",
            json!({"token_secret": "  s3cret ", "default_page_size": 2, "max_page_size": 3}),
        ),
        ("dependency", json!({"dependencies": true})),
        (
            "both",
            json!({"token_secret": "s3cret", "dependencies": true, "prefix": "/ops/logs", "header_name": "X-Ops"}),
        ),
        (
            "open",
            json!({"allow_unauthenticated": true, "max_records_per_file": 2}),
        ),
    ];
    for (name, config) in &configs {
        let directory: PathBuf = log_directory(&fixtures["files"]);
        let app: Router = router(&directory, config);
        for expected in fixtures["routers"][name].as_array().expect("requests") {
            let mut actual: Value = send(&app, expected).await;
            if expected["method"] == "DELETE" {
                actual["listing"] = listing(&directory);
            }
            let mut wanted: Map<String, Value> = expected.as_object().expect("object").clone();
            for key in ["method", "url", "headers"] {
                wanted.remove(key);
            }
            assert_eq!(
                actual,
                Value::Object(wanted),
                "{name} {} {}",
                expected["method"],
                expected["url"]
            );
        }
        fs::remove_dir_all(&directory).expect("cleans");
    }
}

/// D11: one line Python answers `500` for (`ValidationError`, `TypeError`,
/// `UnicodeDecodeError`) is skipped here, as a malformed line is.
#[tokio::test]
async fn lines_python_answers_500_for_are_skipped() {
    let directory: PathBuf = log_directory(&json!({
        "info.log": {"mtime": 1_780_000_000_u64, "text": concat!(
            "{\"timestamp\":\"2026-05-31T10:00:00Z\",\"level\":\"INFO\",\"message\":\"no logger\"}\n",
            "{\"timestamp\":\"2026-05-31T10:01:00Z\",\"level\":20,\"logger\":\"app\",\"message\":\"int level\"}\n",
            "{\"timestamp\":\"2026-05-31T10:02:00\",\"level\":\"INFO\",\"logger\":\"app\",\"message\":\"naive\"}\n",
            "{\"timestamp\":\"2026-05-31T10:03:00Z\",\"level\":\"INFO\",\"logger\":\"app\",\"message\":\"kept\"}\n",
        )},
    }));
    let mut bytes: Vec<u8> = fs::read(directory.join("info.log")).expect("reads");
    bytes.extend_from_slice(b"{\"timestamp\":\"2026-05-31T10:04:00Z\",\"level\":\"INFO\",\"logger\":\"app\",\"message\":\"\xff\"}\n");
    fs::write(directory.join("info.log"), bytes).expect("writes");
    let app: Router = router(&directory, &json!({"allow_unauthenticated": true}));
    let answer: Value = send(
        &app,
        &json!({"method": "GET", "url": "/logs?source=info&start=2026-05-31T09:00:00Z", "headers": {}}),
    )
    .await;
    assert_eq!(answer["status"], 200);
    let body: Value = serde_json::from_str(answer["body"].as_str().expect("body")).expect("json");
    let messages: Vec<&str> = body["items"]
        .as_array()
        .expect("items")
        .iter()
        .map(|item| item["message"].as_str().expect("message"))
        .collect();
    assert_eq!(
        messages,
        ["kept", "naive"],
        "a naive timestamp is read as UTC"
    );
    assert_eq!(body["total"], 2);
    fs::remove_dir_all(&directory).expect("cleans");
}
