//! What the MCP tests share: the app the Python fixtures were recorded
//! against, and raw requests to it.

#![allow(dead_code)]

use std::time::Duration;

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::request::Parts;
use axum::http::{HeaderMap, Request, StatusCode};
use axum::response::Response;
use serde_json::{Map, Value, json};
use tempest_rust_sdk::agents::{
    AgentArtifact, AgentContext, AgentTool, AgentToolError, ToolResult,
};
use tempest_rust_sdk::exceptions::{AppError, UnauthorizedException};
use tempest_rust_sdk::mcp::{
    AddAgentToolsOptions, AllowedHosts, McpAccess, McpServer, MountMcpOptions, add_agent_tools,
    mcp_principal, mount_mcp,
};
use tower::ServiceExt;

/// The text of the failure no client may read.
pub const SECRET: &str = "postgres://admin:hunter2@db/prod";

/// Who calls.
pub struct User {
    pub sub: String,
}

pub fn fixtures() -> Value {
    serde_json::from_str(include_str!("../fixtures/mcp.json")).expect("fixture is valid JSON")
}

pub fn list(value: &Value) -> &Vec<Value> {
    value.as_array().expect("a list")
}

pub fn text(value: &Value) -> &str {
    value.as_str().expect("a text")
}

/// The `echo_text` of the fixtures: the text picks what it does.
pub fn echo() -> AgentTool {
    AgentTool::new(
        "echo_text",
        "Echo.",
        json!({
            "type": "object",
            "properties": {"text": {"type": "string"}},
            "required": ["text"],
        }),
        |arguments: Map<String, Value>, _context: AgentContext| async move {
            let asked: String = arguments
                .get("text")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            let mut result: ToolResult = ToolResult::from(asked.clone());
            match asked.as_str() {
                "refuse" => return Err(AgentToolError::new("the shop is closed").into()),
                "boom" => return Err(std::io::Error::other(SECRET).into()),
                "panic" => panic!("{SECRET}"),
                "slow" => tokio::time::sleep(Duration::from_secs(5)).await,
                "art" => {
                    "drawn".clone_into(&mut result.text);
                    result.artifacts = vec![
                        AgentArtifact::new("chart.png", "image/png", "png"),
                        AgentArtifact::new("a.wav", "audio/wav", "wav"),
                        AgentArtifact::new("são paulo.csv", "text/csv", "a,b"),
                    ];
                }
                _ => {}
            }
            Ok(result)
        },
    )
}

/// The `sub` of the caller.
pub fn whoami() -> AgentTool {
    AgentTool::new(
        "whoami",
        "Who is calling.",
        json!({"type": "object", "properties": {}}),
        |_arguments: Map<String, Value>, _context: AgentContext| async move {
            Ok(mcp_principal::<User>()?.sub.clone())
        },
    )
}

/// The server of the fixtures.
pub fn orders_server() -> McpServer {
    let mut server: McpServer =
        McpServer::new("orders", "1.2.3").with_instructions("Ask about orders.");
    add_agent_tools(
        &mut server,
        [echo(), whoami()],
        AddAgentToolsOptions {
            timeout: Some(Duration::from_millis(300)),
        },
    );
    server
}

/// The caller of `x-user`, or a `401`.
pub fn by_header() -> McpAccess {
    McpAccess::principal(|parts: &Parts| {
        let sub: Option<String> = parts
            .headers
            .get("x-user")
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned);
        async move {
            let sub: String = sub.ok_or_else(UnauthorizedException::default)?;
            Ok::<_, AppError>(Some(User { sub }))
        }
    })
}

pub fn orders_app(access: McpAccess, options: MountMcpOptions) -> Router {
    mount_mcp(Router::new(), orders_server(), access, options)
}

pub fn any_host() -> MountMcpOptions {
    MountMcpOptions {
        allowed_hosts: AllowedHosts::Any,
        ..MountMcpOptions::default()
    }
}

/// A request of the fixtures.
pub fn request(method: &str, headers: &Value, body: String) -> Request<Body> {
    let mut request = Request::builder()
        .method(method)
        .uri("/mcp")
        .header("host", "localhost");
    for (name, value) in headers.as_object().expect("headers") {
        request = request.header(name, text(value));
    }
    request.body(Body::from(body)).expect("a valid request")
}

/// The usual headers, with `more` over them.
pub fn headers(more: &Value) -> Value {
    let mut headers: Value = json!({
        "accept": "application/json, text/event-stream",
        "content-type": "application/json",
        "mcp-protocol-version": "2025-06-18",
        "x-user": "ana",
    });
    for (name, value) in more.as_object().expect("headers") {
        headers[name] = value.clone();
    }
    headers
}

pub fn call(name: &str, arguments: &Value) -> String {
    json!({
        "jsonrpc": "2.0",
        "id": 7,
        "method": "tools/call",
        "params": {"name": name, "arguments": arguments},
    })
    .to_string()
}

/// An answer, its messages read out of the event stream.
#[derive(Debug)]
pub struct Answer {
    pub status: StatusCode,
    pub headers: HeaderMap,
    pub body: String,
    pub messages: Vec<Value>,
}

impl Answer {
    pub fn media_type(&self) -> &str {
        self.headers
            .get("content-type")
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.split(';').next())
            .unwrap_or_default()
    }

    /// The text of the first block of a call.
    pub fn first_text(&self) -> &str {
        text(&self.messages[0]["result"]["content"][0]["text"])
    }
}

pub async fn send(app: &Router, request: Request<Body>) -> Answer {
    let response: Response = app.clone().oneshot(request).await.expect("infallible");
    let (parts, body) = response.into_parts();
    let bytes = to_bytes(body, usize::MAX).await.expect("a whole body");
    let body: String = String::from_utf8(bytes.to_vec()).expect("UTF-8");
    let mut answer: Answer = Answer {
        status: parts.status,
        headers: parts.headers,
        messages: Vec::new(),
        body,
    };
    answer.messages = match answer.media_type() {
        "text/event-stream" => answer
            .body
            .lines()
            .filter_map(|line| line.strip_prefix("data:"))
            .filter(|data| !data.trim().is_empty())
            .map(|data| serde_json::from_str(data).expect("a message"))
            .collect(),
        "application/json" if !answer.body.is_empty() => {
            vec![serde_json::from_str(&answer.body).expect("JSON")]
        }
        _ if answer.body.is_empty() => Vec::new(),
        _ => vec![Value::String(answer.body.clone())],
    };
    answer
}
