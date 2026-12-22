//! What an MCP endpoint refuses, and what never leaves it.
//!
//! Python checks neither the `Host` nor the `Origin`, so most of this has
//! no fixture: `mcp_contract.rs` holds what both sides answer.
#![cfg(feature = "mcp")]

mod mcp_support;

use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use axum::body::Body;
use axum::extract::{ConnectInfo, Request as AxumRequest};
use axum::http::request::Parts;
use axum::http::{Request, StatusCode};
use axum::routing::{any, get};
use axum::{Json, Router};
use mcp_support::{
    Answer, SECRET, User, any_host, by_header, call, echo, headers, orders_app, orders_server,
    request, send, text, whoami,
};
use serde_json::{Map, Value, json};
use tempest_rust_sdk::agents::{AgentContext, AgentTool};
use tempest_rust_sdk::exceptions::{AppError, ForbiddenException};
use tempest_rust_sdk::mcp::{
    AddAgentToolsOptions, AddAxumRoutesOptions, AllowedHosts, McpAccess, McpGuard,
    McpPrincipalError, McpRoutesError, McpServer, MountMcpOptions, add_agent_tools,
    add_axum_routes, mcp_principal, mount_mcp,
};
use tower::ServiceExt;

const PING: &str = r#"{"jsonrpc": "2.0", "id": 1, "method": "ping"}"#;

fn ping(more: &Value) -> Request<Body> {
    let mut ping: Request<Body> = request("POST", &headers(&json!({})), PING.to_owned());
    for (name, value) in more.as_object().expect("headers") {
        let name = axum::http::HeaderName::try_from(name.as_str()).expect("a header");
        ping.headers_mut()
            .insert(name, text(value).parse().expect("a value"));
    }
    ping
}

fn calling(name: &str, arguments: &Value) -> Request<Body> {
    request("POST", &headers(&json!({})), call(name, arguments))
}

#[tokio::test]
async fn a_foreign_host_is_refused() {
    let hosts = |allowed: AllowedHosts| -> Router {
        orders_app(
            by_header(),
            MountMcpOptions {
                allowed_hosts: allowed,
                ..MountMcpOptions::default()
            },
        )
    };
    let named: AllowedHosts =
        AllowedHosts::Only(vec!["api.test".to_owned(), "b.test:8443".to_owned()]);
    let cases: [(AllowedHosts, &str, u16); 11] = [
        (AllowedHosts::Loopback, "localhost:8000", 200),
        (AllowedHosts::Loopback, "127.0.0.1", 200),
        (AllowedHosts::Loopback, "[::1]:8000", 200),
        (AllowedHosts::Loopback, "evil.test", 403),
        (AllowedHosts::Loopback, "localhost.evil.test", 403),
        (named.clone(), "api.test:9000", 200),
        (named.clone(), "b.test:8443", 200),
        (named.clone(), "b.test:80", 403),
        (named, "localhost", 403),
        (AllowedHosts::Only(Vec::new()), "evil.test", 403),
        (AllowedHosts::Any, "evil.test", 200),
    ];
    for (allowed, host, status) in cases {
        let shown: String = format!("{allowed:?} {host}");
        let answer: Answer = send(&hosts(allowed), ping(&json!({"host": host}))).await;
        assert_eq!(answer.status.as_u16(), status, "{shown}");
    }
}

#[tokio::test]
async fn an_origin_nobody_listed_is_refused() {
    let closed: Router = orders_app(by_header(), any_host());
    let listed: Router = orders_app(
        by_header(),
        MountMcpOptions {
            allowed_origins: vec!["https://app.test:443".to_owned()],
            ..any_host()
        },
    );
    let cases: [(&Router, &str, u16); 6] = [
        (&closed, "https://app.test", 403),
        (&closed, "http://localhost", 403),
        (&closed, "null", 403),
        (&listed, "https://app.test", 200),
        (&listed, "http://app.test", 403),
        (&listed, "https://app.test.evil.test", 403),
    ];
    for (app, origin, status) in cases {
        let answer: Answer = send(app, ping(&json!({"origin": origin}))).await;
        assert_eq!(answer.status.as_u16(), status, "{origin}");
    }
}

#[tokio::test]
async fn a_large_body_is_refused() {
    let app: Router = orders_app(
        by_header(),
        MountMcpOptions {
            max_body_bytes: 1_000,
            ..any_host()
        },
    );
    let fits: Answer = send(
        &app,
        calling("echo_text", &json!({"text": "a".repeat(500)})),
    )
    .await;
    assert_eq!(fits.status, StatusCode::OK);
    let large: Answer = send(
        &app,
        calling("echo_text", &json!({"text": "a".repeat(1_000)})),
    )
    .await;
    assert_eq!(large.status, StatusCode::PAYLOAD_TOO_LARGE);

    let whole: Router = orders_app(by_header(), any_host());
    let large: Answer = send(
        &whole,
        calling("echo_text", &json!({"text": "a".repeat(5_000_000)})),
    )
    .await;
    assert_eq!(large.status, StatusCode::PAYLOAD_TOO_LARGE);
}

#[tokio::test]
async fn a_failure_shows_its_type_and_nothing_else() {
    let app: Router = orders_app(by_header(), any_host());
    for (asked, shown) in [
        ("boom", "tool failed: Error"),
        ("panic", "tool failed: panic"),
    ] {
        let answer: Answer = send(&app, calling("echo_text", &json!({"text": asked}))).await;
        assert_eq!(answer.status, StatusCode::OK);
        assert_eq!(answer.messages[0]["result"]["isError"], json!(true));
        assert_eq!(answer.first_text(), shown);
        assert!(!answer.body.contains(SECRET));
    }
}

fn refusing() -> McpGuard {
    Arc::new(|parts: &Parts| {
        let is_barred: bool = parts.headers.contains_key("x-barred");
        Box::pin(async move {
            if is_barred {
                return Err(ForbiddenException::default().into());
            }
            Ok(())
        })
    })
}

#[tokio::test]
async fn the_gates_run_before_the_caller_is_resolved() {
    let app: Router = orders_app(by_header().and_guard(refusing()), any_host());
    let mut barred: Request<Body> = ping(&json!({"x-barred": "1"}));
    barred.headers_mut().remove("x-user");
    let answer: Answer = send(&app, barred).await;
    assert_eq!(answer.status, StatusCode::FORBIDDEN);
    assert_eq!(answer.messages[0]["code"], json!("FORBIDDEN"));

    let guarded: Router = orders_app(McpAccess::guard(refusing()), any_host());
    assert_eq!(
        send(&guarded, ping(&json!({"x-barred": "1"}))).await.status,
        StatusCode::FORBIDDEN
    );
    let nobody: Answer = send(&guarded, calling("whoami", &json!({}))).await;
    assert_eq!(nobody.first_text(), "tool failed: McpPrincipalError");
}

/// What `mcp_principal` answers, as text.
fn asking() -> AgentTool {
    AgentTool::new(
        "ask",
        "Who?",
        json!({"type": "object"}),
        |_arguments: Map<String, Value>, _context: AgentContext| async move {
            Ok(match mcp_principal::<User>() {
                Ok(user) => user.sub.clone(),
                Err(error) => error.to_string(),
            })
        },
    )
}

#[tokio::test]
async fn a_tool_learns_why_there_is_no_principal() {
    let cases: [(McpAccess, &str); 4] = [
        (
            McpAccess::open(),
            "the MCP endpoint was mounted without principal=",
        ),
        (
            McpAccess::optional_principal(|_| async { Ok(None::<User>) }),
            "the MCP caller is anonymous",
        ),
        (
            McpAccess::principal(|_| async { Ok(Some(7_i64)) }),
            "the MCP principal is a i64, not a User",
        ),
        (by_header(), "ana"),
    ];
    for (access, expected) in cases {
        let mut server: McpServer = McpServer::new("s", "1");
        add_agent_tools(&mut server, [asking()], AddAgentToolsOptions::default());
        let app: Router = mount_mcp(Router::new(), server, access, any_host());
        let answer: Answer = send(&app, calling("ask", &json!({}))).await;
        assert_eq!(answer.first_text(), expected);
    }
    assert_eq!(
        mcp_principal::<User>().err(),
        Some(McpPrincipalError::OutsideRequest)
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn calls_at_once_see_their_own_caller() {
    let app: Router = orders_app(by_header(), any_host());
    let mut calls: tokio::task::JoinSet<(String, String)> = tokio::task::JoinSet::new();
    for index in 0..64 {
        let app: Router = app.clone();
        calls.spawn(async move {
            let user: String = format!("user-{index}");
            let asked: Request<Body> = request(
                "POST",
                &headers(&json!({"x-user": user})),
                call("whoami", &json!({})),
            );
            let answer: Answer = send(&app, asked).await;
            (user, answer.first_text().to_owned())
        });
    }
    while let Some(finished) = calls.join_next().await {
        let (user, found) = finished.expect("no panic");
        assert_eq!(user, found);
    }
}

struct Flag(Arc<AtomicBool>);

impl Drop for Flag {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

#[tokio::test]
async fn a_client_that_leaves_stops_its_tool() {
    let stopped: Arc<AtomicBool> = Arc::new(AtomicBool::new(false));
    let started: Arc<tokio::sync::Notify> = Arc::new(tokio::sync::Notify::new());
    let waiting: AgentTool = {
        let (stopped, started) = (Arc::clone(&stopped), Arc::clone(&started));
        AgentTool::new(
            "wait",
            "Wait.",
            json!({"type": "object"}),
            move |_arguments: Map<String, Value>, _context: AgentContext| {
                let flag: Flag = Flag(Arc::clone(&stopped));
                let started: Arc<tokio::sync::Notify> = Arc::clone(&started);
                async move {
                    let _flag: Flag = flag;
                    started.notify_one();
                    std::future::pending::<()>().await;
                    Ok(String::new())
                }
            },
        )
    };
    let mut server: McpServer = McpServer::new("s", "1");
    add_agent_tools(
        &mut server,
        [waiting],
        AddAgentToolsOptions { timeout: None },
    );
    let app: Router = mount_mcp(Router::new(), server, McpAccess::open(), any_host());
    let response = app
        .oneshot(calling("wait", &json!({})))
        .await
        .expect("infallible");
    started.notified().await;
    assert!(!stopped.load(Ordering::SeqCst));
    drop(response);
    tokio::time::timeout(Duration::from_secs(5), async {
        while !stopped.load(Ordering::SeqCst) {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the tool was dropped");
}

/// A route that answers the headers and the address it saw.
async fn seen(request: AxumRequest) -> Json<Value> {
    let headers: Map<String, Value> = request
        .headers()
        .iter()
        .map(|(name, value)| {
            let value: String = String::from_utf8_lossy(value.as_bytes()).into_owned();
            (name.to_string(), Value::String(value))
        })
        .collect();
    let peer: Option<String> = request
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|peer| peer.0.to_string());
    Json(json!({"headers": headers, "peer": peer, "uri": request.uri().to_string()}))
}

fn seen_document() -> Value {
    json!({
        "openapi": "3.1.0",
        "paths": {
            "/seen/{id}": {
                "parameters": [{"$ref": "#/components/parameters/Id"}],
                "post": {
                    "operationId": "seen",
                    "parameters": [
                        {"name": "X-Token", "in": "header", "required": true, "schema": {"type": "string"}},
                        {"name": "Accept-Language", "in": "header", "schema": {"type": "string"}},
                        {"name": "theme", "in": "cookie", "schema": {"type": "string"}},
                        {"name": "page", "in": "query", "explode": false, "schema": {"type": "array"}},
                    ],
                    "requestBody": {
                        "required": true,
                        "content": {"application/json": {"schema": {"$ref": "#/components/schemas/In"}}},
                    },
                    "responses": {"200": {"description": "ok"}},
                },
            },
            "/form": {
                "post": {
                    "operationId": "form",
                    "requestBody": {"content": {"multipart/form-data": {"schema": {}}}},
                    "responses": {},
                },
            },
            "/slow": {"get": {"operationId": "slow", "responses": {}}},
            "/panic": {"get": {"operationId": "panic", "responses": {}}},
        },
        "components": {
            "parameters": {"Id": {"name": "id", "in": "path", "required": true, "schema": {"type": "integer"}}},
            "schemas": {
                "Base": {"type": "object", "properties": {"kind": {"type": ["string", "null"]}}},
                "In": {
                    "allOf": [
                        {"$ref": "#/components/schemas/Base"},
                        {"type": "object", "properties": {"size": {"type": "integer"}}},
                    ],
                },
            },
        },
    })
}

fn seen_app() -> Router {
    Router::new()
        .route("/seen/{id}", any(seen))
        .route(
            "/slow",
            get(|| async { tokio::time::sleep(Duration::from_secs(5)).await }),
        )
        .route(
            "/panic",
            get(|| async {
                assert!(SECRET.is_empty(), "{SECRET}");
            }),
        )
}

fn exposing(operations: &[&str]) -> AddAxumRoutesOptions {
    AddAxumRoutesOptions {
        operations: operations.iter().map(|name| (*name).to_owned()).collect(),
        forward_headers: vec!["X-Token".to_owned(), "Authorization".to_owned()],
        timeout: Duration::from_millis(200),
        ..AddAxumRoutesOptions::default()
    }
}

fn routes(operations: &[&str]) -> Router {
    let mut server: McpServer = McpServer::new("r", "1");
    add_axum_routes(
        &mut server,
        &seen_app(),
        &seen_document(),
        &exposing(operations),
    )
    .expect("a valid selection");
    mount_mcp(Router::new(), server, McpAccess::open(), any_host())
}

#[tokio::test]
async fn a_route_sees_the_caller_and_never_the_model() {
    let app: Router = routes(&["seen"]);
    let listed: Answer = send(
        &app,
        request(
            "POST",
            &headers(&json!({})),
            r#"{"jsonrpc": "2.0", "id": 1, "method": "tools/list"}"#.to_owned(),
        ),
    )
    .await;
    let schema: &Value = &listed.messages[0]["result"]["tools"][0]["inputSchema"];
    let names: Vec<&String> = schema["properties"]
        .as_object()
        .expect("properties")
        .keys()
        .collect();
    assert_eq!(
        names,
        ["id", "Accept-Language", "theme", "page", "kind", "size"]
    );
    assert_eq!(schema["required"], json!(["id"]));

    let arguments: Value = json!({
        "id": 7,
        "X-Token": "forged",
        "Authorization": "forged",
        "Accept-Language": "pt-BR",
        "theme": "dark",
        "page": [1, 2],
        "kind": null,
        "size": null,
    });
    let mut asked: Request<Body> = request(
        "POST",
        &headers(&json!({
            "x-token": "real",
            "cookie": "session=secret",
            "x-forwarded-for": "10.0.0.9",
            "accept-language": "en",
            "accept-encoding": "gzip",
        })),
        call("seen", &arguments),
    );
    let peer: SocketAddr = "10.1.2.3:4567".parse().expect("an address");
    asked.extensions_mut().insert(ConnectInfo(peer));
    let answer: Answer = send(&app, asked).await;
    let seen: &Value = &answer.messages[0]["result"]["structuredContent"];
    assert_eq!(seen["uri"], json!("/seen/7?page=1%2C2"));
    assert_eq!(seen["peer"], json!("10.1.2.3:4567"));
    assert_eq!(
        seen["headers"],
        json!({
            "host": "localhost",
            "x-token": "real",
            "x-user": "ana",
            "x-forwarded-for": "10.0.0.9",
            "accept-language": "pt-BR",
            "cookie": "theme=dark",
            "content-type": "application/json",
            "content-length": r#"{"kind":null}"#.len().to_string(),
        })
    );

    let answer: Answer = send(&app, calling("seen", &arguments)).await;
    let seen: &Value = &answer.messages[0]["result"]["structuredContent"];
    assert!(!seen.to_string().contains("forged"));
    assert_eq!(seen["headers"].get("x-token"), None);

    let injected: Value = json!({"id": 7, "theme": "dark; session=stolen"});
    let answer: Answer = send(&app, calling("seen", &injected)).await;
    assert_eq!(answer.first_text(), "Error calling tool 'seen'");
}

#[tokio::test]
async fn a_route_that_hangs_or_panics_answers() {
    let app: Router = routes(&["slow", "panic"]);
    let slow: Answer = send(&app, calling("slow", &json!({}))).await;
    assert_eq!(slow.first_text(), "tool 'slow' timed out after 0.2s");
    let panicked: Answer = send(&app, calling("panic", &json!({}))).await;
    assert_eq!(panicked.first_text(), "tool failed: panic");
    assert!(!panicked.body.contains(SECRET));
}

#[test]
fn a_document_that_cannot_be_served_is_refused() {
    let refusal = |document: &Value, options: &AddAxumRoutesOptions| -> McpRoutesError {
        add_axum_routes(
            &mut McpServer::new("r", "1"),
            &seen_app(),
            document,
            options,
        )
        .expect_err("refused")
    };
    assert_eq!(
        refusal(&seen_document(), &exposing(&["seen", "form"])),
        McpRoutesError::UnsupportedBody {
            operation: "form".to_owned(),
            media_type: "multipart/form-data".to_owned(),
        }
    );
    assert_eq!(
        refusal(&json!({"openapi": "3.0.3"}), &exposing(&["seen"])),
        McpRoutesError::UnsupportedVersion("3.0.3".to_owned())
    );
    let mut options: AddAxumRoutesOptions = exposing(&["seen"]);
    options.forward_headers = vec!["not a header".to_owned()];
    assert_eq!(
        refusal(&seen_document(), &options),
        McpRoutesError::InvalidHeader("not a header".to_owned())
    );
}

#[test]
fn a_route_never_takes_the_name_of_a_tool() {
    let mut server: McpServer = orders_server();
    add_agent_tools(
        &mut server,
        [echo(), whoami()],
        AddAgentToolsOptions::default(),
    );
    assert_eq!(server.tool_names(), ["echo_text", "whoami"]);
    let document: Value = json!({
        "openapi": "3.1.0",
        "paths": {
            "/a": {"get": {"operationId": "whoami", "responses": {}}},
            "/b": {"get": {"operationId": "whoami__v2", "responses": {}}},
        },
    });
    let selected: Vec<String> = add_axum_routes(
        &mut server,
        &Router::new(),
        &document,
        &exposing(&["whoami", "whoami__v2"]),
    )
    .expect("a valid selection");
    assert_eq!(selected, ["whoami", "whoami__v2"]);
    assert_eq!(
        server.tool_names(),
        ["echo_text", "whoami", "whoami_2", "whoami_3"]
    );
}

#[test]
fn an_error_of_the_sdk_fits_a_resolver() {
    let access: McpAccess = McpAccess::principal(|_| async {
        Err::<Option<User>, AppError>(ForbiddenException::default().into())
    });
    assert!(format!("{access:?}").contains("principal: true"));
}
