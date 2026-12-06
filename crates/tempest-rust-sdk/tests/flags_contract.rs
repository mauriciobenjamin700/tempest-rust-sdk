//! Contract tests: the feature flags answer as Python's
//! `tempest_fastapi_sdk.flags`, and the Redis backend leaves the same hash
//! behind.
//!
//! `tests/fixtures/flags.json` is recorded by
//! `scripts/python_flags_fixtures.py`: `coerce_flag` on raw values, backend
//! scenarios (memory, env, Redis, composite, failing) under a
//! `FeatureFlags` service with every answer, error and Redis dump, and
//! requests to routes gated by `make_flag_dependency`. Redis scenarios run
//! against the disposable Redis of `make test` (D27).

#![cfg(all(feature = "api", feature = "cache"))]

mod redis_support;

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, LazyLock};

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::extract::Request;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Json, Response};
use axum::routing::{get, post};
use serde_json::{Value, json};
use tempest_rust_sdk::api::{ExceptionHandlerOptions, register_exception_handlers};
use tempest_rust_sdk::cache::{AsyncRedisManager, redis};
use tempest_rust_sdk::flags::{
    CompositeFeatureFlagBackend, EnvFeatureFlagBackend, EnvFeatureFlagBackendOptions,
    FeatureFlagBackend, FeatureFlagError, FeatureFlags, FeatureFlagsOptions, FlagDependency,
    FlagDependencyOptions, FlagFuture, IsEnabledOptions, MemoryFeatureFlagBackend,
    RedisFeatureFlagBackend, RedisFeatureFlagBackendOptions, coerce_flag, make_flag_dependency,
};
use tower::ServiceExt;

use redis_support::{dump, flush, raw, redis_url};

const FIXTURES: &str = include_str!("fixtures/flags.json");

static FIXTURE: LazyLock<Value> =
    LazyLock::new(|| serde_json::from_str(FIXTURES).expect("valid JSON"));

const SCENARIO_DB: u8 = 1;
const UNCONNECTED_DB: u8 = 7;

struct FailingBackend;

fn down() -> FeatureFlagError {
    FeatureFlagError::Backend("backend down".into())
}

impl FeatureFlagBackend for FailingBackend {
    fn get<'a>(&'a self, _name: &'a str) -> FlagFuture<'a, Option<bool>> {
        Box::pin(async { Err(down()) })
    }

    fn set<'a>(&'a self, _name: &'a str, _enabled: bool) -> FlagFuture<'a, ()> {
        Box::pin(async { Err(down()) })
    }

    fn all(&self) -> FlagFuture<'_, BTreeMap<String, bool>> {
        Box::pin(async { Err(down()) })
    }
}

fn text(value: &Value) -> &str {
    value.as_str().expect("string")
}

fn build(
    spec: &Value,
    redis: &AsyncRedisManager,
    unconnected: &AsyncRedisManager,
) -> Arc<dyn FeatureFlagBackend> {
    match text(&spec["kind"]) {
        "memory" => Arc::new(MemoryFeatureFlagBackend::new(
            spec["initial"]
                .as_object()
                .expect("initial")
                .iter()
                .map(|(name, enabled)| (name.clone(), enabled.as_bool().expect("bool"))),
        )),
        "env" => {
            let environ: HashMap<String, String> = spec["environ"]
                .as_object()
                .expect("environ")
                .iter()
                .map(|(key, value)| (key.clone(), text(value).to_owned()))
                .collect();
            let mut options: EnvFeatureFlagBackendOptions = EnvFeatureFlagBackendOptions {
                environ: Some(environ),
                ..EnvFeatureFlagBackendOptions::default()
            };
            if let Some(prefix) = spec.get("prefix") {
                text(prefix).clone_into(&mut options.prefix);
            }
            Arc::new(EnvFeatureFlagBackend::new(options))
        }
        "redis" => {
            let mut options: RedisFeatureFlagBackendOptions =
                RedisFeatureFlagBackendOptions::default();
            if let Some(key) = spec.get("key") {
                text(key).clone_into(&mut options.key);
            }
            Arc::new(RedisFeatureFlagBackend::new(redis.client_proxy(), options))
        }
        "unconnected" => Arc::new(RedisFeatureFlagBackend::new(
            unconnected.client_proxy(),
            RedisFeatureFlagBackendOptions::default(),
        )),
        "failing" => Arc::new(FailingBackend),
        "composite" => Arc::new(CompositeFeatureFlagBackend::new(
            spec["layers"]
                .as_array()
                .expect("layers")
                .iter()
                .map(|layer| build(layer, redis, unconnected)),
        )),
        other => panic!("unknown backend {other}"),
    }
}

fn uses_redis(spec: &Value) -> bool {
    match text(&spec["kind"]) {
        "composite" => spec["layers"]
            .as_array()
            .expect("layers")
            .iter()
            .any(uses_redis),
        kind => kind == "redis",
    }
}

fn map_json(flags: BTreeMap<String, bool>) -> Value {
    Value::Object(
        flags
            .into_iter()
            .map(|(name, enabled)| (name, enabled.into()))
            .collect(),
    )
}

fn error_json(error: &FeatureFlagError) -> Value {
    match error {
        FeatureFlagError::ReadOnly(message) => {
            json!({"type": "NotImplementedError", "message": message})
        }
        FeatureFlagError::Backend(_) => json!({"type": "backend"}),
    }
}

async fn run(
    operation: &Value,
    backend: &Arc<dyn FeatureFlagBackend>,
    flags: &FeatureFlags,
) -> Result<Value, FeatureFlagError> {
    let name: &str = operation.get("name").map_or("", text);
    let enabled = || operation["enabled"].as_bool().expect("enabled");
    Ok(match text(&operation["op"]) {
        "get" => json!(backend.get(name).await?),
        "backend_set" => {
            backend.set(name, enabled()).await?;
            Value::Null
        }
        "is_enabled" => {
            let options: IsEnabledOptions = IsEnabledOptions {
                default: operation.get("default").and_then(Value::as_bool),
            };
            json!(flags.is_enabled(name, options).await?)
        }
        "enable" => {
            flags.enable(name).await?;
            Value::Null
        }
        "disable" => {
            flags.disable(name).await?;
            Value::Null
        }
        "set" => {
            flags.set(name, enabled()).await?;
            Value::Null
        }
        "raw_hset" => {
            let mut connection = raw(SCENARIO_DB).await;
            redis::cmd("HSET")
                .arg("feature_flags")
                .arg(text(&operation["field"]))
                .arg(text(&operation["value"]))
                .query_async::<()>(&mut connection)
                .await
                .expect("HSET");
            Value::Null
        }
        "all" => map_json(flags.all().await?),
        other => panic!("unknown operation {other}"),
    })
}

#[test]
fn coerce_flag_matches_python() {
    let cases: &Vec<Value> = FIXTURE["coerce"].as_array().expect("cases");
    assert_eq!(cases.len(), 32);
    for case in cases {
        let value: &str = text(&case["value"]);
        assert_eq!(
            coerce_flag(value),
            case["expected"].as_bool().expect("bool"),
            "{value:?}"
        );
    }
}

#[tokio::test]
async fn scenarios_match_python() {
    let scenarios: &Vec<Value> = FIXTURE["scenarios"].as_array().expect("scenarios");
    assert_eq!(scenarios.len(), 17);
    let unconnected: AsyncRedisManager = AsyncRedisManager::new(redis_url(UNCONNECTED_DB));
    let mut operations: usize = 0;
    for scenario in scenarios {
        let name: &str = text(&scenario["name"]);
        flush(SCENARIO_DB).await;
        let redis: AsyncRedisManager = AsyncRedisManager::new(redis_url(SCENARIO_DB));
        redis.connect().await.expect("valid URL");
        let backend: Arc<dyn FeatureFlagBackend> =
            build(&scenario["backend"], &redis, &unconnected);
        let flags: FeatureFlags = FeatureFlags::new(
            Arc::clone(&backend),
            FeatureFlagsOptions {
                default: scenario["default"].as_bool().expect("default"),
            },
        );
        assert_eq!(
            uses_redis(&scenario["backend"]),
            scenario["ops"][0].get("redis").is_some(),
            "{name}"
        );
        for operation in scenario["ops"].as_array().expect("ops") {
            operations += 1;
            let context: String = format!("{name}: {operation}");
            match run(operation, &backend, &flags).await {
                Ok(result) => {
                    assert!(
                        operation.get("error").is_none(),
                        "{context}: Rust answered {result}"
                    );
                    assert_eq!(result, operation["result"], "{context}");
                }
                Err(error) => {
                    let mut expected: Value = operation
                        .get("error")
                        .cloned()
                        .unwrap_or_else(|| panic!("{context}: Rust failed with {error}"));
                    if expected["type"] == "backend" {
                        expected = json!({"type": "backend"});
                    }
                    assert_eq!(error_json(&error), expected, "{context}");
                }
            }
            if let Some(expected) = operation.get("redis") {
                assert_eq!(&dump(SCENARIO_DB).await, expected, "{context}");
            }
        }
    }
    assert!(operations > 100, "{operations}");
}

#[tokio::test]
async fn redis_backend_rejects_a_value_that_is_not_utf8() {
    flush(8).await;
    let mut connection = raw(8).await;
    redis::cmd("HSET")
        .arg("feature_flags")
        .arg("bad")
        .arg(b"\xff".as_slice())
        .query_async::<()>(&mut connection)
        .await
        .expect("HSET");
    let redis: AsyncRedisManager = AsyncRedisManager::new(redis_url(8));
    redis.connect().await.expect("valid URL");
    let backend: RedisFeatureFlagBackend = RedisFeatureFlagBackend::new(
        redis.client_proxy(),
        RedisFeatureFlagBackendOptions::default(),
    );
    assert!(matches!(
        backend.get("bad").await,
        Err(FeatureFlagError::Backend(_))
    ));
    assert!(matches!(
        backend.all().await,
        Err(FeatureFlagError::Backend(_))
    ));
    flush(8).await;
}

#[tokio::test]
async fn env_backend_reads_the_process_environment() {
    let backend: EnvFeatureFlagBackend = EnvFeatureFlagBackend::new(EnvFeatureFlagBackendOptions {
        prefix: "CARGO_PKG_".to_owned(),
        environ: None,
    });
    assert_eq!(backend.get("name").await.expect("env"), Some(false));
    assert_eq!(backend.get("missing_variable").await.expect("env"), None);
    let all: BTreeMap<String, bool> = backend.all().await.expect("env");
    assert_eq!(all.get("name"), Some(&false));
}

async fn ok() -> Json<Value> {
    Json(json!({"ok": true}))
}

fn gate(flags: &FeatureFlags, name: &str, options: FlagDependencyOptions) -> FlagDependency {
    make_flag_dependency(flags.clone(), name, options)
}

fn guard_app(flags: &FeatureFlags) -> Router {
    let default_on: FeatureFlags = FeatureFlags::new(
        Arc::new(MemoryFeatureFlagBackend::default()),
        FeatureFlagsOptions { default: true },
    );
    let broken: FeatureFlags =
        FeatureFlags::new(Arc::new(FailingBackend), FeatureFlagsOptions::default());
    let off: fn() -> FlagDependencyOptions = || FlagDependencyOptions {
        enabled: false,
        ..FlagDependencyOptions::default()
    };
    let routes: Vec<(&str, FlagDependency)> = vec![
        ("/on", gate(flags, "on", FlagDependencyOptions::default())),
        ("/off", gate(flags, "off", FlagDependencyOptions::default())),
        (
            "/unknown",
            gate(flags, "missing", FlagDependencyOptions::default()),
        ),
        ("/kill", gate(flags, "off", off())),
        ("/kill-on", gate(flags, "on", off())),
        (
            "/forbidden",
            gate(
                flags,
                "off",
                FlagDependencyOptions {
                    status_code: 403,
                    detail: "Nope".to_owned(),
                    code: "NOPE".to_owned(),
                    ..FlagDependencyOptions::default()
                },
            ),
        ),
        (
            "/teapot",
            gate(
                flags,
                "off",
                FlagDependencyOptions {
                    status_code: 418,
                    detail: "Short and stout".to_owned(),
                    ..FlagDependencyOptions::default()
                },
            ),
        ),
        (
            "/empty-detail",
            gate(
                flags,
                "off",
                FlagDependencyOptions {
                    detail: String::new(),
                    ..FlagDependencyOptions::default()
                },
            ),
        ),
        (
            "/default-on",
            gate(&default_on, "missing", FlagDependencyOptions::default()),
        ),
        (
            "/broken",
            gate(&broken, "x", FlagDependencyOptions::default()),
        ),
        (
            "/toggle",
            gate(flags, "toggle", FlagDependencyOptions::default()),
        ),
    ];
    let mut app: Router = Router::new();
    for (path, dependency) in routes {
        app = app.route(path, get(ok).route_layer(dependency));
    }
    app = app.route(
        "/body",
        post(|body: Json<Value>| async move { body }).route_layer(gate(
            flags,
            "off",
            FlagDependencyOptions::default(),
        )),
    );
    let nested: Router = Router::new()
        .route("/a", get(ok))
        .route("/b", get(ok))
        .route_layer(gate(flags, "router", FlagDependencyOptions::default()));
    register_exception_handlers(
        app.nest("/router", nested),
        ExceptionHandlerOptions::default(),
    )
}

#[tokio::test]
async fn guard_matches_python() {
    let cases: &Vec<Value> = FIXTURE["guard"].as_array().expect("cases");
    assert_eq!(cases.len(), 19);
    let flags: FeatureFlags = FeatureFlags::new(
        Arc::new(MemoryFeatureFlagBackend::new([
            ("on", true),
            ("off", false),
        ])),
        FeatureFlagsOptions::default(),
    );
    let app: Router = guard_app(&flags);
    let mut deviations: usize = 0;
    for case in cases {
        if let Some(before) = case.get("before") {
            flags
                .set(text(&before["name"]), text(&before["op"]) == "enable")
                .await
                .expect("memory");
        }
        let mut request = Request::builder()
            .method(text(&case["method"]))
            .uri(text(&case["path"]));
        let body: Body = match case.get("payload") {
            Some(body) => {
                request = request.header("content-type", "application/json");
                Body::from(text(body).to_owned())
            }
            None => Body::empty(),
        };
        let response: Response = app
            .clone()
            .oneshot(request.body(body).expect("request"))
            .await
            .expect("infallible")
            .into_response();
        let status: StatusCode = response.status();
        let content_type: Option<String> = response
            .headers()
            .get("content-type")
            .map(|value| value.to_str().expect("ASCII").to_owned());
        let bytes = to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("body");
        let body: String = String::from_utf8(bytes.to_vec()).expect("UTF-8");
        let context: String = format!("{case}");
        if case.get("payload").and_then(Value::as_str) == Some("{not json") {
            deviations += 1;
            assert_eq!(case["status"], 422, "{context}");
            assert_eq!(status, StatusCode::NOT_FOUND, "{context}");
            assert_eq!(
                body,
                r#"{"detail":"Feature not available","code":"FEATURE_DISABLED","details":{}}"#,
                "{context}"
            );
            continue;
        }
        assert_eq!(status.as_u16(), case["status"], "{context}");
        assert_eq!(
            content_type.as_deref(),
            case["content_type"].as_str(),
            "{context}"
        );
        assert_eq!(body, text(&case["body"]), "{context}");
    }
    assert_eq!(deviations, 1);
}

#[tokio::test]
async fn check_runs_the_gate_outside_the_router() {
    let flags: FeatureFlags = FeatureFlags::new(
        Arc::new(MemoryFeatureFlagBackend::default()),
        FeatureFlagsOptions::default(),
    );
    let dependency = make_flag_dependency(flags.clone(), "beta", FlagDependencyOptions::default());
    let refused = dependency.check().await.expect_err("off");
    assert_eq!(
        (refused.status_code, refused.code.as_str()),
        (404, "FEATURE_DISABLED")
    );
    flags.enable("beta").await.expect("memory");
    dependency.check().await.expect("on");
    assert!(format!("{dependency:?}").contains("\"beta\""));
}
