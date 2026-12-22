//! What reaches the log at `DEBUG` when MCP is in use: never a credential,
//! a URL, an argument, a result or the body of a refusal. A binary of its
//! own, because the subscriber is the one of the whole process.
#![cfg(feature = "mcp")]

mod mcp_support;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::http::StatusCode;
use axum::routing::any;
use mcp_support::{any_host, by_header, orders_app};
use serde_json::{Map, Value, json};
use tempest_rust_sdk::agents::{AgentContext, AgentTool};
use tempest_rust_sdk::mcp::{McpHttpOptions, McpToolset};

/// What the process logged.
#[derive(Clone, Default)]
struct Log(Arc<Mutex<Vec<u8>>>);

impl Log {
    fn text(&self) -> String {
        String::from_utf8_lossy(&self.0.lock().expect("a lock")).into_owned()
    }
}

impl std::io::Write for Log {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().expect("a lock").extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Serve `app` on a free port of this machine.
async fn serve(app: Router) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("a free port");
    let address = listener.local_addr().expect("an address");
    tokio::spawn(async move { axum::serve(listener, app).await });
    format!("http://{address}/mcp?key=query-secret")
}

fn toolset(url: &str) -> McpToolset {
    McpToolset::http(
        url,
        "art",
        McpHttpOptions {
            token: Some("bearer-secret".to_owned()),
            headers: vec![("X-User".to_owned(), "user-secret".to_owned())],
            timeout: Duration::from_millis(500),
            ..McpHttpOptions::default()
        },
    )
    .expect("a valid server")
}

#[tokio::test]
async fn the_log_holds_no_credential_and_no_content() {
    let log: Log = Log::default();
    let writer: Log = log.clone();
    tracing::subscriber::set_global_default(
        tracing_subscriber::fmt()
            .with_max_level(tracing::Level::DEBUG)
            .with_writer(move || writer.clone())
            .finish(),
    )
    .expect("the only subscriber");

    let working: McpToolset = toolset(&serve(orders_app(by_header(), any_host())).await);
    working.connect().await.expect("connected");
    let tools: Vec<AgentTool> = working.tools().await.expect("the tools");
    for asked in ["argument-secret", "refuse", "boom", "panic", "slow"] {
        let arguments: Map<String, Value> = Map::from_iter([("text".to_owned(), json!(asked))]);
        let _ = tools[0].invoke(arguments, AgentContext::default()).await;
    }
    working.disconnect().await;

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("a free port");
    let closed = listener.local_addr().expect("an address");
    drop(listener);
    let answering = |status: StatusCode, media_type: &'static str| {
        serve(Router::new().route(
            "/mcp",
            any(move || async move {
                (
                    status,
                    [("content-type", media_type)],
                    "{\"a\": \"body-secret\"}",
                )
            }),
        ))
    };
    let failing: [String; 5] = [
        format!("http://user:url-secret@{closed}/mcp?key=query-secret"),
        answering(StatusCode::UNAUTHORIZED, "text/plain").await,
        answering(StatusCode::NOT_FOUND, "application/json").await,
        answering(StatusCode::OK, "application/json").await,
        answering(StatusCode::OK, "text/html").await,
    ];
    for url in &failing {
        toolset(url).connect().await.expect_err("refused");
    }
    tokio::time::sleep(Duration::from_millis(100)).await;

    let logged: String = log.text();
    assert_eq!(
        logged.matches("worker quit with fatal").count(),
        failing.len()
    );
    assert!(logged.contains("an MCP tool panicked"));
    let leaks: Vec<&str> = logged
        .lines()
        .filter(|line| {
            line.contains("secret")
                || line.contains("hunter2")
                || line.contains("the shop is closed")
        })
        .collect();
    assert!(leaks.is_empty(), "{leaks:#?}");
}
