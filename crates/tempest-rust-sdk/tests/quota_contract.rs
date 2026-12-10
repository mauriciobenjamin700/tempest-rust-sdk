//! Contract tests: token buckets and per-plan quotas answer as Python's
//! `api.middlewares.quota`.
//!
//! `tests/fixtures/quota.json` is recorded by
//! `scripts/python_quota_fixtures.py`: the derived fields of each rule,
//! the configuration errors, `MemoryQuotaStore` scenarios on a fake clock,
//! `RateLimitMiddleware` in policy mode, and `RedisQuotaStore` against the
//! disposable Redis of `scripts/with_redis.sh` (frozen clock).

#![cfg(all(feature = "api", feature = "auth", feature = "cache"))]

use std::net::SocketAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock};

use axum::Router;
use axum::body::{Body, Bytes, to_bytes};
use axum::extract::ConnectInfo;
use axum::http::Request;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use serde_json::{Value, json};
use tempest_rust_sdk::Clock;
use tempest_rust_sdk::api::{
    ExceptionHandlerOptions, JwtDecoder, MemoryQuotaStore, MemoryRateLimitStore,
    PlanRateLimitPolicy, QuotaResult, QuotaStore, RateLimitMiddleware, RateLimitOptions,
    RateLimitPolicy, RateLimitRule, RedisQuotaStore, RedisQuotaStoreOptions, StaticRateLimitPolicy,
    key_by_ip, key_by_plan_principal, plan_by_header, plan_by_jwt_claim,
    register_exception_handlers,
};
use tempest_rust_sdk::auth::{JwtOptions, JwtUtils};
use tempest_rust_sdk::cache::AsyncRedisManager;
use tower::ServiceExt;

const FIXTURES: &str = include_str!("fixtures/quota.json");
const RATE_LIMIT: &str = include_str!("fixtures/rate_limit.json");

static FIXTURE: LazyLock<Value> =
    LazyLock::new(|| serde_json::from_str(FIXTURES).expect("valid JSON"));
static SECRET: LazyLock<String> = LazyLock::new(|| {
    let base: Value = serde_json::from_str(RATE_LIMIT).expect("valid JSON");
    base["secret"].as_str().expect("secret").to_owned()
});

const COMPARED: [&str; 5] = [
    "content-type",
    "ratelimit-limit",
    "ratelimit-remaining",
    "ratelimit-reset",
    "retry-after",
];

struct FakeClock(AtomicU64);

impl FakeClock {
    fn start() -> Arc<Self> {
        Arc::new(Self(AtomicU64::new(
            FIXTURE["start"].as_f64().expect("start").to_bits(),
        )))
    }

    fn advance(&self, seconds: f64) {
        let now: f64 = f64::from_bits(self.0.load(Ordering::SeqCst));
        self.0.store((now + seconds).to_bits(), Ordering::SeqCst);
    }

    fn clock(self: &Arc<Self>) -> Clock {
        let reading: Arc<Self> = Arc::clone(self);
        Arc::new(move || f64::from_bits(reading.0.load(Ordering::SeqCst)))
    }
}

fn rule(name: &str) -> RateLimitRule {
    let spec: &Value = &FIXTURE["rule_specs"][name];
    RateLimitRule::new(
        spec["max_requests"].as_u64().expect("max"),
        spec["window_seconds"].as_f64().expect("window"),
        spec["burst"].as_u64(),
        spec["scope"].as_str().unwrap_or(""),
    )
    .expect("valid rule")
}

fn rules(names: &Value) -> Vec<RateLimitRule> {
    names
        .as_array()
        .expect("names")
        .iter()
        .map(|name| rule(name.as_str().expect("name")))
        .collect()
}

fn describe(result: &QuotaResult) -> Value {
    json!({
        "allowed": result.allowed,
        "limit": result.limit,
        "remaining": result.remaining,
        "reset_seconds": result.reset_seconds,
        "retry_after": result.retry_after,
        "scope": result.scope,
    })
}

async fn run_store(
    store: &dyn QuotaStore,
    steps: &[Value],
    clock: Option<&FakeClock>,
) -> Vec<Value> {
    let mut results: Vec<Value> = Vec::new();
    for step in steps {
        if let Some(seconds) = step.get("advance").and_then(Value::as_f64) {
            if let Some(clock) = clock {
                clock.advance(seconds);
            }
            continue;
        }
        let chosen: Vec<RateLimitRule> = rules(&step["rules"]);
        results.push(
            match store
                .consume(step["key"].as_str().expect("key"), &chosen)
                .await
            {
                Ok(result) => describe(&result),
                Err(error) => json!({"error": "ValueError", "message": error.to_string()}),
            },
        );
    }
    results
}

#[test]
fn every_rule_derives_python_fields() {
    for (name, expected) in FIXTURE["rules"].as_object().expect("rules") {
        let rule: RateLimitRule = rule(name);
        let actual: Value = json!({
            "is_bucket": rule.is_bucket(),
            "capacity": rule.capacity(),
            "refill_per_second": rule.refill_per_second(),
            "effective_scope": rule.effective_scope(),
        });
        assert_eq!(&actual, expected, "rule {name}");
    }
}

#[test]
fn every_config_error_matches_python() {
    let resolve = plan_by_header("x-plan");
    let errors: &Vec<Value> = FIXTURE["config_errors"].as_array().expect("errors");
    assert_eq!(errors.len(), 8);
    for case in errors {
        let arguments: &Value = &case["arguments"];
        let message: String = match case["target"].as_str().expect("target") {
            "rule" => RateLimitRule::new(
                arguments["max_requests"].as_u64().expect("max"),
                arguments["window_seconds"].as_f64().expect("window"),
                arguments["burst"].as_u64(),
                "",
            )
            .expect_err("invalid")
            .to_string(),
            "plan" => {
                let plans: Vec<(String, Vec<RateLimitRule>)> = arguments["plans"]
                    .as_object()
                    .expect("plans")
                    .iter()
                    .map(|(name, names)| (name.clone(), rules(names)))
                    .collect();
                PlanRateLimitPolicy::new(
                    plans,
                    Arc::clone(&resolve),
                    arguments["default_plan"].as_str().expect("default"),
                )
                .expect_err("invalid")
                .to_string()
            }
            "static" => StaticRateLimitPolicy::new(Vec::new())
                .expect_err("invalid")
                .to_string(),
            _ => RateLimitMiddleware::new(RateLimitOptions {
                store: Some(Arc::new(MemoryRateLimitStore::new())),
                policy: Some(Arc::new(
                    StaticRateLimitPolicy::new(vec![rule("window")]).expect("valid"),
                )),
                ..RateLimitOptions::default()
            })
            .expect_err("invalid")
            .to_string(),
        };
        assert_eq!(json!(message), case["message"], "{case}");
    }
}

#[tokio::test]
async fn every_memory_store_scenario_matches_python() {
    for scenario in FIXTURE["store"].as_array().expect("store") {
        let clock: Arc<FakeClock> = FakeClock::start();
        let store: MemoryQuotaStore = MemoryQuotaStore::with_clock(clock.clock());
        let steps: &[Value] = scenario["steps"].as_array().expect("steps");
        let results: Vec<Value> = run_store(&store, steps, Some(&clock)).await;
        assert_eq!(json!(results), scenario["results"], "{}", scenario["name"]);
    }
}

fn jwt() -> Arc<dyn JwtDecoder> {
    Arc::new(JwtUtils::new(SECRET.as_str(), JwtOptions::default()))
}

fn policy(spec: &Value) -> (Arc<dyn RateLimitPolicy>, Option<Arc<PlanRateLimitPolicy>>) {
    if spec["kind"] == "static" {
        return (
            Arc::new(StaticRateLimitPolicy::new(rules(&spec["rules"])).expect("valid")),
            None,
        );
    }
    let resolver: &Value = &spec["resolve"];
    let resolve = if resolver["kind"] == "header" {
        plan_by_header(resolver["name"].as_str().expect("name"))
    } else {
        plan_by_jwt_claim(jwt(), resolver["claim"].as_str().expect("claim"))
    };
    let plans: Vec<(String, Vec<RateLimitRule>)> = FIXTURE["plans"]
        .as_object()
        .expect("plans")
        .iter()
        .map(|(name, names)| (name.clone(), rules(names)))
        .collect();
    let plan: Arc<PlanRateLimitPolicy> = Arc::new(
        PlanRateLimitPolicy::new(plans, resolve, spec["default"].as_str().expect("default"))
            .expect("valid"),
    );
    (Arc::clone(&plan) as Arc<dyn RateLimitPolicy>, Some(plan))
}

fn middleware_app(options: &Value, clock: &Arc<FakeClock>) -> Router {
    let (policy, plan) = policy(&options["policy"]);
    let defaults: RateLimitOptions = RateLimitOptions::default();
    let text = |name: &str| {
        options
            .get(name)
            .and_then(Value::as_str)
            .map(ToOwned::to_owned)
    };
    let flag = |name: &str| options.get(name).and_then(Value::as_bool).unwrap_or(true);
    let key_func = (options["key"] == "plan_principal")
        .then(|| key_by_plan_principal(plan.expect("a plan policy"), key_by_ip(None)));
    let limiter: RateLimitMiddleware = RateLimitMiddleware::new(RateLimitOptions {
        key_func,
        policy: Some(policy),
        quota_store: Some(Arc::new(MemoryQuotaStore::with_clock(clock.clock()))),
        exempt_paths: options.get("exempt_paths").map_or_else(Vec::new, |paths| {
            paths
                .as_array()
                .expect("paths")
                .iter()
                .map(|path| path.as_str().expect("path").to_owned())
                .collect()
        }),
        retry_after_header: flag("retry_after_header"),
        limit_headers: flag("limit_headers"),
        error_message: text("error_message").unwrap_or(defaults.error_message.clone()),
        error_code: text("error_code").unwrap_or(defaults.error_code.clone()),
        ..defaults
    })
    .expect("valid options");
    let anything = get(|request: Request<Body>| async move {
        if request.uri().path() == "/missing" {
            (axum::http::StatusCode::NOT_FOUND, "missing").into_response()
        } else {
            "ok".into_response()
        }
    });
    register_exception_handlers(
        Router::new().route("/{*path}", anything).layer(limiter),
        ExceptionHandlerOptions::default(),
    )
}

fn request(step: &Value) -> Request<Body> {
    let mut builder = Request::builder().uri(step["path"].as_str().expect("path"));
    if let Some(headers) = step.get("headers").and_then(Value::as_object) {
        for (name, value) in headers {
            builder = builder.header(name.as_str(), value.as_str().expect("value"));
        }
    }
    if let Some(name) = step.get("bearer").and_then(Value::as_str) {
        let token: &str = FIXTURE["tokens"][name].as_str().expect("token");
        builder = builder.header("authorization", format!("Bearer {token}"));
    }
    let mut request: Request<Body> = builder.body(Body::empty()).expect("request");
    let peer: std::net::IpAddr = step
        .get("peer")
        .and_then(Value::as_str)
        .unwrap_or("10.0.0.1")
        .parse()
        .expect("peer");
    request
        .extensions_mut()
        .insert(ConnectInfo(SocketAddr::new(peer, 5000)));
    request
}

async fn answer(response: Response) -> Value {
    let status: u16 = response.status().as_u16();
    let headers: serde_json::Map<String, Value> = COMPARED
        .iter()
        .filter_map(|name| {
            response
                .headers()
                .get(*name)
                .map(|value| ((*name).to_owned(), json!(value.to_str().expect("ascii"))))
        })
        .collect();
    let body: Bytes = to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("body");
    json!({"status": status, "body": String::from_utf8(body.to_vec()).expect("utf-8"), "headers": headers})
}

#[tokio::test]
async fn every_policy_middleware_scenario_matches_python() {
    let scenarios: &Vec<Value> = FIXTURE["middleware"].as_array().expect("middleware");
    assert_eq!(scenarios.len(), 5);
    for scenario in scenarios {
        let clock: Arc<FakeClock> = FakeClock::start();
        let app: Router = middleware_app(&scenario["options"], &clock);
        let mut answers: Vec<Value> = Vec::new();
        for step in scenario["steps"].as_array().expect("steps") {
            if let Some(seconds) = step.get("advance").and_then(Value::as_f64) {
                clock.advance(seconds);
                continue;
            }
            let response: Response = app
                .clone()
                .oneshot(request(step))
                .await
                .expect("infallible");
            answers.push(answer(response).await);
        }
        assert_eq!(json!(answers), scenario["answers"], "{}", scenario["name"]);
    }
}

#[tokio::test]
async fn the_redis_store_runs_the_python_script() {
    let url: String = std::env::var("TEMPEST_TEST_REDIS_URL")
        .expect("run with `make test`: TEMPEST_TEST_REDIS_URL");
    let redis: AsyncRedisManager = AsyncRedisManager::new(url);
    redis.connect().await.expect("valid URL");
    let fixture: &Value = &FIXTURE["redis"];
    for scenario in fixture["scenarios"].as_array().expect("scenarios") {
        let store: RedisQuotaStore = RedisQuotaStore::new(
            redis.client_proxy(),
            RedisQuotaStoreOptions {
                namespace: format!("quota-test-{}", uuid::Uuid::new_v4().simple()),
                ..RedisQuotaStoreOptions::default()
            },
        );
        let steps: &[Value] = scenario["steps"].as_array().expect("steps");
        let results: Vec<Value> = run_store(&store, steps, None).await;
        assert_eq!(json!(results), scenario["results"], "{}", scenario["name"]);
    }
    let dead: AsyncRedisManager = AsyncRedisManager::new("redis://127.0.0.1:1");
    dead.connect().await.expect("valid URL");
    let both: Vec<RateLimitRule> = vec![rule("bucket"), rule("daily")];
    let open: RedisQuotaStore =
        RedisQuotaStore::new(dead.client_proxy(), RedisQuotaStoreOptions::default());
    let result: QuotaResult = open.consume("a", &both).await.expect("fails open");
    assert_eq!(describe(&result), fixture["unreachable"]["fail_open"]);
    let closed: RedisQuotaStore = RedisQuotaStore::new(
        dead.client_proxy(),
        RedisQuotaStoreOptions {
            fail_open: false,
            ..RedisQuotaStoreOptions::default()
        },
    );
    assert!(closed.consume("a", &both).await.is_err());
    assert_eq!(fixture["unreachable"]["fail_closed"]["error"], "raised");
}
