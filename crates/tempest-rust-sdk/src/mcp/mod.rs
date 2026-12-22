//! Model Context Protocol, both ways: Python's `tempest_fastapi_sdk.mcp`.
//!
//! As a server, an [`McpServer`] holds tools and [`mount_mcp`] serves it on
//! a path of an axum app, behind an [`McpAccess`]:
//!
//! - [`add_agent_tools`] exposes the [`AgentTool`](crate::agents::AgentTool)s
//!   you wrote for an agent. A chat [`Tool`](crate::genai::Tool) enters
//!   through [`AgentTool::from_tool`](crate::agents::AgentTool::from_tool).
//! - [`add_axum_routes`] exposes routes you pick from the `OpenAPI` document
//!   of the app, called in process with the credentials of the MCP caller.
//!
//! As a client, an [`McpToolset`] connects to a server, over a subprocess or
//! over HTTP, and hands its tools to an [`Agent`](crate::agents::Agent).
//!
//! The protocol itself is the `rmcp` crate, which no public type here
//! mentions. It logs the messages it carries, arguments and results
//! included, at the `TRACE` level only: keep `rmcp` above it in production.

mod access;
mod client;
mod connection;
mod handler;
mod http;
mod mount;
mod principal;
mod route_call;
mod route_schema;
mod routes;
mod server;
mod translate;

pub use access::{McpAccess, McpGuard};
pub use client::{DEFAULT_MCP_CALL_TIMEOUT, McpHttpOptions, McpStdioOptions, McpToolset};
pub use connection::{McpConnectionError, McpToolsetError};
pub use mount::{AllowedHosts, DEFAULT_MCP_BODY_BYTES, MountMcpOptions, mount_mcp};
pub use principal::{McpPrincipalError, mcp_principal};
pub use routes::{
    AddAxumRoutesOptions, DEFAULT_FORWARDED_HEADERS, DEFAULT_MCP_ROUTE_TIMEOUT, McpRoutesError,
    add_axum_routes,
};
pub use server::{AddAgentToolsOptions, DEFAULT_MCP_TOOL_TIMEOUT, McpServer, add_agent_tools};

/// `90.0` as `90` and `0.3` as `0.3`: Python's `{seconds:g}`.
fn seconds(duration: std::time::Duration) -> String {
    let seconds: f64 = duration.as_secs_f64();
    let shown: String = if seconds >= 1.0 {
        format!("{seconds:.3}")
    } else {
        format!("{seconds:.6}")
    };
    shown.trim_end_matches('0').trim_end_matches('.').to_owned()
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::seconds;

    #[test]
    fn seconds_read_as_python_writes_them() {
        assert_eq!(seconds(Duration::from_secs(120)), "120");
        assert_eq!(seconds(Duration::from_millis(300)), "0.3");
        assert_eq!(seconds(Duration::from_millis(1500)), "1.5");
        assert_eq!(seconds(Duration::ZERO), "0");
    }
}
