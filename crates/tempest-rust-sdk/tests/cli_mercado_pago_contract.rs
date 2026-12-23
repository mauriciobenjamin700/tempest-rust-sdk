//! Contract tests: `tempest mercado-pago simulate-webhook` answers and sends
//! what Python v1.0.0 does.
//!
//! `tests/fixtures/cli_mercado_pago.json` is recorded by
//! `scripts/python_cli_mercado_pago_fixtures.py` against one local server.
//! Here the same routes are served by axum on the loopback.
#![cfg(all(feature = "cli", feature = "mercado-pago", feature = "api"))]

mod ports;

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, Method, StatusCode, Uri, header};
use serde_json::{Value, json};
use tempest_rust_sdk::cli::{CliIo, DEFAULT_SECRET_ENV, DEFAULT_WEBHOOK_URL, Tempest};
use tempest_rust_sdk::integrations::payment::mercado_pago::{
    MERCADO_PAGO_REQUEST_ID_HEADER, MERCADO_PAGO_SIGNATURE_HEADER, SignedIds,
    VerifySignatureOptions, verify_signature,
};

const FIXTURES: &str = include_str!("fixtures/cli_mercado_pago.json");
const SECRET: &str = "mp-cli-fixture";

fn fixtures() -> Value {
    serde_json::from_str(FIXTURES).expect("fixture is valid JSON")
}

fn text(value: &Value) -> &str {
    value.as_str().expect("string")
}

fn list(value: &Value) -> &Vec<Value> {
    value.as_array().expect("array")
}

#[derive(Clone)]
struct Stub {
    routes: Arc<Vec<Value>>,
    received: Arc<Mutex<Vec<Value>>>,
}

fn header_of<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers.get(name).map(|value| value.to_str().expect("text"))
}

async fn answer(
    State(stub): State<Stub>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> (StatusCode, [(header::HeaderName, &'static str); 2], String) {
    let mut found: Value = json!({
        "method": method.as_str(),
        "target": uri.to_string(),
        "body": String::from_utf8(body.to_vec()).expect("utf-8"),
    });
    if let Some(signature) = header_of(&headers, MERCADO_PAGO_SIGNATURE_HEADER) {
        let request_id: &str =
            header_of(&headers, MERCADO_PAGO_REQUEST_ID_HEADER).expect("a request id");
        let data_id: &str = uri
            .query()
            .expect("a query")
            .split('&')
            .find_map(|pair| pair.strip_prefix("data.id="))
            .expect("an id");
        let ids: SignedIds<'_> = SignedIds {
            data_id,
            request_id,
        };
        found["content_type"] = json!(header_of(&headers, "content-type"));
        found["uuid"] = json!(
            uuid::Uuid::parse_str(request_id)
                .is_ok_and(|uuid| uuid.get_version_num() == 4 && uuid.to_string() == request_id)
        );
        found["verified"] = json!(verify_signature(
            SECRET,
            signature,
            ids,
            &VerifySignatureOptions::default()
        ));
    }
    stub.received.lock().expect("lock").push(found);
    let (status, body): (u16, String) = stub
        .routes
        .iter()
        .find(|route| text(&route[0]) == method.as_str() && text(&route[1]) == uri.path())
        .map_or_else(
            || (404, "{\"detail\":\"Not Found\"}".to_owned()),
            |route| {
                let status: u64 = route[2].as_u64().expect("status");
                (
                    u16::try_from(status).expect("status"),
                    text(&route[3]).to_owned(),
                )
            },
        );
    (
        StatusCode::from_u16(status).expect("status"),
        [
            (header::CONTENT_TYPE, "application/json"),
            (header::LOCATION, "/webhooks/mercado-pago"),
        ],
        body,
    )
}

struct Outcome {
    stdout: String,
    stderr: String,
    exit_code: i32,
}

fn run(args: &[String], cwd: PathBuf, env: BTreeMap<String, String>) -> Outcome {
    let mut stdin: &[u8] = b"";
    let (mut stdout, mut stderr): (Vec<u8>, Vec<u8>) = (Vec::new(), Vec::new());
    let mut io: CliIo<'_> = CliIo {
        cwd,
        env,
        stdin: &mut stdin,
        stdin_interactive: false,
        stdout: &mut stdout,
        stderr: &mut stderr,
    };
    let full: Vec<String> = ["tempest", "mercado-pago", "simulate-webhook"]
        .map(str::to_owned)
        .into_iter()
        .chain(args.iter().cloned())
        .collect();
    let exit_code: i32 = Tempest::new().run_with(full, &mut io);
    Outcome {
        stdout: String::from_utf8(stdout).expect("utf-8"),
        stderr: String::from_utf8(stderr).expect("utf-8"),
        exit_code,
    }
}

/// The part of a recorded error that does not come from Python's own
/// libraries, or `None` when the whole text is the command's.
fn own_words(name: &str) -> Option<&'static str> {
    match name {
        "missing_file" => Some("error: cannot read --secret-file absent: "),
        "missing_order" => Some("error: cannot read --order-json absent: "),
        "broken_order" => Some("error: cannot read --order-json order.json: "),
        "unreachable" => Some("error: could not reach http://127.0.0.1:<closed>/x: "),
        _ => None,
    }
}

#[test]
fn the_defaults_match_python() {
    let fixture: Value = fixtures();
    assert_eq!(text(&fixture["default_url"]), DEFAULT_WEBHOOK_URL);
    assert_eq!(text(&fixture["default_secret_env"]), DEFAULT_SECRET_ENV);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn every_case_matches_python() {
    let fixture: Value = fixtures();
    let stub: Stub = Stub {
        routes: Arc::new(list(&fixture["routes"]).clone()),
        received: Arc::default(),
    };
    let listener: tokio::net::TcpListener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
        .await
        .expect("binds");
    let server: String = format!("http://{}", listener.local_addr().expect("address"));
    let closed: String = ports::closed_port().to_string();
    let app: Router = Router::new().fallback(answer).with_state(stub.clone());
    tokio::spawn(async move { axum::serve(listener, app).await });
    for (index, case) in list(&fixture["cases"]).iter().enumerate() {
        let name: &str = text(&case["name"]);
        let cwd: PathBuf =
            std::env::temp_dir().join(format!("trs-cli-mp-{}-{index}", std::process::id()));
        fs::create_dir_all(&cwd).expect("creates");
        for (file, content) in case["files"].as_object().expect("files") {
            fs::write(cwd.join(file), text(content)).expect("writes");
        }
        let env: BTreeMap<String, String> =
            serde_json::from_value(case["env"].clone()).expect("env");
        let args: Vec<String> = list(&case["args"])
            .iter()
            .map(|arg| {
                text(arg)
                    .replace("<server>", &server)
                    .replace("<closed>", &closed)
            })
            .collect();
        stub.received.lock().expect("lock").clear();
        let root: PathBuf = cwd.clone();
        let outcome: Outcome = tokio::task::spawn_blocking(move || run(&args, root, env))
            .await
            .expect("runs");
        let _ = fs::remove_dir_all(&cwd);
        let masked = |text: &str| -> String {
            text.replace(&server, "<server>")
                .replace(&closed, "<closed>")
        };
        let (stdout, stderr): (String, String) = (masked(&outcome.stdout), masked(&outcome.stderr));
        assert_eq!(json!(outcome.exit_code), case["exit_code"], "{name}");
        assert_eq!(
            Value::Array(stub.received.lock().expect("lock").clone()),
            case["received"],
            "{name}"
        );
        for secret in [SECRET, "another"] {
            assert!(!format!("{stdout}{stderr}").contains(secret), "{name}");
        }
        if matches!(name, "secret_option" | "zero_amount") {
            assert!(stdout.is_empty() && !stderr.is_empty(), "{name}");
            continue;
        }
        assert_eq!(stdout, text(&case["stdout"]), "{name}");
        match own_words(name) {
            Some(words) => {
                assert!(text(&case["stderr"]).starts_with(words), "{name}");
                assert!(
                    stderr.starts_with(words) && stderr.len() > words.len() + 1,
                    "{name}: {stderr}"
                );
            }
            None => assert_eq!(stderr, text(&case["stderr"]), "{name}"),
        }
    }
}

/// Python signs with a secret of blanks and the route answers `401`.
#[test]
fn a_blank_secret_is_a_usage_error() {
    let args: Vec<String> = ["--order-id", "ORD01"].map(str::to_owned).to_vec();
    let env: BTreeMap<String, String> =
        BTreeMap::from([(DEFAULT_SECRET_ENV.to_owned(), "  ".to_owned())]);
    let outcome: Outcome = run(&args, std::env::temp_dir(), env);
    assert_eq!(outcome.exit_code, 2, "{}", outcome.stderr);
    assert!(outcome.stdout.is_empty());
    assert!(outcome.stderr.starts_with("error: "));
}

/// An id typed with a slash or dots stays one segment: Python puts it raw in
/// the control route.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_order_id_cannot_change_the_control_route() {
    let stub: Stub = Stub {
        routes: Arc::default(),
        received: Arc::default(),
    };
    let listener: tokio::net::TcpListener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
        .await
        .expect("binds");
    let server: String = format!("http://{}", listener.local_addr().expect("address"));
    let app: Router = Router::new().fallback(answer).with_state(stub.clone());
    tokio::spawn(async move { axum::serve(listener, app).await });
    let args: Vec<String> = [
        "--fake-api",
        &server,
        "--order-id",
        "a/../b?c",
        "--transition",
        "pay",
    ]
    .map(str::to_owned)
    .to_vec();
    let env: BTreeMap<String, String> =
        BTreeMap::from([(DEFAULT_SECRET_ENV.to_owned(), SECRET.to_owned())]);
    let outcome: Outcome =
        tokio::task::spawn_blocking(move || run(&args, std::env::temp_dir(), env))
            .await
            .expect("runs");
    assert_eq!(outcome.exit_code, 2);
    assert_eq!(
        stub.received.lock().expect("lock")[0]["target"],
        "/_fake/orders/a%2F..%2Fb%3Fc/pay"
    );
}
