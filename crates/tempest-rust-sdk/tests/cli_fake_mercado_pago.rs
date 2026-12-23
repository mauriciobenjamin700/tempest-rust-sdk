//! `tempest mercado-pago fake-api` in the real binary: what it prints, what
//! it serves and what its state file keeps.
#![cfg(all(
    feature = "cli",
    feature = "mercado-pago",
    feature = "api",
    feature = "testing"
))]

mod ports;

use std::net::Ipv4Addr;
use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;

use ports::reserve;
use serde_json::{Value, json};
use tempest_rust_sdk::cli::DEFAULT_FAKE_API_PORT;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::{Child, Command};
use tokio::time::timeout;

const PATIENCE: Duration = Duration::from_secs(20);

fn cases() -> Vec<Value> {
    let fixtures: Value =
        serde_json::from_str(include_str!("fixtures/fake_mercado_pago.json")).expect("fixture");
    fixtures["cli"].as_array().expect("array").clone()
}

fn fake_api(args: &[&str]) -> Command {
    let mut command: Command = Command::new(env!("CARGO_BIN_EXE_tempest"));
    command
        .args(["mercado-pago", "fake-api"])
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    command
}

/// The first line, which is only useful to who started it if it comes
/// before the server stops.
async fn first_line(child: &mut Child) -> String {
    let stdout = child.stdout.take().expect("stdout");
    timeout(PATIENCE, BufReader::new(stdout).lines().next_line())
        .await
        .expect("printed in time")
        .expect("read")
        .expect("a line")
}

async fn send(request: reqwest::RequestBuilder) -> Value {
    let deadline = tokio::time::Instant::now() + PATIENCE;
    loop {
        let attempt: reqwest::RequestBuilder = request.try_clone().expect("repeatable");
        match attempt.send().await {
            Ok(response) => return response.json().await.expect("JSON"),
            Err(error) => {
                assert!(tokio::time::Instant::now() < deadline, "{error}");
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        }
    }
}

#[tokio::test]
async fn it_serves_and_keeps_the_orders_across_a_restart() {
    let state: PathBuf =
        std::env::temp_dir().join(format!("tempest-mp-cli-{}.db", uuid::Uuid::new_v4()));
    let file: &str = state.to_str().expect("utf-8");
    let (held, address) = reserve(Ipv4Addr::LOCALHOST);
    let port: String = address.port().to_string();
    let client: reqwest::Client = reqwest::Client::builder()
        .no_proxy()
        .pool_max_idle_per_host(0)
        .build()
        .expect("a client");
    let create = || {
        client
            .post(format!("http://{address}/v1/orders"))
            .header("X-Idempotency-Key", "key-1")
            .json(&json!({
                "type": "online",
                "processing_mode": "automatic",
                "total_amount": "19.90",
                "external_reference": "order-1",
                "payer": {"email": "buyer@example.com"},
                "transactions": {"payments": [{
                    "amount": "19.90",
                    "payment_method": {"id": "pix", "type": "bank_transfer"},
                }]},
            }))
    };
    let mut made: Vec<Value> = Vec::new();
    for _ in 0..2 {
        let mut child: Child = fake_api(&["--port", &port, "--state-file", file])
            .spawn()
            .expect("started");
        let line: String = first_line(&mut child).await;
        let recorded: &Value = &cases()[0]["output"];
        let expected: String = recorded
            .as_str()
            .expect("text")
            .trim_end()
            .replace(&DEFAULT_FAKE_API_PORT.to_string(), &port);
        assert_eq!(line, format!("{expected}, state in {file}"));
        made.push(send(create()).await);
        child.kill().await.expect("stopped");
    }
    assert_eq!(made[0]["external_reference"], "order-1");
    assert_eq!(made[0], made[1]);
    drop(held);
    std::fs::remove_file(state).expect("removes");
}

#[tokio::test]
async fn a_port_that_is_not_one_is_a_usage_error() {
    let mut refused: usize = 0;
    for case in cases() {
        if case["exit_code"] == 0 {
            continue;
        }
        let args: Vec<&str> = case["args"]
            .as_array()
            .expect("array")
            .iter()
            .map(|arg| arg.as_str().expect("text"))
            .collect();
        let output = timeout(PATIENCE, fake_api(&args).output())
            .await
            .expect("in time")
            .expect("ran");
        assert_eq!(json!(output.status.code()), case["exit_code"], "{args:?}");
        assert!(output.stdout.is_empty());
        refused += 1;
    }
    assert_eq!(refused, 2);
}

/// A file that is not a state is refused before anything is served over it.
#[tokio::test]
async fn a_file_that_is_not_a_state_is_not_served() {
    let state: PathBuf =
        std::env::temp_dir().join(format!("tempest-mp-cli-{}.txt", uuid::Uuid::new_v4()));
    let content: String = "not a database, and nobody asked to replace it".repeat(100);
    std::fs::write(&state, &content).expect("written");
    let file: &str = state.to_str().expect("utf-8");
    let output = timeout(PATIENCE, fake_api(&["--state-file", file]).output())
        .await
        .expect("in time")
        .expect("ran");
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
    assert!(String::from_utf8_lossy(&output.stderr).contains("could not open the state file"));
    assert_eq!(std::fs::read_to_string(&state).expect("read"), content);
    std::fs::remove_file(state).expect("removes");
}
