//! [`McpToolset`]: the tools of an MCP server for an agent, Python's
//! `mcp.client`.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt;
use std::path::PathBuf;
use std::sync::{Arc, PoisonError, RwLock};
use std::time::Duration;

use axum::http::{HeaderName, HeaderValue};
use reqwest::Url;
use rmcp::RoleClient;
use rmcp::model::{CallToolRequestParams, CallToolResponse, CallToolResult, ErrorCode};
use rmcp::service::{Peer, ServiceError};
use serde_json::{Map, Value};
use tokio::sync::Mutex;
use tokio::time::Instant;

use super::connection::{
    Connection, Endpoint, McpConnectionError, McpToolsetError, SESSION_REQUEST_TIMEOUT,
    request_failure,
};
use super::seconds;
use super::translate::translate;
use crate::agents::{AgentContext, AgentTool, AgentToolError, ToolResult};
use crate::genai::ToolError;
use crate::python::repr_str;

/// How long one call of a remote tool may take: 30 seconds.
pub const DEFAULT_MCP_CALL_TIMEOUT: Duration = Duration::from_secs(30);

/// The JSON-RPC code of a request that ran out of time.
const REQUEST_TIMEOUT: i32 = -32001;

/// The keyword arguments of [`McpToolset::stdio`].
#[derive(Clone)]
pub struct McpStdioOptions {
    /// Variables of the subprocess. Of the environment of this process it
    /// inherits only the likes of `PATH` and `HOME`, so a key it needs is
    /// passed here.
    pub env: BTreeMap<String, String>,
    /// Its working directory. Default: the one of this process.
    pub cwd: Option<PathBuf>,
    /// Put before the name of each tool, to tell the `search` of two
    /// servers apart.
    pub prefix: String,
    /// How long one call may take. Default [`DEFAULT_MCP_CALL_TIMEOUT`].
    pub timeout: Duration,
    /// The remote names to use; `None` uses all.
    pub include: Option<HashSet<String>>,
}

impl Default for McpStdioOptions {
    fn default() -> Self {
        Self {
            env: BTreeMap::new(),
            cwd: None,
            prefix: String::new(),
            timeout: DEFAULT_MCP_CALL_TIMEOUT,
            include: None,
        }
    }
}

impl fmt::Debug for McpStdioOptions {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("McpStdioOptions")
            .field("env", &self.env.keys().collect::<Vec<&String>>())
            .field("cwd", &self.cwd)
            .field("prefix", &self.prefix)
            .field("timeout", &self.timeout)
            .field("include", &self.include)
            .finish()
    }
}

/// The keyword arguments of [`McpToolset::http`].
#[derive(Clone)]
pub struct McpHttpOptions {
    /// Sent as `Authorization: Bearer <token>`.
    pub token: Option<String>,
    /// More headers of every request.
    pub headers: Vec<(String, String)>,
    /// As in [`McpStdioOptions::prefix`].
    pub prefix: String,
    /// How long one call may take. Default [`DEFAULT_MCP_CALL_TIMEOUT`].
    pub timeout: Duration,
    /// The remote names to use; `None` uses all.
    pub include: Option<HashSet<String>>,
}

impl Default for McpHttpOptions {
    fn default() -> Self {
        Self {
            token: None,
            headers: Vec::new(),
            prefix: String::new(),
            timeout: DEFAULT_MCP_CALL_TIMEOUT,
            include: None,
        }
    }
}

impl fmt::Debug for McpHttpOptions {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let headers: Vec<&String> = self.headers.iter().map(|(name, _)| name).collect();
        formatter
            .debug_struct("McpHttpOptions")
            .field("token", &self.token.as_ref().map(|_| "***"))
            .field("headers", &headers)
            .field("prefix", &self.prefix)
            .field("timeout", &self.timeout)
            .field("include", &self.include)
            .finish()
    }
}

/// What the tools of a toolset share with it.
struct Remote {
    name: String,
    timeout: Duration,
    peer: RwLock<Option<Peer<RoleClient>>>,
}

/// The tools of one MCP server, for an [`Agent`](crate::agents::Agent):
/// Python's `MCPToolset`.
///
/// Open it with [`connect`](Self::connect), hand [`tools`](Self::tools) to
/// the agent, and close it with [`disconnect`](Self::disconnect). The tools
/// call through this connection: once it is closed they fail with a text
/// the model can read.
///
/// What the server answers is data from outside. It reaches the model as
/// the result of a tool, so use servers you trust with what the agent can
/// do.
///
/// ```no_run
/// use tempest_rust_sdk::agents::AgentTool;
/// use tempest_rust_sdk::mcp::{McpStdioOptions, McpToolset, McpToolsetError};
///
/// # async fn run() -> Result<(), McpToolsetError> {
/// let time: McpToolset = McpToolset::stdio(
///     "uvx",
///     ["mcp-server-time"],
///     "time",
///     McpStdioOptions::default(),
/// );
/// time.connect().await?;
/// let tools: Vec<AgentTool> = time.tools().await?;
/// # let _ = tools;
/// time.disconnect().await;
/// # Ok(())
/// # }
/// ```
pub struct McpToolset {
    remote: Arc<Remote>,
    endpoint: Endpoint,
    prefix: String,
    include: Option<HashSet<String>>,
    connection: Mutex<Option<Connection>>,
}

impl fmt::Debug for McpToolset {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("McpToolset")
            .field("name", &self.remote.name)
            .field("prefix", &self.prefix)
            .field("timeout", &self.remote.timeout)
            .field("include", &self.include)
            .field("connected", &self.connected())
            .finish_non_exhaustive()
    }
}

/// The headers of the options, checked. `Err` with the name of the one
/// that cannot be sent.
fn header_map(headers: &[(String, String)]) -> Result<HashMap<HeaderName, HeaderValue>, String> {
    headers
        .iter()
        .map(|(name, value)| {
            let header: HeaderName =
                HeaderName::try_from(name.as_str()).map_err(|_| name.clone())?;
            let mut value: HeaderValue = HeaderValue::from_str(value).map_err(|_| name.clone())?;
            value.set_sensitive(true);
            Ok((header, value))
        })
        .collect()
}

impl McpToolset {
    fn new(
        endpoint: Endpoint,
        name: String,
        prefix: String,
        timeout: Duration,
        include: Option<HashSet<String>>,
    ) -> Self {
        Self {
            remote: Arc::new(Remote {
                name,
                timeout,
                peer: RwLock::new(None),
            }),
            endpoint,
            prefix,
            include,
            connection: Mutex::new(None),
        }
    }

    /// A server started as a subprocess and spoken to over its standard
    /// input and output. [`connect`](Self::connect) starts it and
    /// [`disconnect`](Self::disconnect), or dropping the toolset, stops it.
    ///
    /// The command runs as it is, with no shell.
    #[must_use]
    pub fn stdio(
        command: impl Into<String>,
        args: impl IntoIterator<Item = impl Into<String>>,
        name: impl Into<String>,
        options: McpStdioOptions,
    ) -> Self {
        Self::new(
            Endpoint::Stdio {
                command: command.into(),
                args: args.into_iter().map(Into::into).collect(),
                env: options.env,
                cwd: options.cwd,
            },
            name.into(),
            options.prefix,
            options.timeout,
            options.include,
        )
    }

    /// A server over streamable HTTP. A redirect to another origin is not
    /// followed: it would take the credentials along.
    ///
    /// # Errors
    ///
    /// When `url` is not an `http` or `https` one, or the token or a header
    /// cannot be sent.
    pub fn http(
        url: &str,
        name: impl Into<String>,
        options: McpHttpOptions,
    ) -> Result<Self, McpToolsetError> {
        let name: String = name.into();
        let url: Url = Url::parse(url)
            .ok()
            .filter(|url| matches!(url.scheme(), "http" | "https") && url.has_host())
            .ok_or_else(|| McpToolsetError::InvalidUrl { name: name.clone() })?;
        let invalid = |header: String| McpToolsetError::InvalidHeader {
            name: name.clone(),
            header,
        };
        if let Some(token) = &options.token {
            HeaderValue::from_str(token).map_err(|_| invalid("Authorization".to_owned()))?;
        }
        let headers: HashMap<HeaderName, HeaderValue> =
            header_map(&options.headers).map_err(invalid)?;
        Ok(Self::new(
            Endpoint::Http {
                url,
                token: options.token,
                headers,
            },
            name,
            options.prefix,
            options.timeout,
            options.include,
        ))
    }

    /// Whether [`connect`](Self::connect) ran and
    /// [`disconnect`](Self::disconnect) has not.
    #[must_use]
    pub fn connected(&self) -> bool {
        self.remote.peer().is_some()
    }

    /// Open the connection, starting the subprocess when there is one. On
    /// an open toolset it does nothing.
    ///
    /// # Errors
    ///
    /// When the server cannot be reached, refuses, or does not answer in 30
    /// seconds.
    pub async fn connect(&self) -> Result<(), McpToolsetError> {
        let mut connection = self.connection.lock().await;
        if connection.is_none() {
            let opened: Connection = Connection::open(&self.remote.name, &self.endpoint).await?;
            self.remote.set_peer(Some(opened.peer()));
            *connection = Some(opened);
        }
        Ok(())
    }

    /// Close the connection, stopping the subprocess when there is one. On
    /// a closed toolset it does nothing.
    pub async fn disconnect(&self) {
        let mut connection = self.connection.lock().await;
        self.remote.set_peer(None);
        if let Some(open) = connection.take() {
            open.close().await;
        }
    }

    /// The tools of the server, in its order, each under its remote name
    /// after the prefix.
    ///
    /// # Errors
    ///
    /// When the toolset is not connected, or the listing fails or takes
    /// more than 30 seconds.
    pub async fn tools(&self) -> Result<Vec<AgentTool>, McpToolsetError> {
        let name: &str = &self.remote.name;
        let peer: Peer<RoleClient> =
            self.remote
                .peer()
                .ok_or_else(|| McpToolsetError::NotConnected {
                    name: name.to_owned(),
                })?;
        let listed: Vec<rmcp::model::Tool> =
            tokio::time::timeout(SESSION_REQUEST_TIMEOUT, peer.list_all_tools())
                .await
                .map_err(|_| McpToolsetError::TimedOut {
                    name: name.to_owned(),
                })?
                .map_err(|error| request_failure(name, &error))?;
        Ok(listed
            .into_iter()
            .filter(|tool| {
                self.include
                    .as_ref()
                    .is_none_or(|names| names.contains(tool.name.as_ref()))
            })
            .map(|tool| self.adapt(tool))
            .collect())
    }

    fn adapt(&self, tool: rmcp::model::Tool) -> AgentTool {
        let remote: Arc<Remote> = Arc::clone(&self.remote);
        let name: String = tool.name.into_owned();
        AgentTool::new(
            format!("{}{name}", self.prefix),
            tool.description.unwrap_or_default().into_owned(),
            Value::Object(Arc::unwrap_or_clone(tool.input_schema)),
            move |arguments, context| {
                let remote: Arc<Remote> = Arc::clone(&remote);
                let name: String = name.clone();
                async move { remote.call(&name, arguments, &context).await }
            },
        )
    }
}

impl Remote {
    fn peer(&self) -> Option<Peer<RoleClient>> {
        self.peer
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    fn set_peer(&self, peer: Option<Peer<RoleClient>>) {
        *self.peer.write().unwrap_or_else(PoisonError::into_inner) = peer;
    }

    /// What is left for a call: the limit of the toolset or the time the
    /// run has, whichever ends first.
    fn budget(&self, context: &AgentContext) -> Duration {
        context.deadline.map_or(self.timeout, |deadline| {
            self.timeout
                .min(deadline.saturating_duration_since(Instant::now()))
        })
    }

    /// Call a remote tool. What the model can act on is an
    /// [`AgentToolError`]; a broken connection is not.
    async fn call(
        &self,
        tool: &str,
        arguments: Map<String, Value>,
        context: &AgentContext,
    ) -> Result<ToolResult, ToolError> {
        let server: String = repr_str(&self.name);
        let shown: String = repr_str(tool);
        let Some(peer) = self.peer() else {
            return Err(
                AgentToolError::new(format!("the MCP server {server} is not connected")).into(),
            );
        };
        let budget: Duration = self.budget(context);
        if budget.is_zero() {
            return Err(AgentToolError::new(format!(
                "no time left in this run to call the MCP tool {shown}"
            ))
            .into());
        }
        let timed_out = || -> ToolError {
            AgentToolError::new(format!(
                "the MCP tool {shown} on {server} timed out after {}s",
                seconds(budget)
            ))
            .into()
        };
        let request: CallToolRequestParams =
            CallToolRequestParams::new(tool.to_owned()).with_arguments(arguments);
        let answered: Result<CallToolResponse, ServiceError> =
            tokio::time::timeout(budget, peer.call_tool_once(request))
                .await
                .map_err(|_| timed_out())?;
        let result: CallToolResult = match answered {
            Ok(CallToolResponse::Complete(result)) => result,
            Ok(_) => {
                return Err(AgentToolError::new(format!(
                    "the MCP tool {shown} asks for input, which a run cannot give"
                ))
                .into());
            }
            Err(ServiceError::McpError(error)) if error.code == ErrorCode(REQUEST_TIMEOUT) => {
                return Err(timed_out());
            }
            Err(ServiceError::McpError(error)) => {
                return Err(AgentToolError::new(format!(
                    "the MCP server {server} refused {shown}: {}",
                    error.message
                ))
                .into());
            }
            Err(error) => {
                let failure: McpToolsetError = request_failure(&self.name, &error);
                tracing::warn!(tool, %failure, "a call to an MCP server failed");
                return Err(McpConnectionError {
                    server: self.name.clone(),
                }
                .into());
            }
        };
        translate(tool, &result, context).map_err(Into::into)
    }
}
