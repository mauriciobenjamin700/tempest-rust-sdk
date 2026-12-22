//! Contract tests: the HTTP client, the retry policy and the egress guard
//! behave as the Python SDK.
//!
//! `tests/fixtures/http.json` is recorded by
//! `scripts/python_http_fixtures.py`. The client scenarios run against the
//! same scripted HTTP/1.1 server on both sides (`tests/http/fake_http.rs`
//! here) with the backoff sleep and the breaker clock replaced by a fake
//! clock, and compare every call's outcome, the sleeps between attempts and
//! every request the server received (method, target, the SDK's headers,
//! the body).
#![cfg(feature = "http")]

#[path = "http/client.rs"]
mod client;
#[path = "http/fake_http.rs"]
mod fake_http;
mod ports;

use std::fmt;
use std::net::IpAddr;
use std::num::NonZeroU32;
use std::sync::{Arc, Mutex, PoisonError};

use serde_json::{Value, json};
use tempest_rust_sdk::http_client::reqwest::Url;
use tempest_rust_sdk::http_client::{
    EgressGuard, EgressGuardOptions, REQUEST_ID_HEADER, Resolver, is_public_address,
};
use tempest_rust_sdk::retry::{AsyncRetryOptions, RetryPolicy, async_retry};
use tracing::field::{Field, Visit};
use tracing::{Event, Subscriber};
use tracing_subscriber::Registry;
use tracing_subscriber::layer::{Context, Layer, SubscriberExt};

const FIXTURES: &str = include_str!("fixtures/http.json");

/// Scenario where the Rust client differs from Python's on purpose (D11),
/// fixed by its own test below.
const DEVIATIONS: [&str; 1] = ["a_dropped_connection_is_not_retried_nor_counted"];

fn fixtures() -> Value {
    serde_json::from_str(FIXTURES).expect("valid JSON")
}

fn scenario(name: &str) -> Value {
    fixtures()["client"]
        .as_array()
        .expect("client")
        .iter()
        .find(|scenario| scenario["name"] == name)
        .expect("scenario")
        .clone()
}

#[test]
fn the_defaults_are_pythons() {
    let fixtures: Value = fixtures();
    let defaults: &Value = &fixtures["defaults"];
    let policy: RetryPolicy = RetryPolicy::default();
    assert_eq!(defaults["request_id_header"], REQUEST_ID_HEADER);
    assert_eq!(defaults["max_attempts"], policy.max_attempts.get());
    assert_eq!(
        defaults["backoff_initial_seconds"],
        policy.backoff_initial_seconds
    );
    assert_eq!(defaults["backoff_max_seconds"], policy.backoff_max_seconds);
    assert_eq!(
        defaults["retry_statuses"],
        json!(policy.retry_statuses.iter().collect::<Vec<&u16>>())
    );
    assert_eq!(
        defaults["retry_on_read_timeout"],
        policy.retry_on_read_timeout
    );
}

#[test]
fn sleep_for_matches_every_policy_and_attempt() {
    let fixtures: Value = fixtures();
    let cases: &Vec<Value> = fixtures["sleep_for"].as_array().expect("sleep_for");
    for case in cases {
        let policy: RetryPolicy = client::policy(&case["policy"]);
        let sleeps: Vec<f64> = (0..11).map(|attempt| policy.sleep_for(attempt)).collect();
        assert_eq!(json!(sleeps), case["sleeps"], "{}", case["policy"]);
    }
    assert_eq!(cases.len(), 4);
}

#[derive(Debug)]
enum Failure {
    Connection(String),
    Value(String),
}

impl fmt::Display for Failure {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Connection(message) | Self::Value(message) => formatter.write_str(message),
        }
    }
}

#[derive(Clone, Default)]
struct Lines(Arc<Mutex<Vec<Value>>>);

struct Message(String);

impl Visit for Message {
    fn record_debug(&mut self, field: &Field, value: &dyn fmt::Debug) {
        if field.name() == "message" {
            self.0 = format!("{value:?}");
        }
    }
}

impl<S: Subscriber> Layer<S> for Lines {
    fn on_event(&self, event: &Event<'_>, _context: Context<'_, S>) {
        let mut message: Message = Message(String::new());
        event.record(&mut message);
        let level: &str = match *event.metadata().level() {
            tracing::Level::WARN => "WARNING",
            tracing::Level::ERROR => "ERROR",
            _ => return,
        };
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(json!([level, message.0]));
    }
}

#[tokio::test]
async fn async_retry_sleeps_logs_and_gives_up_as_python() {
    let fixtures: Value = fixtures();
    let table: &Value = &fixtures["async_retry"];
    let scenarios: &Vec<Value> = table["scenarios"].as_array().expect("scenarios");
    for scenario in scenarios {
        let lines: Lines = Lines::default();
        let _guard: tracing::subscriber::DefaultGuard =
            tracing::subscriber::set_default(Registry::default().with(lines.clone()));
        let time: client::FakeTime = client::FakeTime::default();
        let policy: RetryPolicy = client::policy(&scenario["policy"]);
        let options: AsyncRetryOptions = AsyncRetryOptions {
            sleep: time.sleep(),
            ..AsyncRetryOptions::named("fetch")
        };
        let failures: u64 = scenario["failures"].as_u64().expect("failures");
        let transient: bool = scenario["error"] == "transient";
        let calls: Arc<Mutex<u64>> = Arc::new(Mutex::new(0));
        let outcome: Result<&str, Failure> = async_retry(
            &policy,
            |failure: &Failure| matches!(failure, Failure::Connection(_)),
            &options,
            || {
                let calls: Arc<Mutex<u64>> = Arc::clone(&calls);
                async move {
                    let mut count = calls.lock().unwrap_or_else(PoisonError::into_inner);
                    *count += 1;
                    if *count <= failures {
                        return Err(if transient {
                            Failure::Connection(format!("boom {count}"))
                        } else {
                            Failure::Value(format!("bad {count}"))
                        });
                    }
                    Ok("ok")
                }
            },
        )
        .await;
        let outcome: Value = match outcome {
            Ok(value) => json!({"ok": value}),
            Err(Failure::Connection(message)) => {
                json!({"error": "ConnectionError", "message": message})
            }
            Err(Failure::Value(message)) => json!({"error": "ValueError", "message": message}),
        };
        let name: &Value = &scenario["name"];
        assert_eq!(outcome, scenario["outcome"], "{name}");
        assert_eq!(
            json!(*calls.lock().expect("calls")),
            scenario["calls"],
            "{name}"
        );
        assert_eq!(json!(time.take_sleeps()), scenario["sleeps"], "{name}");
        assert_eq!(
            Value::Array(lines.0.lock().expect("lines").clone()),
            scenario["lines"],
            "{name}"
        );
    }
    assert_eq!(scenarios.len(), 6);
}

#[test]
fn zero_attempts_does_not_type_check() {
    let fixtures: Value = fixtures();
    assert_eq!(
        fixtures["async_retry"]["zero_attempts"],
        "policy.max_attempts must be >= 1"
    );
    assert_eq!(NonZeroU32::new(0), None);
}

#[test]
fn is_public_address_matches_every_address() {
    let fixtures: Value = fixtures();
    let cases: &Vec<Value> = fixtures["egress"]["is_public_address"]
        .as_array()
        .expect("cases");
    for case in cases {
        let address: &str = case["address"].as_str().expect("address");
        let verdict: Value = match is_public_address(address) {
            Ok(public) => json!(public),
            Err(_) => json!("ValueError"),
        };
        assert_eq!(verdict, case["expected"], "{address:?}");
    }
    assert_eq!(cases.len(), 84);
}

/// `PIN_RESOLVER`: the zone ids of the Python table do not exist in an
/// [`IpAddr`], so they are dropped.
fn pin_resolver() -> Resolver {
    Arc::new(|host: String| {
        Box::pin(async move {
            let addresses: &[&str] = match host.as_str() {
                "example.com" => &["93.184.216.34"],
                "localhost" => &["127.0.0.1", "::1"],
                "mixed.test" => &["8.8.8.8", "10.0.0.1"],
                "v6.test" => &["2001:4860:4860::8888", "8.8.8.8"],
                "zone.test" => &["fe80::1"],
                "public-zone.test" => &["2001:4860:4860::8888"],
                "metadata.test" => &["169.254.169.254"],
                "mapped.test" => &["::ffff:10.0.0.1"],
                "nat64.test" => &["64:ff9b::a9fe:a9fe"],
                "xn--caf-dma.test" => &["1.1.1.1"],
                "cgnat.test" => &["100.64.0.1"],
                _ => &[],
            };
            Ok(addresses
                .iter()
                .map(|address| address.parse::<IpAddr>().expect("address"))
                .collect())
        })
    })
}

#[tokio::test]
async fn pin_destination_matches_every_url() {
    let fixtures: Value = fixtures();
    let cases: &Vec<Value> = fixtures["egress"]["pin_destination"]
        .as_array()
        .expect("cases");
    for case in cases {
        let guard: EgressGuard = EgressGuard::new(EgressGuardOptions {
            allow_private_networks: case["allow_private_networks"].as_bool().expect("allow"),
            resolver: pin_resolver(),
        });
        let url: Url = Url::parse(case["url"].as_str().expect("url")).expect("parses");
        let pinned: Value = match guard.pin_destination(&url).await {
            Ok(Some(address)) => json!(address.to_string()),
            Ok(None) => Value::Null,
            Err(_) => json!("blocked"),
        };
        assert_eq!(pinned, case["expected"], "{case}");
    }
    assert_eq!(cases.len(), 54);
}

#[tokio::test(flavor = "multi_thread")]
async fn every_client_scenario_matches_python() {
    let fixtures: Value = fixtures();
    let scenarios: &Vec<Value> = fixtures["client"].as_array().expect("client");
    for scenario in scenarios {
        let name: &str = scenario["name"].as_str().expect("name");
        if DEVIATIONS.contains(&name) {
            continue;
        }
        let (results, requests) = client::run(scenario).await;
        assert_eq!(json!(results), scenario["results"], "{name}: results");
        assert_eq!(requests, scenario["requests"], "{name}: requests");
    }
    assert_eq!(scenarios.len(), 32);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_dropped_connection_counts_against_the_breaker() {
    let scenario: Value = scenario("a_dropped_connection_is_not_retried_nor_counted");
    assert_eq!(scenario["results"][1]["outcome"]["status"], 200);
    let (results, requests) = client::run(&scenario).await;
    assert_eq!(
        json!(results),
        json!([
            {"outcome": {"error": "RemoteProtocolError"}, "sleeps": []},
            {"outcome": {"error": "CircuitOpenError", "message": "circuit open for host '127.0.0.1'"}, "sleeps": []},
        ])
    );
    assert_eq!(
        requests,
        json!({"/drop": [{"method": "GET", "target": "/drop", "headers": [], "body": ""}]})
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn the_egress_guard_refuses_private_destinations_before_any_connection() {
    use tempest_rust_sdk::http_client::{
        HttpClient, HttpClientError, HttpClientOptions, RequestOptions,
    };

    let server: fake_http::FakeHttp = fake_http::FakeHttp::start(&json!({})).await;
    let resolver: Resolver = Arc::new(|_host: String| {
        Box::pin(async move { Ok(vec!["127.0.0.1".parse::<IpAddr>().expect("address")]) })
    });
    let client: HttpClient = HttpClient::new(HttpClientOptions {
        egress: Some(EgressGuard::new(EgressGuardOptions {
            allow_private_networks: false,
            resolver,
        })),
        ..HttpClientOptions::default()
    })
    .expect("client");
    for url in [
        format!("http://127.0.0.1:{}/x", server.port),
        format!("http://rebound.test:{}/x", server.port),
        "ftp://example.com/".to_owned(),
    ] {
        let outcome = client.get(&url, RequestOptions::default()).await;
        assert!(
            matches!(outcome, Err(HttpClientError::BlockedDestination(_))),
            "{url}: {outcome:?}"
        );
    }
    assert_eq!(server.requests(), json!({}));
}

#[tokio::test]
#[should_panic(expected = "requests to paths without a script: [\"GET /stray\"]")]
async fn a_request_nobody_scripted_fails_the_test() {
    let server: fake_http::FakeHttp = fake_http::FakeHttp::start(&json!({"/known": []})).await;
    let base: String = format!("http://127.0.0.1:{}", server.port);
    let client: tempest_rust_sdk::http_client::reqwest::Client =
        tempest_rust_sdk::http_client::reqwest::Client::new();
    assert!(client.get(format!("{base}/known")).send().await.is_ok());
    assert!(client.get(format!("{base}/stray")).send().await.is_err());
    drop(server);
}

#[tokio::test]
async fn the_ports_of_the_tests_are_theirs_alone() {
    let refused = |port: u16| async move {
        tokio::net::TcpStream::connect(("127.0.0.1", port))
            .await
            .expect_err("nobody listens")
            .kind()
    };
    let closed: u16 = ports::closed_port();
    assert_eq!(closed, ports::closed_port());
    assert_eq!(refused(closed).await, std::io::ErrorKind::ConnectionRefused);
    assert!(std::net::TcpListener::bind(("127.0.0.1", closed)).is_err());

    let (held, address) = ports::reserve(std::net::Ipv4Addr::LOCALHOST);
    let (_other, second) = ports::reserve(std::net::Ipv4Addr::LOCALHOST);
    assert_ne!(address, second);
    assert_eq!(
        refused(address.port()).await,
        std::io::ErrorKind::ConnectionRefused
    );
    let listener = tokio::net::TcpListener::bind(address).await;
    assert!(listener.is_ok(), "the server it is kept for can listen");
    drop(held);
}
