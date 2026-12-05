//! Contract tests: `HoneypotBanMiddleware` and `MemoryBanStore` behave as
//! the Python ones.
//!
//! The `honeypot` section of `tests/fixtures/guards.json` is recorded by
//! `scripts/python_guards_fixtures.py`: the pattern sources, `matches` over
//! scanner and honest targets, request scenarios with the bans the store
//! received, a failing store and the memory store under a frozen clock.

#![cfg(feature = "api")]

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::extract::ConnectInfo;
use axum::http::{Request, StatusCode, Uri};
use axum::response::Response;
use serde_json::{Value, json};
use tempest_rust_sdk::api::{
    BanStore, BanStoreError, DEFAULT_HONEYPOT_PATTERNS, DEFAULT_HONEYPOT_QUERY_PATTERNS,
    HoneypotBanMiddleware, MemoryBanStore,
};
use tower::ServiceExt;

const FIXTURES: &str = include_str!("fixtures/guards.json");

const PEER: &str = "192.0.2.50";

fn fixtures() -> Value {
    serde_json::from_str::<Value>(FIXTURES).expect("valid JSON")["honeypot"].clone()
}

#[derive(Debug, Clone, Default)]
struct RecordingStore {
    memory: MemoryBanStore,
    calls: Arc<Mutex<Vec<Value>>>,
}

impl BanStore for RecordingStore {
    async fn is_banned(&self, ip: &str) -> Result<bool, BanStoreError> {
        self.memory.is_banned(ip).await
    }

    async fn ban(&self, ip: &str, ttl_seconds: u64, reason: &str) -> Result<(), BanStoreError> {
        self.calls
            .lock()
            .expect("lock")
            .push(json!({"ip": ip, "ttl_seconds": ttl_seconds, "reason": reason}));
        self.memory.ban(ip, ttl_seconds, reason).await
    }
}

struct FailingStore;

impl BanStore for FailingStore {
    async fn is_banned(&self, ip: &str) -> Result<bool, BanStoreError> {
        Err(format!("down: {ip}").into())
    }

    async fn ban(&self, ip: &str, _ttl_seconds: u64, _reason: &str) -> Result<(), BanStoreError> {
        Err(format!("down: {ip}").into())
    }
}

fn configure<B: BanStore>(store: B, options: &Value) -> HoneypotBanMiddleware<B> {
    let mut honeypot: HoneypotBanMiddleware<B> = HoneypotBanMiddleware::new(store);
    if let Some(header) = options["trusted_ip_header"].as_str() {
        honeypot = honeypot.trusted_ip_header(header);
    }
    if let Some(seconds) = options["ban_seconds"].as_u64() {
        honeypot = honeypot.ban_seconds(seconds);
    }
    if let Some(status) = options["status_code"].as_u64() {
        honeypot = honeypot.status_code(
            StatusCode::from_u16(u16::try_from(status).expect("fits")).expect("status"),
        );
    }
    let strings = |key: &str| -> Vec<String> {
        options[key]
            .as_array()
            .map(|values| {
                values
                    .iter()
                    .map(|value| value.as_str().expect("path").to_owned())
                    .collect()
            })
            .unwrap_or_default()
    };
    honeypot
        .exempt_paths(strings("exempt_paths"))
        .exempt_prefixes(strings("exempt_prefixes"))
}

fn app<B: BanStore>(honeypot: HoneypotBanMiddleware<B>) -> Router {
    Router::new()
        .fallback(|uri: Uri| async move { format!("served {}", uri.path()) })
        .layer(honeypot)
}

async fn send(app: Router, request: &Value, peer: bool) -> Value {
    let mut builder = Request::get(request["path"].as_str().expect("path"));
    if let Some(ip) = request["ip"].as_str() {
        builder = builder.header("x-real-ip", ip);
    }
    let mut http: Request<Body> = builder.body(Body::empty()).expect("request");
    if peer {
        http.extensions_mut().insert(ConnectInfo(SocketAddr::from((
            PEER.parse::<std::net::Ipv4Addr>().expect("ip"),
            5000,
        ))));
    }
    let response: Response = app.oneshot(http).await.expect("infallible");
    let status: u16 = response.status().as_u16();
    let header = |name: &str| {
        response
            .headers()
            .get(name)
            .map(|value| value.to_str().expect("ascii").to_owned())
    };
    let (content_type, content_length) = (header("content-type"), header("content-length"));
    let body: String = String::from_utf8(
        to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("body")
            .to_vec(),
    )
    .expect("utf-8");
    json!({"status": status, "content_type": content_type, "content_length": content_length, "body": body})
}

fn expected_answer(request: &Value) -> Value {
    json!({
        "status": request["status"],
        "content_type": request["content_type"],
        "content_length": request["content_length"],
        "body": request["body"],
    })
}

#[test]
fn the_default_patterns_are_the_python_sources() {
    let fixtures: Value = fixtures();
    let with_flag = |key: &str| -> Vec<String> {
        fixtures[key]
            .as_array()
            .expect("sources")
            .iter()
            .map(|source| format!("(?i){}", source.as_str().expect("source")))
            .collect()
    };
    assert_eq!(DEFAULT_HONEYPOT_PATTERNS, with_flag("path_sources"));
    assert_eq!(DEFAULT_HONEYPOT_QUERY_PATTERNS, with_flag("query_sources"));
}

const DIVERGENT_TARGETS: &[&str] = &["/\u{130}nfo.php"];

#[test]
fn every_target_matches_as_in_python() {
    let honeypot: HoneypotBanMiddleware<MemoryBanStore> =
        HoneypotBanMiddleware::new(MemoryBanStore::new());
    let mut failures: Vec<String> = Vec::new();
    let cases: Vec<Value> = fixtures()["matches"].as_array().expect("cases").clone();
    for case in &cases {
        let target: &str = case["target"].as_str().expect("target");
        if DIVERGENT_TARGETS.contains(&target) {
            continue;
        }
        let actual: bool = honeypot.matches(target);
        if Value::Bool(actual) != case["matches"] {
            failures.push(format!(
                "{target:?}: rust {actual}, python {}",
                case["matches"]
            ));
        }
    }
    assert_eq!(cases.len(), 112);
    assert!(
        failures.is_empty(),
        "{} mismatches:\n{}",
        failures.len(),
        failures.join("\n")
    );
}

#[test]
fn a_dotted_capital_i_folds_only_in_python() {
    let python: Vec<Value> = fixtures()["matches"]
        .as_array()
        .expect("cases")
        .iter()
        .filter(|case| DIVERGENT_TARGETS.contains(&case["target"].as_str().expect("target")))
        .map(|case| case["matches"].clone())
        .collect();
    assert_eq!(python, vec![Value::Bool(true)]);
    let honeypot: HoneypotBanMiddleware<MemoryBanStore> =
        HoneypotBanMiddleware::new(MemoryBanStore::new());
    assert!(!honeypot.matches("/\u{130}nfo.php"));
}

#[tokio::test]
async fn every_scenario_matches_python() {
    let mut failures: Vec<String> = Vec::new();
    for scenario in fixtures()["scenarios"].as_array().expect("scenarios") {
        let store: RecordingStore = RecordingStore::default();
        let router: Router = app(configure(store.clone(), &scenario["options"]));
        for request in scenario["requests"].as_array().expect("requests") {
            let mut actual: Value = send(router.clone(), request, true).await;
            if request["status"] == 200 {
                actual["content_length"] = request["content_length"].clone();
            }
            let expected: Value = expected_answer(request);
            if actual != expected {
                failures.push(format!(
                    "{} {} {}\n  rust:   {actual}\n  python: {expected}",
                    scenario["configuration"], request["path"], request["ip"]
                ));
            }
        }
        let bans: Vec<Value> = store.calls.lock().expect("lock").clone();
        let expected_bans: Vec<Value> = scenario["bans"]
            .as_array()
            .expect("bans")
            .iter()
            .map(|ban| {
                let mut ban: Value = ban.clone();
                if ban["ip"] == "testclient" {
                    ban["ip"] = json!(PEER);
                }
                ban
            })
            .collect();
        if bans != expected_bans {
            failures.push(format!(
                "{} bans\n  rust:   {bans:?}\n  python: {expected_bans:?}",
                scenario["configuration"]
            ));
        }
    }
    assert!(
        failures.is_empty(),
        "{} mismatches:\n{}",
        failures.len(),
        failures.join("\n")
    );
}

#[tokio::test]
async fn a_failing_store_fails_open_as_in_python() {
    let router: Router =
        app(HoneypotBanMiddleware::new(FailingStore).trusted_ip_header("x-real-ip"));
    for request in fixtures()["failing_store"].as_array().expect("requests") {
        let mut actual: Value = send(router.clone(), request, true).await;
        if request["status"] == 200 {
            actual["content_length"] = request["content_length"].clone();
        }
        assert_eq!(actual, expected_answer(request), "{}", request["path"]);
    }
}

#[tokio::test]
async fn an_encoded_question_mark_stays_in_the_path() {
    let divergent: Value = fixtures()["divergent"].clone();
    let requests: &Vec<Value> = divergent["requests"].as_array().expect("requests");
    assert_eq!(
        (requests[0]["status"].clone(), requests[1]["status"].clone()),
        (json!(200), json!(403)),
        "Python splits the decoded path at the ?"
    );
    assert_eq!(divergent["bans"][0]["reason"], "/foo?-d+x");
    let store: RecordingStore = RecordingStore::default();
    let router: Router =
        app(HoneypotBanMiddleware::new(store.clone()).trusted_ip_header("x-real-ip"));
    assert_eq!(
        send(router.clone(), &requests[0], true).await["status"],
        403
    );
    assert_eq!(send(router, &requests[1], true).await["status"], 200);
    assert_eq!(
        store.calls.lock().expect("lock").clone(),
        vec![json!({"ip": "203.0.113.20", "ttl_seconds": 86_400, "reason": "/a?/.env"})]
    );
}

#[tokio::test]
async fn an_unknown_client_is_refused_but_never_banned() {
    let store: RecordingStore = RecordingStore::default();
    let router: Router = app(HoneypotBanMiddleware::new(store.clone()));
    let probe: Value = json!({"path": "/.env", "ip": null});
    let honest: Value = json!({"path": "/api/users", "ip": null});
    assert_eq!(send(router.clone(), &probe, false).await["status"], 403);
    assert_eq!(send(router, &honest, false).await["status"], 200);
    assert!(store.calls.lock().expect("lock").is_empty());
}

#[tokio::test]
async fn a_websocket_handshake_passes_untouched() {
    let store: MemoryBanStore = MemoryBanStore::new();
    store.ban(PEER, 60, "/.env").await.expect("ban");
    let response: Response = app(HoneypotBanMiddleware::new(store))
        .oneshot({
            let mut request: Request<Body> = Request::get("/.env")
                .header("upgrade", "WebSocket")
                .body(Body::empty())
                .expect("request");
            request
                .extensions_mut()
                .insert(ConnectInfo(SocketAddr::from((
                    PEER.parse::<std::net::Ipv4Addr>().expect("ip"),
                    5000,
                ))));
            request
        })
        .await
        .expect("infallible");
    assert_eq!(response.status().as_u16(), 200);
}

#[test]
fn an_invalid_pattern_is_refused() {
    let error = HoneypotBanMiddleware::new(MemoryBanStore::new())
        .patterns(["("])
        .expect_err("unbalanced");
    assert_eq!(error.pattern, "(");
    assert!(
        error
            .to_string()
            .starts_with("invalid honeypot pattern \"(\"")
    );
    let custom = HoneypotBanMiddleware::new(MemoryBanStore::new())
        .patterns([r"^/secret$"])
        .expect("compiles")
        .query_patterns([r"(?i)^debug="])
        .expect("compiles");
    assert!(custom.matches("/secret\n"));
    assert!(!custom.matches("/.env"));
    assert!(custom.matches("/x?DEBUG=1"));
}

#[tokio::test(start_paused = true)]
async fn the_memory_store_expires_as_in_python() {
    let store: MemoryBanStore = MemoryBanStore::new();
    let mut clock: f64 = 1000.0;
    for step in fixtures()["memory_store"].as_array().expect("steps") {
        let at: f64 = step["at"].as_f64().expect("at");
        tokio::time::advance(Duration::from_secs_f64(at - clock)).await;
        clock = at;
        let ip: &str = step["ip"].as_str().expect("ip");
        if step["action"] == "ban" {
            store
                .ban(ip, step["ttl_seconds"].as_u64().expect("ttl"), "/.env")
                .await
                .expect("ban");
        } else {
            assert_eq!(
                Value::Bool(store.is_banned(ip).await.expect("lookup")),
                step["banned"],
                "{step}"
            );
        }
    }
}
