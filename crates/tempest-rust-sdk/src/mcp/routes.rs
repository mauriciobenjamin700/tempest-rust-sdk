//! [`add_axum_routes`]: routes of the app as tools.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::http::{HeaderName, Method};
use serde_json::{Map, Value};

use super::route_call::RouteTool;
use super::route_schema::{Location, RouteInput, RouteOutput, definitions, input_of, output_of};
use super::server::{McpServer, McpTool, McpToolBody};

/// The credentials copied from the MCP request to the route it calls.
pub const DEFAULT_FORWARDED_HEADERS: [&str; 2] = ["authorization", "cookie"];

/// How long a route may take to answer a tool: 30 seconds.
pub const DEFAULT_MCP_ROUTE_TIMEOUT: Duration = Duration::from_secs(30);

/// The longest name of a tool made of a route.
const MAX_TOOL_NAME: usize = 56;

/// The keyword arguments of [`add_axum_routes`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AddAxumRoutesOptions {
    /// The `operationId` of each route to expose.
    pub operations: Vec<String>,
    /// The tags whose routes are exposed.
    pub tags: Vec<String>,
    /// The headers that say who calls. They are copied from the MCP
    /// request, removed when it has none, and never taken from the
    /// arguments, whose schema does not mention them. Add the one a shared
    /// secret travels in. Default [`DEFAULT_FORWARDED_HEADERS`].
    pub forward_headers: Vec<String>,
    /// How long a route may take. Default [`DEFAULT_MCP_ROUTE_TIMEOUT`].
    pub timeout: Duration,
}

impl Default for AddAxumRoutesOptions {
    fn default() -> Self {
        Self {
            operations: Vec::new(),
            tags: Vec::new(),
            forward_headers: DEFAULT_FORWARDED_HEADERS.map(str::to_owned).to_vec(),
            timeout: DEFAULT_MCP_ROUTE_TIMEOUT,
        }
    }
}

/// Why [`add_axum_routes`] exposed nothing.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum McpRoutesError {
    /// Neither `operations` nor `tags` names a route.
    NothingSelected,
    /// No route has these `operationId`s.
    UnknownOperations(Vec<String>),
    /// No route has these tags.
    UnusedTags(Vec<String>),
    /// The document is not `OpenAPI` 3.1.
    UnsupportedVersion(String),
    /// The route takes a body that is not JSON.
    UnsupportedBody {
        /// The `operationId`.
        operation: String,
        /// What it takes instead.
        media_type: String,
    },
    /// A name of `forward_headers` is not the name of a header.
    InvalidHeader(String),
}

impl fmt::Display for McpRoutesError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NothingSelected => formatter.write_str(
                "add_axum_routes needs operations= or tags=; exposing every route of the app is \
                 not a default",
            ),
            Self::UnknownOperations(operations) => write!(
                formatter,
                "no route has operation_id {}",
                operations.join(", ")
            ),
            Self::UnusedTags(tags) => write!(formatter, "no route is tagged {}", tags.join(", ")),
            Self::UnsupportedVersion(version) => write!(
                formatter,
                "the document is OpenAPI {version:?}; add_axum_routes reads 3.1"
            ),
            Self::UnsupportedBody {
                operation,
                media_type,
            } => write!(
                formatter,
                "the route {operation} takes {media_type}; a tool sends JSON"
            ),
            Self::InvalidHeader(name) => {
                write!(formatter, "{name:?} is not the name of a header")
            }
        }
    }
}

impl std::error::Error for McpRoutesError {}

/// A route of the document.
struct Operation<'a> {
    id: &'a str,
    method: Method,
    path: &'a str,
    item: &'a Map<String, Value>,
    definition: &'a Map<String, Value>,
}

impl Operation<'_> {
    fn tags(&self) -> impl Iterator<Item = &str> {
        self.definition
            .get("tags")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
    }

    fn description(&self) -> String {
        ["description", "summary"]
            .into_iter()
            .filter_map(|keyword| self.definition.get(keyword)?.as_str())
            .find(|text| !text.is_empty())
            .map_or_else(
                || format!("Executes {} {}", self.method, self.path),
                str::to_owned,
            )
    }
}

fn method_of(name: &str) -> Option<Method> {
    match name {
        "get" => Some(Method::GET),
        "put" => Some(Method::PUT),
        "post" => Some(Method::POST),
        "delete" => Some(Method::DELETE),
        "patch" => Some(Method::PATCH),
        "head" => Some(Method::HEAD),
        "options" => Some(Method::OPTIONS),
        _ => None,
    }
}

fn operations(document: &Value) -> Vec<Operation<'_>> {
    document["paths"]
        .as_object()
        .into_iter()
        .flatten()
        .filter_map(|(path, item)| Some((path, item.as_object()?)))
        .flat_map(|(path, item)| {
            item.iter().filter_map(move |(method, definition)| {
                let definition: &Map<String, Value> = definition.as_object()?;
                Some(Operation {
                    id: definition.get("operationId")?.as_str()?,
                    method: method_of(method)?,
                    path,
                    item,
                    definition,
                })
            })
        })
        .collect()
}

/// The `operationId`s the options select, sorted.
fn selection(
    operations: &[Operation<'_>],
    options: &AddAxumRoutesOptions,
) -> Result<BTreeSet<String>, McpRoutesError> {
    let known: BTreeSet<&str> = operations.iter().map(|operation| operation.id).collect();
    let mut by_tag: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
    for operation in operations {
        for tag in operation.tags() {
            by_tag.entry(tag).or_default().insert(operation.id);
        }
    }
    let missing = |names: &[String], is_known: &dyn Fn(&str) -> bool| -> Vec<String> {
        let missing: BTreeSet<&String> = names.iter().filter(|name| !is_known(name)).collect();
        missing.into_iter().cloned().collect()
    };
    let unknown: Vec<String> = missing(&options.operations, &|name| known.contains(name));
    if !unknown.is_empty() {
        return Err(McpRoutesError::UnknownOperations(unknown));
    }
    let unused: Vec<String> = missing(&options.tags, &|tag| by_tag.contains_key(tag));
    if !unused.is_empty() {
        return Err(McpRoutesError::UnusedTags(unused));
    }
    let tagged = options
        .tags
        .iter()
        .filter_map(|tag| by_tag.get(tag.as_str()))
        .flatten()
        .map(|id| (*id).to_owned());
    Ok(options.operations.iter().cloned().chain(tagged).collect())
}

/// The name of the tool of an operation: `FastMCP`'s, the letters, digits
/// and `_` of what comes before `__`.
fn tool_name(operation: &Operation<'_>) -> String {
    let slug = |text: &str| -> String {
        text.split(|character: char| {
            character == '_'
                || character == '-'
                || character == '.'
                || crate::python::is_python_whitespace(character)
        })
        .map(|word| {
            word.chars()
                .filter(char::is_ascii_alphanumeric)
                .collect::<String>()
        })
        .filter(|word| !word.is_empty())
        .collect::<Vec<String>>()
        .join("_")
    };
    let id: &str = operation
        .id
        .split_once("__")
        .map_or(operation.id, |(name, _)| name);
    let mut name: String = slug(id);
    if name.is_empty() {
        name = slug(&format!("{}_{}", operation.method, operation.path));
    }
    name.truncate(MAX_TOOL_NAME);
    name
}

/// Expose routes of `app` as tools: Python's `add_fastapi_routes`.
///
/// The schemas come from `document`, the `OpenAPI` 3.1 document of the app,
/// and each call goes to the route in process. Only what the options name
/// is exposed. Returns the `operationId` of each exposed route, sorted.
///
/// The route sees the MCP caller: its credentials, its `Host`, its address
/// and its other headers, so its own guards decide. An answer that is not a
/// success reaches the client as `Error calling tool '<name>'` and the
/// status goes to the log.
///
/// ```
/// use axum::{Json, Router, routing::get};
/// use serde_json::{Value, json};
/// use tempest_rust_sdk::mcp::{AddAxumRoutesOptions, McpServer, add_axum_routes};
///
/// let app: Router = Router::new().route("/health", get(|| async { Json(json!({"ok": true})) }));
/// let document: Value = json!({
///     "openapi": "3.1.0",
///     "paths": {"/health": {"get": {"operationId": "health", "responses": {}}}},
/// });
/// let mut server: McpServer = McpServer::new("api", "1.0.0");
/// let exposed: Vec<String> = add_axum_routes(
///     &mut server,
///     &app,
///     &document,
///     &AddAxumRoutesOptions {
///         operations: vec!["health".to_owned()],
///         ..AddAxumRoutesOptions::default()
///     },
/// )?;
/// assert_eq!(exposed, ["health"]);
/// # Ok::<(), tempest_rust_sdk::mcp::McpRoutesError>(())
/// ```
///
/// # Errors
///
/// When nothing is selected, a name matches no route, the document is not
/// 3.1, or a selected route takes a body that is not JSON. The server is
/// then left as it was.
pub fn add_axum_routes(
    server: &mut McpServer,
    app: &Router,
    document: &Value,
    options: &AddAxumRoutesOptions,
) -> Result<Vec<String>, McpRoutesError> {
    if options.operations.is_empty() && options.tags.is_empty() {
        return Err(McpRoutesError::NothingSelected);
    }
    let version: &str = document["openapi"].as_str().unwrap_or_default();
    if !version.starts_with("3.1") {
        return Err(McpRoutesError::UnsupportedVersion(version.to_owned()));
    }
    let mut forward_headers: BTreeSet<String> = BTreeSet::new();
    for name in &options.forward_headers {
        let header: HeaderName = HeaderName::try_from(name.as_str())
            .map_err(|_| McpRoutesError::InvalidHeader(name.clone()))?;
        forward_headers.insert(header.as_str().to_owned());
    }
    let forward_headers: Arc<BTreeSet<String>> = Arc::new(forward_headers);
    let operations: Vec<Operation<'_>> = operations(document);
    let selected: BTreeSet<String> = selection(&operations, options)?;
    let received: Map<String, Value> = definitions(document, false);
    let answered: Map<String, Value> = definitions(document, true);

    let mut tools: Vec<McpTool> = Vec::new();
    let mut taken: HashSet<String> = HashSet::new();
    for operation in operations
        .iter()
        .filter(|operation| selected.contains(operation.id))
    {
        let input: RouteInput = input_of(
            document,
            operation.item,
            operation.definition,
            &received,
            |location, name| match location {
                Location::Header => forward_headers.contains(&name.to_ascii_lowercase()),
                Location::Cookie => forward_headers.contains("cookie"),
                Location::Path | Location::Query => false,
            },
        )
        .map_err(|media_type| McpRoutesError::UnsupportedBody {
            operation: operation.id.to_owned(),
            media_type,
        })?;
        let output: Option<RouteOutput> = output_of(document, operation.definition, &answered);
        let name: String = server.free_name(&tool_name(operation), &taken);
        taken.insert(name.clone());
        tools.push(McpTool {
            name,
            description: operation.description(),
            input_schema: input.schema,
            body: McpToolBody::Route(RouteTool {
                router: app.clone(),
                method: operation.method.clone(),
                path: operation.path.to_owned(),
                targets: input.targets,
                sends_empty_body: input.sends_empty_body,
                wraps: output.as_ref().is_some_and(|output| output.wraps),
                forward_headers: Arc::clone(&forward_headers),
                timeout: options.timeout,
            }),
            output_schema: output.map(|output| output.schema),
        });
    }
    for tool in tools {
        server.add_tool(tool);
    }
    Ok(selected.into_iter().collect())
}
