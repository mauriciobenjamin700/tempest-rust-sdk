# MCP: tools for other agents, and from them

The Model Context Protocol is how an AI client (Claude, an editor, another service)
finds and calls tools. This module does both sides:

- **Server.** `mount_mcp` serves your tools on a route of your axum app.
- **Client.** `McpToolset` connects to an MCP server and hands its tools to an
  `Agent`.

It is the port of `tempest_fastapi_sdk.mcp`, compared with Python v1.0.0 in
`tests/mcp_contract.rs` and `tests/mcp_client_contract.rs`.

```toml
[dependencies]
tempest-rust-sdk = { version = "0.1.0", features = ["mcp"] }
```

## The first server

The tool is the one you would give an [agent](agents.md). `McpAccess` says who gets
in, and it is required: no endpoint is open because someone forgot.

```rust
use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::Request;
use axum::http::request::Parts;
use serde_json::{Value, json};
use tempest_rust_sdk::Schema;
use tempest_rust_sdk::agents::{AgentTool, typed_tool};
use tempest_rust_sdk::exceptions::{AppError, UnauthorizedException};
use tempest_rust_sdk::mcp::{
    AddAgentToolsOptions, McpAccess, McpServer, MountMcpOptions, add_agent_tools,
    mcp_principal, mount_mcp,
};
use tower::ServiceExt;

/// The caller.
struct User {
    id: String,
}

/// Reads the orders of the caller.
#[derive(Schema)]
struct OrdersQuery {
    #[schema(description = "Only the orders in this status.")]
    status: String,
}

fn orders_tool() -> AgentTool {
    typed_tool(
        "list_orders",
        "Lists the orders of the caller.",
        |query: OrdersQuery, _context| async move {
            let user = mcp_principal::<User>()?;
            Ok(format!("{} orders of {}", query.status, user.id))
        },
    )
}

/// Replace with the check of your token.
async fn user_of(token: Option<String>) -> Result<Option<User>, AppError> {
    match token.as_deref() {
        Some("Bearer token-of-ana") => Ok(Some(User { id: "ana".to_owned() })),
        _ => Err(UnauthorizedException::default().into()),
    }
}

fn app() -> Router {
    let mut server: McpServer =
        McpServer::new("orders", "1.0.0").with_instructions("Ask about orders.");
    add_agent_tools(&mut server, [orders_tool()], AddAgentToolsOptions::default());
    let access: McpAccess = McpAccess::principal(|parts: &Parts| {
        let token: Option<String> = parts
            .headers
            .get("authorization")
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned);
        user_of(token)
    });
    mount_mcp(Router::new(), server, access, MountMcpOptions::default())
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let message: Value = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "tools/call",
        "params": {"name": "list_orders", "arguments": {"status": "open"}},
    });
    let request: Request<Body> = Request::post("/mcp")
        .header("host", "localhost:8000")
        .header("authorization", "Bearer token-of-ana")
        .header("accept", "application/json, text/event-stream")
        .header("content-type", "application/json")
        .body(Body::from(message.to_string()))
        .expect("a valid request");
    let response = app().oneshot(request).await.expect("infallible");
    let body = to_bytes(response.into_body(), 10_000).await.expect("a body");
    assert!(String::from_utf8_lossy(&body).contains("open orders of ana"));
}
```

The resolver runs on every request. An `Err` is answered as in the rest of the API
(`401`, `403`), and `Ok(None)` is a `401` too. `mcp_principal` returns what it
resolved, so a tool filters by owner without trusting an argument the model wrote.

| Access | Who gets in |
| --- | --- |
| `McpAccess::principal(f)` | whoever `f` recognises |
| `McpAccess::optional_principal(f)` | everyone; `mcp_principal` fails for an anonymous caller |
| `McpAccess::guard(g)` | whoever passes `g`, without saying who they are |
| `McpAccess::open()` | anyone |

`and_guard` adds a check, such as a rate limit. It runs before the resolver.

!!! warning "Published under a domain? Name it"
    By default the endpoint accepts a local `Host` only and refuses every `Origin`, so
    that a page open in a browser cannot reach a server in your network. In production,
    set `allowed_hosts` to `AllowedHosts::Only(vec!["api.example.com".into()])`. A client
    that runs in a browser goes in `allowed_origins`, with the port:
    `https://app.example.com:443`.

## Routes you already have

`add_axum_routes` reads the OpenAPI 3.1 document of the app and turns the routes you
pick, by `operation_id` or by tag, into tools. There is no "all of them".

```rust
use axum::extract::Path;
use axum::routing::get;
use axum::{Json, Router};
use serde_json::{Value, json};
use tempest_rust_sdk::mcp::{
    AddAxumRoutesOptions, McpAccess, McpRoutesError, McpServer, MountMcpOptions,
    add_axum_routes, mount_mcp,
};

async fn get_order(Path(id): Path<i64>) -> Json<Value> {
    Json(json!({"id": id}))
}

fn main() -> Result<(), McpRoutesError> {
    let api: Router = Router::new().route("/orders/{id}", get(get_order));
    let document: Value = json!({
        "openapi": "3.1.0",
        "paths": {"/orders/{id}": {"get": {
            "operationId": "get_order",
            "summary": "Reads an order.",
            "parameters": [
                {"name": "id", "in": "path", "required": true, "schema": {"type": "integer"}},
            ],
            "responses": {"200": {"description": "The order."}},
        }}},
    });

    let mut server: McpServer = McpServer::new("orders", "1.0.0");
    let operations: Vec<String> = add_axum_routes(
        &mut server,
        &api,
        &document,
        &AddAxumRoutesOptions {
            operations: vec!["get_order".to_owned()],
            ..AddAxumRoutesOptions::default()
        },
    )?;
    assert_eq!(operations, ["get_order"]);

    let app: Router = mount_mcp(api, server, McpAccess::open(), MountMcpOptions::default());
    let _ = app;
    Ok(())
}
```

With [`utoipa`](openapi.md), the document is
`serde_json::to_value(ApiDoc::openapi())?`.

The call runs in process, on the same `Router`, with its middlewares and
authentication. The `Authorization` and the `Cookie` **of the caller** go along: the
model neither sees nor writes them. Another credential header goes in
`forward_headers`. `McpAccess::open()` fits when each route you pick checks the token
itself.

!!! note "Pass the finished router"
    The tool calls the `Router` as it was in `add_axum_routes`. A `.layer()` added later
    does not apply to it.

JSON bodies only: a form or an upload route is an error at registration. The answer
goes up to 16 MiB, and the route has 30 seconds (`timeout`).

## Using someone else's server

```rust
use std::sync::Arc;

use tempest_rust_sdk::agents::{
    Agent, AgentContext, AgentOptions, AgentRun, AgentTool,
};
use tempest_rust_sdk::genai::ChatBackend;
use tempest_rust_sdk::mcp::{McpHttpOptions, McpToolset, McpToolsetError};

async fn ask(model: Arc<dyn ChatBackend>, token: String) -> Result<AgentRun, McpToolsetError> {
    let orders: McpToolset = McpToolset::http(
        "https://api.example.com/mcp",
        "orders",
        McpHttpOptions {
            token: Some(token),
            prefix: "orders_".to_owned(),
            ..McpHttpOptions::default()
        },
    )?;
    orders.connect().await?;
    let tools: Vec<AgentTool> = orders.tools().await?;
    let agent: Agent = Agent::new(
        model,
        AgentOptions {
            tools,
            ..AgentOptions::default()
        },
    );
    let run: AgentRun = agent.run("What is late?", AgentContext::default()).await;
    orders.disconnect().await;
    Ok(run)
}
```

A local server runs as a subprocess:
`McpToolset::stdio("uvx", ["mcp-server-time"], "time", McpStdioOptions::default())`.
It does not inherit the environment of your service, only the basics (`PATH`, `HOME`).
The key it needs goes in `env`.

- `include` limits which tools come in; `prefix` tells the `search` of one server from
  the `search` of another.
- An image, an audio or a file becomes an artifact of the run, with a plain file name.
- A call has 30 seconds (`timeout`) or what is left of the agent's budget.
- A server that is down, slow or refuses becomes a text the model reads.

!!! danger "The server is a stranger"
    The descriptions of the tools and the answers enter the prompt. A hostile server can
    try to talk the model into using your other tools. Connect only to what you trust,
    and use `include`.

## What an error shows

- An `AgentToolError` reaches the client with the text you wrote. Any other error is
  `tool failed: <Type>`, and a `panic` is `tool failed: panic`.
- A route that answers an error is `Error calling tool 'name'`, without the body. The
  status goes to the log.
- The token, the headers and the URL never show in an error, a log or `Debug`.
- The body of a message goes up to 4 MiB (`max_body_bytes`), and a tool runs up to 120
  seconds (`AddAgentToolsOptions::timeout`).

!!! note
    The `rmcp` crate, which speaks the protocol, logs whole messages at the `TRACE`
    level. Do not enable it for that crate in production.

## Differences from Python

- `add_fastapi_routes` is `add_axum_routes`, which takes the `Router` and the document.
- `principal=`, `dependencies=` and `allow_unauthenticated=` are the `McpAccess`.
- `Host` and `Origin` are checked; in Python any passes.
- The `timeout` of the routes works. In Python v1.0.0 it has no effect.
- The server has tools only: no resources, no prompts, no session.

## Recap

- `McpServer` holds the tools, `McpAccess` says who gets in, `mount_mcp` serves.
- `mcp_principal::<T>()` is who is calling.
- `add_axum_routes` exposes the routes you pick, with the credential of the caller.
- `McpToolset` brings the tools of another server to your agent.
