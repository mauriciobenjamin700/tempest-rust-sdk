//! `run_server` on a real socket, and the health routes' options.
#![cfg(feature = "api")]

use std::time::Duration;

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::extract::Request;
use axum::http::StatusCode;
use axum::routing;
use serde_json::Value;
use tempest_rust_sdk::api::{
    DEFAULT_HOST, DEFAULT_PORT, HealthRouterOptions, ServerOptions, get_client_ip_from_scope,
    health_check, make_health_router, run_server,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tower::ServiceExt;

fn health(options: HealthRouterOptions) -> Router {
    make_health_router(options).expect("valid options")
}

async fn get(app: Router, path: &str) -> (StatusCode, Value) {
    let response = app
        .oneshot(Request::get(path).body(Body::empty()).expect("request"))
        .await
        .expect("infallible");
    let status: StatusCode = response.status();
    let bytes = to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("body");
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

#[test]
fn the_default_address_is_loopback_8000() {
    assert_eq!((DEFAULT_HOST, DEFAULT_PORT), ("127.0.0.1", 8000));
    let options = ServerOptions {
        host: Some("0.0.0.0".to_owned()),
        port: Some(9000),
    };
    assert_eq!(options.address(), "0.0.0.0:9000");
}

#[tokio::test(flavor = "multi_thread")]
async fn run_server_answers_on_the_bound_port() {
    let port: u16 = std::net::TcpListener::bind("127.0.0.1:0")
        .expect("free port")
        .local_addr()
        .expect("address")
        .port();
    let server = tokio::spawn(async move {
        let app: Router = health(HealthRouterOptions::default()).route(
            "/ip",
            routing::get(|request: Request| async move {
                get_client_ip_from_scope(request.headers(), request.extensions(), None)
            }),
        );
        run_server(
            app,
            &ServerOptions {
                host: None,
                port: Some(port),
            },
        )
        .await
    });
    let mut stream: Option<TcpStream> = None;
    for _ in 0..200 {
        if let Ok(connected) = TcpStream::connect(("127.0.0.1", port)).await {
            stream = Some(connected);
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let mut stream: TcpStream = stream.expect("the server accepts connections");
    stream
        .write_all(b"GET /health/liveness HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
        .await
        .expect("write");
    let mut answer: String = String::new();
    stream.read_to_string(&mut answer).await.expect("read");
    let mut stream: TcpStream = TcpStream::connect(("127.0.0.1", port))
        .await
        .expect("connects");
    stream
        .write_all(b"GET /ip HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
        .await
        .expect("write");
    let mut peer: String = String::new();
    stream.read_to_string(&mut peer).await.expect("read");
    server.abort();
    assert!(answer.starts_with("HTTP/1.1 200 OK"), "{answer}");
    assert!(answer.ends_with(r#"{"status":"ok"}"#), "{answer}");
    assert!(
        peer.ends_with("\r\n\r\n127.0.0.1"),
        "the peer reaches the app: {peer}"
    );
}

#[tokio::test]
async fn a_slow_check_times_out_as_unhealthy() {
    let app: Router = health(HealthRouterOptions {
        checks: [
            (
                "slow".to_owned(),
                health_check(|| async {
                    tokio::time::sleep(Duration::from_secs(5)).await;
                    true
                }),
            ),
            ("fast".to_owned(), health_check(|| async { true })),
        ]
        .into_iter()
        .collect(),
        timeout: Some(Duration::from_millis(20)),
        ..HealthRouterOptions::default()
    });
    let (status, body) = get(app, "/health/readiness").await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(
        body.to_string(),
        r#"{"status":"not_ready","checks":{"slow":false,"fast":true}}"#
    );
}

#[tokio::test]
async fn no_check_is_ready_and_hidden_checks_stay_hidden() {
    let (status, body) = get(health(HealthRouterOptions::default()), "/health/readiness").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body.to_string(), r#"{"status":"ready","checks":{}}"#);
    let hidden: Router = health(HealthRouterOptions {
        checks: [("cache".to_owned(), health_check(|| async { false }))]
            .into_iter()
            .collect(),
        expose_checks: false,
        prefix: String::new(),
        ..HealthRouterOptions::default()
    });
    let (status, body) = get(hidden, "/readiness").await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(body.to_string(), r#"{"status":"not_ready"}"#);
}

#[test]
fn a_zero_timeout_is_refused() {
    let error = make_health_router::<()>(HealthRouterOptions {
        timeout: Some(Duration::ZERO),
        ..HealthRouterOptions::default()
    })
    .expect_err("zero timeout");
    assert_eq!(error.to_string(), "timeout must be positive or None, got 0");
}
