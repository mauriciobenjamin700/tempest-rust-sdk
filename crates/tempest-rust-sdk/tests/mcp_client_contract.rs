//! Contract tests: `McpToolset` makes of an answer what Python v1.0.0
//! makes, over a server that replays the raw results of
//! `tests/fixtures/mcp.json`. What a connection does on its own (time
//! limits, redirects, subprocesses, secrets) has no fixture and is tested
//! against this SDK's own endpoint or a small shell script.
#![cfg(feature = "mcp")]

mod mcp_support;

use std::collections::{BTreeMap, HashSet};
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::extract::{Request, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{any, post};
use axum::{Json, Router};
use mcp_support::{any_host, by_header, fixtures, list, orders_app, text};
use serde_json::{Map, Value, json};
use tempest_rust_sdk::agents::{
    AgentArtifact, AgentContext, AgentTool, AgentToolError, ToolError, ToolResult,
};
use tempest_rust_sdk::mcp::{
    McpConnectionError, McpHttpOptions, McpStdioOptions, McpToolset, McpToolsetError,
    MountMcpOptions,
};

/// Serve `app` on a free port of this machine.
async fn serve(app: Router) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("a free port");
    let address: SocketAddr = listener.local_addr().expect("an address");
    tokio::spawn(async move { axum::serve(listener, app).await });
    format!("http://{address}/mcp")
}

/// A server that answers every call with `answer`.
async fn replay(State(answer): State<Value>, Json(message): Json<Value>) -> Response {
    let id: &Value = &message["id"];
    let result: Value = match text(&message["method"]) {
        "initialize" => json!({
            "protocolVersion": "2025-06-18",
            "capabilities": {"tools": {}},
            "serverInfo": {"name": "replay", "version": "1"},
        }),
        "tools/list" => json!({"tools": [
            {"name": "draw", "inputSchema": {"type": "object"}},
            {"name": "other", "description": "Other.", "inputSchema": {"type": "object"}},
        ]}),
        "tools/call" => {
            if let Some(error) = answer.get("error") {
                return Json(json!({"jsonrpc": "2.0", "id": id, "error": error})).into_response();
            }
            answer["result"].clone()
        }
        _ => return StatusCode::ACCEPTED.into_response(),
    };
    Json(json!({"jsonrpc": "2.0", "id": id, "result": result})).into_response()
}

async fn replaying(answer: Value) -> String {
    serve(Router::new().route("/mcp", post(replay)).with_state(answer)).await
}

fn http(url: &str, options: McpHttpOptions) -> McpToolset {
    McpToolset::http(url, "art", options).expect("a valid server")
}

fn as_user(user: &str) -> McpHttpOptions {
    McpHttpOptions {
        headers: vec![("X-User".to_owned(), user.to_owned())],
        ..McpHttpOptions::default()
    }
}

async fn tool(toolset: &McpToolset, name: &str) -> AgentTool {
    toolset
        .tools()
        .await
        .expect("the tools")
        .into_iter()
        .find(|tool| tool.name == name)
        .expect("the tool is listed")
}

fn arguments(value: Value) -> Map<String, Value> {
    match value {
        Value::Object(arguments) => arguments,
        _ => Map::new(),
    }
}

async fn invoke(tool: &AgentTool, asked: &str) -> Result<ToolResult, ToolError> {
    tool.invoke(arguments(json!({"text": asked})), AgentContext::default())
        .await
}

/// The text a failure was written for the model in.
fn curated(result: Result<ToolResult, ToolError>) -> String {
    result
        .expect_err("the call fails")
        .downcast_ref::<AgentToolError>()
        .expect("an error for the model")
        .to_string()
}

#[tokio::test]
async fn an_answer_is_translated_as_in_python() {
    let fixtures: Value = fixtures();
    for case in list(&fixtures["client"]) {
        let toolset: McpToolset = http(
            &replaying(case.clone()).await,
            McpHttpOptions {
                prefix: "art_".to_owned(),
                include: Some(HashSet::from(["draw".to_owned()])),
                ..McpHttpOptions::default()
            },
        );
        toolset.connect().await.expect("connected");
        let tools: Vec<AgentTool> = toolset.tools().await.expect("the tools");
        assert_eq!(tools.len(), 1);
        assert_eq!(tools[0].name, text(&case["tool"]));
        assert_eq!(tools[0].description, text(&case["description"]));
        let context: AgentContext = AgentContext::default();
        context.add_artifact(AgentArtifact::new("draw.png", "image/png", "old"));
        let result: Result<ToolResult, ToolError> = tools[0]
            .invoke(arguments(json!({"text": "x"})), context)
            .await;
        if let Some(refused) = case.get("refused") {
            assert_eq!(curated(result), text(refused));
        } else {
            let result: ToolResult = result.expect("a result");
            let artifacts: Vec<Value> = result
                .artifacts
                .iter()
                .map(|artifact| {
                    json!({
                        "name": artifact.name,
                        "media_type": artifact.media_type,
                        "data": String::from_utf8_lossy(&artifact.data),
                        "description": artifact.description,
                    })
                })
                .collect();
            assert_eq!(result.text, text(&case["text"]));
            assert_eq!(json!(artifacts), case["artifacts"]);
        }
        toolset.disconnect().await;
    }
}

#[tokio::test]
async fn an_artifact_a_server_names_stays_a_plain_file_name() {
    let blob = |uri: &str| -> Value {
        json!({"type": "resource", "resource": {"uri": uri, "blob": "aGk="}})
    };
    let answer: Value = json!({"result": {"content": [
        blob("file:///a/..%5C..%5Cboot.ini"),
        blob("file:///a/x%0Ay.txt"),
    ]}});
    let toolset: McpToolset = http(&replaying(answer).await, McpHttpOptions::default());
    toolset.connect().await.expect("connected");
    let result: ToolResult = invoke(&tool(&toolset, "draw").await, "x")
        .await
        .expect("a result");
    let names: Vec<&str> = result
        .artifacts
        .iter()
        .map(|artifact| artifact.name.as_str())
        .collect();
    assert_eq!(names, [".._.._boot.ini", "x_y.txt"]);
    toolset.disconnect().await;
}

#[tokio::test]
async fn the_tools_of_this_sdk_cross_the_wire_and_back() {
    let url: String = serve(orders_app(by_header(), MountMcpOptions::default())).await;
    let toolset: McpToolset = http(&url, as_user("carol"));
    assert!(!toolset.connected());
    assert_eq!(
        toolset.tools().await.expect_err("closed").to_string(),
        "MCP toolset 'art' is not connected"
    );
    toolset.connect().await.expect("connected");
    toolset.connect().await.expect("still connected");
    assert!(toolset.connected());

    let echo: AgentTool = tool(&toolset, "echo_text").await;
    assert_eq!(echo.parameters, mcp_support::echo().parameters);
    assert_eq!(invoke(&echo, "olá").await.expect("a result").text, "olá");
    let whoami: AgentTool = tool(&toolset, "whoami").await;
    assert_eq!(invoke(&whoami, "").await.expect("a result").text, "carol");
    assert_eq!(curated(invoke(&echo, "refuse").await), "the shop is closed");
    let drawn: ToolResult = invoke(&echo, "art").await.expect("a result");
    assert_eq!(drawn.artifacts[2].name, "são paulo.csv");
    assert_eq!(drawn.artifacts[2].data.as_ref(), b"a,b");

    toolset.disconnect().await;
    toolset.disconnect().await;
    assert!(!toolset.connected());
    assert_eq!(
        curated(invoke(&echo, "x").await),
        "the MCP server 'art' is not connected"
    );
}

#[tokio::test]
async fn a_call_ends_with_its_limit_or_with_the_run() {
    let slow = |State(()): State<()>, Json(message): Json<Value>| async move {
        if message["method"] == "tools/call" {
            tokio::time::sleep(Duration::from_secs(5)).await;
        }
        replay(State(json!({"result": {"content": []}})), Json(message)).await
    };
    let url: String = serve(Router::new().route("/mcp", post(slow)).with_state(())).await;
    let toolset: McpToolset = http(
        &url,
        McpHttpOptions {
            timeout: Duration::from_millis(200),
            ..McpHttpOptions::default()
        },
    );
    toolset.connect().await.expect("connected");
    let draw: AgentTool = tool(&toolset, "draw").await;
    let begun: Instant = Instant::now();
    assert_eq!(
        curated(invoke(&draw, "x").await),
        "the MCP tool 'draw' on 'art' timed out after 0.2s"
    );
    assert!(begun.elapsed() < Duration::from_secs(2));

    let mut late: AgentContext = AgentContext::default();
    late.deadline = Some(tokio::time::Instant::now());
    assert_eq!(
        curated(draw.invoke(Map::new(), late).await),
        "no time left in this run to call the MCP tool 'draw'"
    );
    toolset.disconnect().await;
}

#[tokio::test]
async fn a_redirect_to_another_origin_takes_nothing_along() {
    let seen: Arc<Mutex<Vec<HeaderMap>>> = Arc::default();
    let elsewhere: String = serve(
        Router::new()
            .route(
                "/mcp",
                any(
                    |State(seen): State<Arc<Mutex<Vec<HeaderMap>>>>, request: Request| async move {
                        seen.lock().expect("a lock").push(request.headers().clone());
                    },
                ),
            )
            .with_state(Arc::clone(&seen)),
    )
    .await;
    let bouncer: String = serve(Router::new().route(
        "/mcp",
        any(move || async move { Redirect::temporary(&elsewhere) }),
    ))
    .await;
    let toolset: McpToolset = http(
        &bouncer,
        McpHttpOptions {
            token: Some("bearer-secret".to_owned()),
            headers: vec![("X-Token".to_owned(), "shared-secret".to_owned())],
            ..McpHttpOptions::default()
        },
    );
    let error: McpToolsetError = toolset.connect().await.expect_err("not followed");
    assert_eq!(error.to_string(), "the MCP server 'art' answered HTTP 307");
    assert!(seen.lock().expect("a lock").is_empty());
}

#[tokio::test]
async fn a_redirect_on_the_same_origin_is_followed() {
    let app: Router = orders_app(by_header(), any_host())
        .route("/old", any(|| async { Redirect::temporary("/mcp") }));
    let url: String = serve(app).await.replace("/mcp", "/old");
    let toolset: McpToolset = http(&url, as_user("ana"));
    toolset.connect().await.expect("connected");
    let whoami: AgentTool = tool(&toolset, "whoami").await;
    assert_eq!(invoke(&whoami, "").await.expect("a result").text, "ana");
    toolset.disconnect().await;
}

#[tokio::test]
async fn no_error_and_no_debug_shows_a_credential() {
    let options = || McpHttpOptions {
        token: Some("bearer-secret".to_owned()),
        headers: vec![("X-Token".to_owned(), "shared-secret".to_owned())],
        ..McpHttpOptions::default()
    };
    let assert_clean = |shown: String| {
        assert!(!shown.contains("secret"), "{shown}");
    };
    assert_clean(format!("{:?}", options()));
    let environment: BTreeMap<String, String> =
        BTreeMap::from([("API_KEY".to_owned(), "env-secret".to_owned())]);
    let stdio: McpStdioOptions = McpStdioOptions {
        env: environment,
        ..McpStdioOptions::default()
    };
    assert_clean(format!("{stdio:?}"));
    assert_clean(format!(
        "{:?}",
        McpToolset::stdio("x", ["--key=arg-secret"], "s", stdio)
    ));

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("a free port");
    let closed: SocketAddr = listener.local_addr().expect("an address");
    drop(listener);
    let refusing: String = serve(Router::new().route(
        "/mcp",
        any(|| async { (StatusCode::UNAUTHORIZED, "the secret you sent is wrong") }),
    ))
    .await;
    let failing: String = serve(Router::new().route(
        "/mcp",
        any(|| async { (StatusCode::BAD_GATEWAY, "secret upstream") }),
    ))
    .await;
    let page: String = serve(Router::new().route("/mcp", any(|| async { "secret page" }))).await;
    let cases: [(String, &str); 4] = [
        (
            format!("http://user:url-secret@{closed}/mcp?key=query-secret"),
            "cannot talk to the MCP server 'art'",
        ),
        (refusing, "the MCP server 'art' answered HTTP 401"),
        (failing, "the MCP server 'art' answered HTTP 502"),
        (page, "cannot talk to the MCP server 'art'"),
    ];
    for (url, expected) in cases {
        let toolset: McpToolset = http(&url, options());
        assert_clean(format!("{toolset:?}"));
        let error: McpToolsetError = toolset.connect().await.expect_err("refused");
        assert_eq!(error.to_string(), expected);
        assert_clean(format!("{error:?}"));
        assert!(!toolset.connected());
    }

    let mut unsendable: McpHttpOptions = options();
    unsendable.headers = vec![("X-Token".to_owned(), "secret\nx".to_owned())];
    let error: McpToolsetError =
        McpToolset::http("http://localhost/mcp", "art", unsendable).expect_err("refused");
    assert_clean(format!("{error} {error:?}"));
    for url in ["file:///etc/passwd", "nope", "ws://localhost"] {
        assert_eq!(
            McpToolset::http(url, "art", options()).expect_err("refused"),
            McpToolsetError::InvalidUrl {
                name: "art".to_owned()
            }
        );
    }
}

/// An MCP server in `sh`: it answers its process id and what it sees of
/// the environment, and leaves without a word when asked to `die`.
#[cfg(unix)]
const SHELL_SERVER: &str = r#"
while IFS= read -r line; do
    id=${line#*\"id\":}
    id=${id%%[,\}]*}
    case $line in
        *'"initialize"'*)
            result='{"protocolVersion":"2025-06-18","capabilities":{"tools":{}},"serverInfo":{"name":"sh","version":"1"}}' ;;
        *'"tools/list"'*)
            result='{"tools":[{"name":"env","inputSchema":{"type":"object"}}]}' ;;
        *'die'*)
            exit 3 ;;
        *'"tools/call"'*)
            result="{\"content\":[{\"type\":\"text\",\"text\":\"$$ $GIVEN $CARGO_MANIFEST_DIR $PWD\"}]}" ;;
        *)
            continue ;;
    esac
    printf '{"jsonrpc":"2.0","id":%s,"result":%s}\n' "$id" "$result"
done
"#;

#[cfg(unix)]
fn shell(script: &str) -> McpToolset {
    McpToolset::stdio(
        "sh",
        ["-c", script],
        "sh",
        McpStdioOptions {
            env: BTreeMap::from([("GIVEN".to_owned(), "given".to_owned())]),
            cwd: Some("/".into()),
            ..McpStdioOptions::default()
        },
    )
}

#[cfg(unix)]
fn is_running(process: &str) -> bool {
    std::process::Command::new("kill")
        .args(["-0", process])
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

#[cfg(unix)]
#[tokio::test]
async fn a_subprocess_lives_as_long_as_the_connection() {
    let toolset: McpToolset = shell(SHELL_SERVER);
    toolset.connect().await.expect("connected");
    let env: AgentTool = tool(&toolset, "env").await;
    let seen: String = invoke(&env, "x").await.expect("a result").text;
    let seen: Vec<&str> = seen.split(' ').collect();
    assert_eq!(seen[1..], ["given", "", "/"]);
    let process: &str = seen[0];
    assert!(is_running(process));
    toolset.disconnect().await;
    assert!(!is_running(process));

    toolset.connect().await.expect("connected again");
    assert_eq!(
        curated(
            invoke(&env, "x")
                .await
                .and(Err(AgentToolError::new("up").into()))
        ),
        "up"
    );
    let broken: ToolError = invoke(&env, "die").await.expect_err("the server left");
    assert_eq!(
        broken.downcast_ref::<McpConnectionError>(),
        Some(&McpConnectionError {
            server: "sh".to_owned()
        })
    );
    toolset.disconnect().await;
}

#[cfg(unix)]
#[tokio::test]
async fn a_subprocess_that_ignores_the_end_is_killed() {
    let stubborn: String = format!("{SHELL_SERVER}\nsleep 10 &\nwait");
    let toolset: McpToolset = shell(&stubborn);
    toolset.connect().await.expect("connected");
    let seen: String = invoke(&tool(&toolset, "env").await, "x")
        .await
        .expect("a result")
        .text;
    let process: &str = seen.split(' ').next().expect("a process id");
    toolset.disconnect().await;
    assert!(!is_running(process));
}

#[cfg(unix)]
#[tokio::test]
async fn a_command_that_does_not_speak_mcp_fails_to_connect() {
    let missing: McpToolset = McpToolset::stdio(
        "/no/such/command",
        Vec::<String>::new(),
        "gone",
        McpStdioOptions::default(),
    );
    assert_eq!(
        missing.connect().await.expect_err("refused").to_string(),
        "the MCP server 'gone' did not start: entity not found"
    );
    assert_eq!(
        shell("exit 0").connect().await.expect_err("refused"),
        McpToolsetError::Failed {
            name: "sh".to_owned()
        }
    );
}
