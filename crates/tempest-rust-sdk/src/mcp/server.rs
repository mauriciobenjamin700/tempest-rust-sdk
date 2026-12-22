//! [`McpServer`] and [`add_agent_tools`]: what an endpoint offers.

use std::collections::HashSet;
use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use indexmap::IndexMap;
use serde_json::{Map, Value};

use super::route_call::RouteTool;
use super::route_schema::inline_definitions;
use crate::agents::AgentTool;

/// How long a tool of an agent may run in one call: two minutes, what the
/// default [`AgentBudget`](crate::agents::AgentBudget) gives a whole run.
pub const DEFAULT_MCP_TOOL_TIMEOUT: Duration = Duration::from_secs(120);

/// What runs when a tool is called.
pub(super) enum McpToolBody {
    Agent {
        tool: AgentTool,
        timeout: Option<Duration>,
    },
    Route(RouteTool),
}

/// One tool of a server.
pub(super) struct McpTool {
    pub(super) name: String,
    pub(super) description: String,
    pub(super) input_schema: Map<String, Value>,
    pub(super) output_schema: Option<Map<String, Value>>,
    pub(super) body: McpToolBody,
}

/// The tools an MCP endpoint offers, and how it presents itself: the part
/// of `FastMCP` the SDK uses. Resources and prompts are not served.
///
/// ```
/// use tempest_rust_sdk::agents::{AgentContext, AgentTool, text_tool};
/// use tempest_rust_sdk::mcp::{AddAgentToolsOptions, McpServer, add_agent_tools};
///
/// let shout: AgentTool = text_tool(
///     "shout",
///     "Return the text in upper case.",
///     |text: String, _context: AgentContext| async move { Ok(text.to_uppercase()) },
/// );
/// let mut server: McpServer = McpServer::new("tools", "1.0.0");
/// add_agent_tools(&mut server, [shout], AddAgentToolsOptions::default());
/// assert_eq!(server.tool_names(), ["shout"]);
/// ```
#[derive(Clone)]
pub struct McpServer {
    pub(super) name: String,
    pub(super) version: String,
    pub(super) instructions: Option<String>,
    pub(super) tools: IndexMap<String, Arc<McpTool>>,
}

impl fmt::Debug for McpServer {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("McpServer")
            .field("name", &self.name)
            .field("version", &self.version)
            .field("tools", &self.tool_names())
            .finish_non_exhaustive()
    }
}

impl McpServer {
    /// A server with no tools. Clients show `name` and `version`.
    #[must_use]
    pub fn new(name: impl Into<String>, version: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            version: version.into(),
            instructions: None,
            tools: IndexMap::new(),
        }
    }

    /// The same server, telling the model of the client what it is for.
    #[must_use]
    pub fn with_instructions(mut self, instructions: impl Into<String>) -> Self {
        self.instructions = Some(instructions.into());
        self
    }

    /// The name of every tool, in the order they are listed.
    #[must_use]
    pub fn tool_names(&self) -> Vec<&str> {
        self.tools.keys().map(String::as_str).collect()
    }

    /// Register a tool, replacing the one that had its name.
    pub(super) fn add_tool(&mut self, tool: McpTool) {
        let name: String = tool.name.clone();
        if self.tools.insert(name.clone(), Arc::new(tool)).is_some() {
            tracing::warn!(tool = name, "an MCP tool replaced another of the same name");
        }
    }

    /// `name`, or its first free variant: `search_2`, `search_3`.
    pub(super) fn free_name(&self, name: &str, taken: &HashSet<String>) -> String {
        let is_taken =
            |name: &str| -> bool { self.tools.contains_key(name) || taken.contains(name) };
        if !is_taken(name) {
            return name.to_owned();
        }
        let mut counter: usize = 2;
        loop {
            let candidate: String = format!("{name}_{counter}");
            if !is_taken(&candidate) {
                return candidate;
            }
            counter += 1;
        }
    }
}

/// The keyword arguments of [`add_agent_tools`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AddAgentToolsOptions {
    /// How long one call may take; `None` lifts the limit. Default
    /// [`DEFAULT_MCP_TOOL_TIMEOUT`].
    pub timeout: Option<Duration>,
}

impl Default for AddAgentToolsOptions {
    fn default() -> Self {
        Self {
            timeout: Some(DEFAULT_MCP_TOOL_TIMEOUT),
        }
    }
}

/// Expose tools of an agent, with the schema they declare.
///
/// Each call runs under a fresh
/// [`AgentContext`](crate::agents::AgentContext) and answers the text
/// followed by the artifacts: images and audio as such, anything else as an
/// embedded resource. An [`AgentToolError`](crate::agents::AgentToolError)
/// reaches the client with its message; any other failure as
/// `tool failed: <Type>`.
///
/// A tool replaces the one of the same name.
pub fn add_agent_tools(
    server: &mut McpServer,
    tools: impl IntoIterator<Item = AgentTool>,
    options: AddAgentToolsOptions,
) {
    for tool in tools {
        let input_schema: Map<String, Value> = match &tool.parameters {
            Value::Object(schema) => inline_definitions(schema.clone()),
            _ => Map::new(),
        };
        server.add_tool(McpTool {
            name: tool.name.clone(),
            description: tool.description.clone(),
            input_schema,
            output_schema: None,
            body: McpToolBody::Agent {
                tool,
                timeout: options.timeout,
            },
        });
    }
}
