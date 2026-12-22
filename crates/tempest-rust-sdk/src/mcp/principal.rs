//! [`mcp_principal`]: who calls, read from inside a tool.

use std::any::Any;
use std::fmt;
use std::sync::Arc;

use axum::http::request::Parts;

use crate::core::timing::short_type_name;

/// Who the resolver of the endpoint found, kept in the request.
#[derive(Clone)]
pub(super) enum Caller {
    /// The endpoint has no resolver.
    Unresolved,
    /// The resolver found nobody, and the endpoint lets that through.
    Anonymous,
    /// The caller, and the name of its type.
    Known(Arc<dyn Any + Send + Sync>, &'static str),
}

impl Caller {
    pub(super) fn known<T: Send + Sync + 'static>(principal: T) -> Self {
        Self::Known(Arc::new(principal), short_type_name::<T>())
    }
}

/// What a tool can know of the request that called it.
#[derive(Clone)]
pub(super) struct McpCall {
    pub(super) parts: Arc<Parts>,
}

tokio::task_local! {
    /// The MCP request being served.
    pub(super) static CURRENT_CALL: McpCall;
}

/// Why [`mcp_principal`] has nobody to return.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum McpPrincipalError {
    /// Not inside a tool called over MCP, or in a task the tool spawned.
    OutsideRequest,
    /// The access of the endpoint resolves no caller.
    NoPrincipal,
    /// The caller is anonymous, which
    /// [`McpAccess::optional_principal`](super::McpAccess::optional_principal)
    /// lets through.
    Anonymous,
    /// The caller is of another type.
    WrongType {
        /// The type the resolver returns.
        found: &'static str,
        /// The type asked for.
        expected: &'static str,
    },
}

impl fmt::Display for McpPrincipalError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::OutsideRequest => {
                formatter.write_str("mcp_principal() called outside an MCP request")
            }
            Self::NoPrincipal => {
                formatter.write_str("the MCP endpoint was mounted without principal=")
            }
            Self::Anonymous => formatter.write_str("the MCP caller is anonymous"),
            Self::WrongType { found, expected } => {
                write!(
                    formatter,
                    "the MCP principal is a {found}, not a {expected}"
                )
            }
        }
    }
}

impl std::error::Error for McpPrincipalError {}

/// The caller the endpoint resolved, inside a tool.
///
/// ```
/// use serde_json::{Map, Value, json};
/// use tempest_rust_sdk::agents::{AgentContext, AgentTool};
/// use tempest_rust_sdk::mcp::mcp_principal;
///
/// struct User {
///     email: String,
/// }
///
/// let whoami: AgentTool = AgentTool::new(
///     "whoami",
///     "The e-mail of the caller.",
///     json!({"type": "object", "properties": {}}),
///     |_arguments: Map<String, Value>, _context: AgentContext| async move {
///         let user = mcp_principal::<User>()?;
///         Ok(user.email.clone())
///     },
/// );
/// assert_eq!(whoami.name, "whoami");
/// ```
///
/// # Errors
///
/// Outside a tool called over MCP, a task the tool spawned included; on an
/// endpoint that resolves no caller; for an anonymous caller; and when the
/// caller is not a `T`.
pub fn mcp_principal<T: Send + Sync + 'static>() -> Result<Arc<T>, McpPrincipalError> {
    let caller: Caller = CURRENT_CALL
        .try_with(|call| {
            call.parts
                .extensions
                .get::<Caller>()
                .cloned()
                .unwrap_or(Caller::Unresolved)
        })
        .map_err(|_| McpPrincipalError::OutsideRequest)?;
    match caller {
        Caller::Unresolved => Err(McpPrincipalError::NoPrincipal),
        Caller::Anonymous => Err(McpPrincipalError::Anonymous),
        Caller::Known(principal, found) => {
            principal
                .downcast::<T>()
                .map_err(|_| McpPrincipalError::WrongType {
                    found,
                    expected: short_type_name::<T>(),
                })
        }
    }
}
