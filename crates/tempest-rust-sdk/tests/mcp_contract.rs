//! Contract tests: the MCP endpoint answers on the wire what Python v1.0.0
//! answers.
//!
//! `tests/fixtures/mcp.json` is recorded by
//! `scripts/python_mcp_fixtures.py`. The same requests go to the same tools
//! and routes. What each side adds of its own is taken out first, by
//! [`comparable`]; where the answers differ on purpose, [`REFUSALS`] says
//! so. The gates and the limits, which Python does not have, are in
//! `mcp_limits.rs`, and the client in `mcp_client_contract.rs`.
#![cfg(feature = "mcp")]

mod mcp_support;

use std::time::Duration;

use axum::extract::Path;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use mcp_support::{Answer, any_host, by_header, fixtures, list, orders_app, request, send, text};
use serde_json::{Map, Value, json};
use tempest_rust_sdk::Schema;
use tempest_rust_sdk::api::{ValidJson, ValidQuery};
use tempest_rust_sdk::exceptions::{AppError, ConflictException};
use tempest_rust_sdk::mcp::{
    AddAxumRoutesOptions, DEFAULT_FORWARDED_HEADERS, DEFAULT_MCP_CALL_TIMEOUT,
    DEFAULT_MCP_ROUTE_TIMEOUT, DEFAULT_MCP_TOOL_TIMEOUT, McpAccess, McpServer, add_axum_routes,
    mount_mcp,
};

/// The requests the transport itself refuses, with the status here. The
/// texts are the ones of each implementation, and so are two of the
/// statuses: Python answers `400` to a body that is not declared as JSON.
const REFUSALS: [(&str, u16); 6] = [
    ("list of an unknown version", 400),
    ("not JSON-RPC", 400),
    ("one media type accepted", 406),
    ("not JSON", 415),
    ("delete", 405),
    ("put", 405),
];

/// A message without what only `FastMCP` puts there: its metadata, the
/// features it announces and this server does not have, and the `null` id
/// of an answer to nothing.
fn comparable(message: &Value) -> Value {
    match message {
        Value::Array(items) => items.iter().map(comparable).collect(),
        Value::Object(entries) => entries
            .iter()
            .filter(|(key, value)| {
                !(*key == "_meta"
                    || key.starts_with("x-fastmcp")
                    || *key == "id" && value.is_null())
            })
            .map(|(key, value)| {
                let value: Value = if key == "capabilities" {
                    json!({"tools": {}})
                } else {
                    comparable(value)
                };
                (key.clone(), value)
            })
            .collect::<Map<String, Value>>()
            .into(),
        other => other.clone(),
    }
}

async fn replay(app: &Router, case: &Value) -> Answer {
    let request = request(
        text(&case["method"]),
        &case["headers"],
        text(&case["body"]).to_owned(),
    );
    tokio::time::timeout(Duration::from_secs(10), send(app, request))
        .await
        .expect("an answer in time")
}

fn assert_same(name: &str, answer: &Answer, case: &Value) {
    assert_eq!(answer.status.as_u16(), case["status"], "{name}");
    assert_eq!(
        Value::Array(answer.messages.clone()),
        comparable(&case["messages"]),
        "{name}"
    );
}

#[test]
fn the_defaults_are_pythons() {
    let defaults: Value = fixtures()["defaults"].clone();
    assert_eq!(
        json!(DEFAULT_FORWARDED_HEADERS),
        defaults["forwarded_headers"]
    );
    assert_eq!(
        json!(DEFAULT_MCP_CALL_TIMEOUT.as_secs_f64()),
        defaults["call_timeout"]
    );
    assert_eq!(
        json!(DEFAULT_MCP_TOOL_TIMEOUT.as_secs_f64()),
        defaults["tool_timeout"]
    );
    assert_eq!(DEFAULT_MCP_ROUTE_TIMEOUT, Duration::from_secs(30));
}

#[tokio::test]
async fn an_endpoint_of_agent_tools_answers_as_python() {
    let app: Router = orders_app(by_header(), any_host());
    let anonymous: Router = orders_app(
        McpAccess::principal(|_parts| async { Ok(None::<()>) }),
        any_host(),
    );
    let fixtures: Value = fixtures();
    let mut refused: usize = 0;
    for case in list(&fixtures["agent"]) {
        let name: &str = text(&case["name"]);
        let app: &Router = if name == "a principal of None" {
            &anonymous
        } else {
            &app
        };
        let answer: Answer = replay(app, case).await;
        if let Some((_, status)) = REFUSALS.iter().find(|(refusal, _)| *refusal == name) {
            assert_eq!(answer.status.as_u16(), *status, "{name}");
            refused += 1;
        } else {
            assert_same(name, &answer, case);
        }
    }
    assert_eq!(refused, REFUSALS.len());
}

#[derive(Debug, Clone, Schema, serde::Serialize)]
struct Item {
    sku: String,
    #[schema(default = 1)]
    qty: i64,
}

#[derive(Debug, Clone, Schema, serde::Serialize)]
struct Order {
    items: Vec<Item>,
    note: Option<String>,
    id: Option<String>,
}

#[derive(Debug, Schema)]
struct CreateQuery {
    #[schema(default = false)]
    dry: bool,
}

#[derive(Debug, Schema)]
struct SearchQuery {
    q: String,
    #[schema(default)]
    tag: Vec<String>,
    #[schema(default = "open")]
    kind: String,
}

async fn create_order(
    Path(id): Path<i64>,
    ValidQuery(query): ValidQuery<CreateQuery>,
    ValidJson(order): ValidJson<Order>,
) -> Json<Value> {
    Json(json!({"path_id": id, "dry": query.dry, "order": order}))
}

async fn search(headers: HeaderMap, ValidQuery(query): ValidQuery<SearchQuery>) -> Response {
    if !matches!(query.kind.as_str(), "open" | "closed") {
        return StatusCode::UNPROCESSABLE_ENTITY.into_response();
    }
    let header = |name: &str| -> String {
        headers
            .get(name)
            .and_then(|value| value.to_str().ok())
            .unwrap_or("-")
            .to_owned()
    };
    let found: Vec<String> = std::iter::once(query.q)
        .chain(query.tag)
        .chain([query.kind, header("host"), header("authorization")])
        .collect();
    Json(found).into_response()
}

async fn conflict() -> Result<Json<Value>, AppError> {
    Err(ConflictException::default().into())
}

/// The app of the fixtures.
fn route_app() -> Router {
    Router::new()
        .route("/orders/{id}", post(create_order))
        .route("/search", get(search))
        .route(
            "/text/{name}",
            get(|Path(name): Path<String>| async move { format!("hi {name}") }),
        )
        .route("/boom", get(|| async { StatusCode::INTERNAL_SERVER_ERROR }))
        .route("/conflict", get(conflict))
        .route("/gone", delete(|| async { StatusCode::NO_CONTENT }))
        .route(
            "/sum",
            post(|Json(body): Json<Vec<i64>>| async move { Json(body.iter().sum::<i64>()) }),
        )
        .route(
            "/map",
            post(|Json(body): Json<Value>| async move { Json(body) }),
        )
        .route(
            "/tree",
            post(|Json(mut body): Json<Value>| async move {
                body["children"][0]["children"] = json!([]);
                Json(body)
            }),
        )
}

fn selecting(operations: &Value, tags: &Value) -> AddAxumRoutesOptions {
    let names = |value: &Value| -> Vec<String> {
        list(value)
            .iter()
            .map(|name| text(name).to_owned())
            .collect()
    };
    AddAxumRoutesOptions {
        operations: names(operations),
        tags: names(tags),
        ..AddAxumRoutesOptions::default()
    }
}

#[tokio::test]
async fn routes_become_the_tools_python_makes_of_them() {
    let fixtures: Value = fixtures();
    let routes: &Value = &fixtures["routes"];
    let mut server: McpServer = McpServer::new("routes", "1");
    let selected: Vec<String> = add_axum_routes(
        &mut server,
        &route_app(),
        &routes["document"],
        &selecting(&routes["operations"], &routes["tags"]),
    )
    .expect("a valid selection");
    assert_eq!(json!(selected), routes["selected"]);

    let app: Router = mount_mcp(Router::new(), server, McpAccess::open(), any_host());
    let listed: Answer = replay(
        &app,
        &json!({
            "method": "POST",
            "headers": mcp_support::headers(&json!({})),
            "body": r#"{"jsonrpc": "2.0", "id": 1, "method": "tools/list"}"#,
        }),
    )
    .await;
    let tools: &Vec<Value> = list(&listed.messages[0]["result"]["tools"]);
    assert_eq!(tools.len(), list(&routes["tools"]).len());
    for expected in list(&routes["tools"]) {
        let tool: &Value = tools
            .iter()
            .find(|tool| tool["name"] == expected["name"])
            .expect("the tool is listed");
        assert_eq!(tool, &comparable(expected));
    }

    for case in list(&routes["calls"]) {
        let answer: Answer = replay(&app, case).await;
        assert_same(text(&case["body"]), &answer, case);
    }
}

#[test]
fn a_selection_that_misses_is_refused_as_in_python() {
    let fixtures: Value = fixtures();
    for case in list(&fixtures["refusals"]) {
        let mut server: McpServer = McpServer::new("routes", "1");
        let refusal: String = add_axum_routes(
            &mut server,
            &route_app(),
            &fixtures["routes"]["document"],
            &selecting(&case["operations"], &case["tags"]),
        )
        .expect_err("nothing matches")
        .to_string();
        let expected: String =
            text(&case["error"]).replace("add_fastapi_routes", "add_axum_routes");
        assert_eq!(refusal, expected);
        assert!(server.tool_names().is_empty());
    }
}
