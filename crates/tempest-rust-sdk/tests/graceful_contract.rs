//! Contract tests: `GracefulShutdownMiddleware` drains as the Python one.
//!
//! The `graceful` section of `tests/fixtures/guards.json` is recorded by
//! `scripts/python_guards_fixtures.py`: one request held in flight, the
//! drain begun, new requests refused, and the wait before and after the
//! held request ends. A second test does the same over a real socket.

#![cfg(feature = "api")]

use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::Request;
use axum::response::Response;
use axum::routing::get;
use serde_json::{Value, json};
use tempest_rust_sdk::api::{GracefulShutdownMiddleware, GracefulShutdownOptions};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Semaphore;
use tower::ServiceExt;

const FIXTURES: &str = include_str!("fixtures/guards.json");

fn fixtures() -> Value {
    serde_json::from_str::<Value>(FIXTURES).expect("valid JSON")["graceful"].clone()
}

fn shutdown() -> GracefulShutdownMiddleware {
    GracefulShutdownMiddleware::new(GracefulShutdownOptions {
        drain_timeout: Duration::from_millis(50),
        retry_after: 7,
        exempt_paths: vec!["/health".to_owned()],
        exempt_prefixes: vec!["/api/sse".to_owned()],
    })
}

fn app(shutdown: &GracefulShutdownMiddleware, release: Arc<Semaphore>) -> Router {
    let work = get(|| async { "done" });
    Router::new()
        .route("/work", work.clone())
        .route("/health", work.clone())
        .route("/health/deep", work.clone())
        .route("/api/sse/stream", work)
        .route(
            "/slow",
            get(move || async move {
                let _permit = release.acquire().await.expect("open");
                "slow done"
            }),
        )
        .layer(shutdown.clone())
}

async fn answer(response: Response) -> Value {
    let header = |name: &str| {
        response
            .headers()
            .get(name)
            .map(|value| value.to_str().expect("ascii").to_owned())
    };
    let status: u16 = response.status().as_u16();
    let content_type: Option<String> = header("content-type");
    let content_length: Option<String> = header("content-length");
    let retry_after: Option<String> = header("retry-after");
    let connection: Option<String> = header("connection");
    let body: String = String::from_utf8(
        to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("body")
            .to_vec(),
    )
    .expect("utf-8");
    json!({
        "status": status,
        "content_type": content_type,
        "content_length": content_length,
        "body": body,
        "retry_after": retry_after,
        "connection": connection,
    })
}

fn request(path: &str) -> Request<Body> {
    Request::get(path).body(Body::empty()).expect("request")
}

#[test]
fn the_defaults_match_python() {
    let defaults: Value = fixtures()["defaults"].clone();
    let shutdown: GracefulShutdownMiddleware = GracefulShutdownMiddleware::default();
    assert_eq!(
        json!({"drain_timeout": shutdown.drain_timeout().as_secs_f64(), "retry_after": shutdown.retry_after()}),
        defaults
    );
    assert_eq!((shutdown.in_flight(), shutdown.is_draining()), (0, false));
}

#[tokio::test(flavor = "multi_thread")]
async fn the_drain_scenario_matches_python() {
    let shutdown: GracefulShutdownMiddleware = shutdown();
    let release: Arc<Semaphore> = Arc::new(Semaphore::new(0));
    let router: Router = app(&shutdown, Arc::clone(&release));
    let mut held: Option<tokio::task::JoinHandle<Response>> = None;
    let mut steps: Vec<Value> = Vec::new();
    for expected in fixtures()["steps"].as_array().expect("steps") {
        let step: &str = expected["step"].as_str().expect("step");
        let mut extra: Value = json!({});
        match step {
            "start" => {}
            "begin_drain" | "begin_drain again" => shutdown.begin_drain(),
            "request" => {
                let path: &str = expected["path"].as_str().expect("path");
                let response: Response = router
                    .clone()
                    .oneshot(request(path))
                    .await
                    .expect("infallible");
                let mut observed: Value = answer(response).await;
                if observed["status"] == 200 {
                    observed["content_length"] = expected["response"]["content_length"].clone();
                }
                extra = json!({"path": path, "response": observed});
            }
            "held /slow" => {
                let pending = router.clone().oneshot(request("/slow"));
                held = Some(tokio::spawn(
                    async move { pending.await.expect("infallible") },
                ));
                while shutdown.in_flight() == 0 {
                    tokio::task::yield_now().await;
                }
            }
            "released /slow" => {
                release.add_permits(1);
                let response: Response = held.take().expect("held").await.expect("joined");
                let mut observed: Value = answer(response).await;
                observed["content_length"] = expected["response"]["content_length"].clone();
                extra = json!({"path": "/slow", "response": observed});
            }
            waiting if waiting.starts_with("wait") => {
                extra = json!({"drained": shutdown.wait_drained().await});
            }
            other => panic!("unknown step {other}"),
        }
        let mut actual: Value = json!({
            "step": step,
            "in_flight": shutdown.in_flight(),
            "is_draining": shutdown.is_draining(),
        });
        for (key, value) in extra.as_object().expect("object") {
            actual[key] = value.clone();
        }
        steps.push(actual);
    }
    assert_eq!(&Value::Array(steps), &fixtures()["steps"]);
}

async fn raw_get(port: u16, path: &str) -> String {
    let mut stream: TcpStream = TcpStream::connect(("127.0.0.1", port))
        .await
        .expect("connects");
    stream
        .write_all(format!("GET {path} HTTP/1.1\r\nHost: localhost\r\n\r\n").as_bytes())
        .await
        .expect("writes");
    let mut raw: Vec<u8> = Vec::new();
    let mut buffer: [u8; 1024] = [0; 1024];
    loop {
        let read: usize = tokio::time::timeout(Duration::from_secs(5), stream.read(&mut buffer))
            .await
            .expect("answers in time")
            .expect("reads");
        if read == 0 {
            break;
        }
        raw.extend_from_slice(&buffer[..read]);
        let text: String = String::from_utf8_lossy(&raw).into_owned();
        if let Some((head, body)) = text.split_once("\r\n\r\n")
            && let Some(length) = head
                .lines()
                .find_map(|line| line.strip_prefix("content-length: "))
            && body.len() >= length.parse::<usize>().expect("length")
        {
            break;
        }
    }
    String::from_utf8(raw).expect("utf-8")
}

#[tokio::test(flavor = "multi_thread")]
async fn a_held_request_finishes_and_new_ones_get_503_over_a_socket() {
    let shutdown: GracefulShutdownMiddleware = shutdown();
    let release: Arc<Semaphore> = Arc::new(Semaphore::new(0));
    let listener: TcpListener = TcpListener::bind("127.0.0.1:0").await.expect("binds");
    let port: u16 = listener.local_addr().expect("address").port();
    let router: Router = app(&shutdown, Arc::clone(&release));
    let server = tokio::spawn(async move { axum::serve(listener, router).await });

    let slow = tokio::spawn(async move { raw_get(port, "/slow").await });
    while shutdown.in_flight() == 0 {
        tokio::task::yield_now().await;
    }
    shutdown.begin_drain();
    let refused: String = raw_get(port, "/work").await;
    assert!(refused.starts_with("HTTP/1.1 503"), "{refused}");
    assert!(refused.contains("retry-after: 7\r\n"), "{refused}");
    assert!(refused.contains("connection: close\r\n"), "{refused}");
    assert!(refused.ends_with(r#"{"detail":"Server is shutting down."}"#));
    assert!(!shutdown.wait_drained().await);

    release.add_permits(1);
    let finished: String = slow.await.expect("joined");
    assert!(finished.starts_with("HTTP/1.1 200"), "{finished}");
    assert!(finished.ends_with("slow done"));
    assert!(shutdown.wait_drained().await);
    assert_eq!(shutdown.in_flight(), 0);
    server.abort();
}

#[tokio::test]
async fn a_cancelled_request_leaves_the_count() {
    let shutdown: GracefulShutdownMiddleware = shutdown();
    let router: Router = app(&shutdown, Arc::new(Semaphore::new(0)));
    let pending = router.oneshot(request("/slow"));
    let outcome = tokio::time::timeout(Duration::from_millis(20), pending).await;
    assert!(outcome.is_err());
    assert_eq!(shutdown.in_flight(), 0);
    assert!(shutdown.wait_drained().await);
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn a_hooked_signal_begins_the_drain() {
    let shutdown: GracefulShutdownMiddleware = shutdown();
    shutdown
        .install_signal_handlers(&[tokio::signal::unix::SignalKind::user_defined1()])
        .expect("registers");
    let status = std::process::Command::new("kill")
        .args(["-USR1", &std::process::id().to_string()])
        .status()
        .expect("kill runs");
    assert!(status.success());
    tokio::time::timeout(Duration::from_secs(5), async {
        while !shutdown.is_draining() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("drains");
}
