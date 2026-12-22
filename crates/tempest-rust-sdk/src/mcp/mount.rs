//! [`mount_mcp`]: the endpoint, its gate and its limits.

use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::extract::Request;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use rmcp::transport::streamable_http_server::session::never::NeverSessionManager;
use rmcp::transport::streamable_http_server::{StreamableHttpServerConfig, StreamableHttpService};

use super::access::McpAccess;
use super::handler::Handler;
use super::principal::Caller;
use super::server::McpServer;

/// How large the body of a message may be: 4 MiB.
pub const DEFAULT_MCP_BODY_BYTES: usize = 4 * 1024 * 1024;

type Service = StreamableHttpService<Handler, NeverSessionManager>;

/// The `Host` a request may carry.
///
/// A page a browser opened can point its own domain at a private address
/// and call a server there (DNS rebinding). The `Host` it sends is its own,
/// which is what this refuses, with a `403`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum AllowedHosts {
    /// `localhost`, `127.0.0.1` and `::1`, on any port.
    #[default]
    Loopback,
    /// These ones: `api.example.com` on any port, or
    /// `api.example.com:8443`. An empty list is
    /// [`Loopback`](Self::Loopback).
    Only(Vec<String>),
    /// Any: for an app whose proxy already checks it.
    Any,
}

/// The keyword arguments of [`mount_mcp`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MountMcpOptions {
    /// Where the endpoint lives. Default `"/mcp"`.
    pub path: String,
    /// The `Host` a request may carry. Default: loopback only, so an app
    /// served under a domain names it here.
    pub allowed_hosts: AllowedHosts,
    /// The `Origin` a browser may call from, as
    /// `https://app.example.com:443` or `https://app.example.com:*`. Any
    /// other `Origin` is refused; a client that is not a browser sends
    /// none. Default: none.
    pub allowed_origins: Vec<String>,
    /// The largest message body; a larger one is a `413`. Default
    /// [`DEFAULT_MCP_BODY_BYTES`].
    pub max_body_bytes: usize,
}

impl Default for MountMcpOptions {
    fn default() -> Self {
        Self {
            path: "/mcp".to_owned(),
            allowed_hosts: AllowedHosts::default(),
            allowed_origins: Vec::new(),
            max_body_bytes: DEFAULT_MCP_BODY_BYTES,
        }
    }
}

fn config(options: MountMcpOptions) -> StreamableHttpServerConfig {
    let config: StreamableHttpServerConfig = StreamableHttpServerConfig::default()
        .with_legacy_session_mode(false)
        .with_sse_retry(None)
        .with_allowed_origins(options.allowed_origins)
        .enforce_origin_validation()
        .with_max_request_body_bytes(options.max_body_bytes);
    match options.allowed_hosts {
        AllowedHosts::Only(hosts) if !hosts.is_empty() => config.with_allowed_hosts(hosts),
        AllowedHosts::Only(_) | AllowedHosts::Loopback => config,
        AllowedHosts::Any => config.disable_allowed_hosts(),
    }
}

async fn serve(service: Arc<Service>, access: Arc<McpAccess>, request: Request) -> Response {
    let (mut parts, body) = request.into_parts();
    let caller: Caller = match access.admit(&parts).await {
        Ok(caller) => caller,
        Err(error) => return error.into_response(),
    };
    parts.extensions.insert(caller);
    service
        .handle(Request::from_parts(parts, body))
        .await
        .map(Body::new)
}

/// Serve `server` over streamable HTTP on a path of `app`.
///
/// Each request passes `access` first, and one that is refused gets the
/// answer the rest of the API gives and never reaches the server. Requests
/// are independent: there is no session, and so no session to steal.
///
/// ```
/// use axum::Router;
/// use tempest_rust_sdk::mcp::{
///     AllowedHosts, McpAccess, McpServer, MountMcpOptions, mount_mcp,
/// };
///
/// let app: Router = mount_mcp(
///     Router::new(),
///     McpServer::new("orders", "1.0.0"),
///     McpAccess::open(),
///     MountMcpOptions {
///         allowed_hosts: AllowedHosts::Only(vec!["api.example.com".to_owned()]),
///         ..MountMcpOptions::default()
///     },
/// );
/// # let _ = app;
/// ```
///
/// # Panics
///
/// As `Router::route` does, when `path` is not a valid route or is taken.
pub fn mount_mcp<S>(
    app: Router<S>,
    server: McpServer,
    access: McpAccess,
    options: MountMcpOptions,
) -> Router<S>
where
    S: Clone + Send + Sync + 'static,
{
    let path: String = options.path.clone();
    let handler: Handler = Handler(Arc::new(server));
    let service: Arc<Service> = Arc::new(StreamableHttpService::new(
        move || Ok(handler.clone()),
        Arc::new(NeverSessionManager::default()),
        config(options),
    ));
    let access: Arc<McpAccess> = Arc::new(access);
    let endpoint =
        move |request: Request| serve(Arc::clone(&service), Arc::clone(&access), request);
    app.route(
        &path,
        get(endpoint.clone())
            .post(endpoint.clone())
            .delete(endpoint),
    )
}
