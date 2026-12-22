//! [`McpAccess`]: who may call an MCP endpoint.

use std::fmt;
use std::future::Future;
use std::sync::Arc;

use axum::http::request::Parts;

use super::principal::Caller;
use crate::core::BoxFuture;
use crate::exceptions::{AppError, MISSING_TOKEN_MESSAGE, UnauthorizedException};

/// A gate that lets a request through or answers it: Python's
/// `dependencies=[...]`.
pub type McpGuard = Arc<dyn Fn(&Parts) -> BoxFuture<'static, Result<(), AppError>> + Send + Sync>;

type Resolver = Arc<dyn Fn(&Parts) -> BoxFuture<'static, Result<Caller, AppError>> + Send + Sync>;

/// Who may call an MCP endpoint.
///
/// An MCP endpoint runs tools on behalf of its caller, so
/// [`mount_mcp`](super::mount_mcp) takes one of these and an endpoint left
/// open by accident does not compile: an open one says
/// [`open`](Self::open).
///
/// ```
/// use axum::http::request::Parts;
/// use tempest_rust_sdk::exceptions::{AppError, UnauthorizedException};
/// use tempest_rust_sdk::mcp::McpAccess;
///
/// struct User {
///     id: String,
/// }
///
/// let access: McpAccess = McpAccess::principal(|parts: &Parts| {
///     let id: Option<String> = parts
///         .headers
///         .get("x-user")
///         .and_then(|value| value.to_str().ok())
///         .map(str::to_owned);
///     async move {
///         let id: String = id.ok_or_else(UnauthorizedException::default)?;
///         Ok::<_, AppError>(Some(User { id }))
///     }
/// });
/// assert_eq!(format!("{access:?}"), "McpAccess { guards: 0, principal: true, open: false }");
/// ```
#[derive(Clone)]
#[must_use]
pub struct McpAccess {
    guards: Vec<McpGuard>,
    resolver: Option<Resolver>,
    open: bool,
}

impl fmt::Debug for McpAccess {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("McpAccess")
            .field("guards", &self.guards.len())
            .field("principal", &self.resolver.is_some())
            .field("open", &self.open)
            .finish()
    }
}

fn resolver<T, F, Fut>(resolve: F) -> Resolver
where
    T: Send + Sync + 'static,
    F: Fn(&Parts) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Result<Option<T>, AppError>> + Send + 'static,
{
    Arc::new(move |parts| {
        let resolving: Fut = resolve(parts);
        Box::pin(async move { Ok(resolving.await?.map_or(Caller::Anonymous, Caller::known)) })
    })
}

impl McpAccess {
    /// Resolve the caller on every request. An `Err` is answered as the
    /// rest of the API answers it, and `None` with a `401`, so a resolver
    /// made for optional users does not open the endpoint.
    ///
    /// What it returns is what [`mcp_principal`](super::mcp_principal)
    /// hands to the tools.
    pub fn principal<T, F, Fut>(resolve: F) -> Self
    where
        T: Send + Sync + 'static,
        F: Fn(&Parts) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<Option<T>, AppError>> + Send + 'static,
    {
        Self {
            guards: Vec::new(),
            resolver: Some(resolver(resolve)),
            open: false,
        }
    }

    /// [`principal`](Self::principal), except that `None` goes through as
    /// an anonymous caller: Python's `principal=` with
    /// `allow_unauthenticated=True`.
    pub fn optional_principal<T, F, Fut>(resolve: F) -> Self
    where
        T: Send + Sync + 'static,
        F: Fn(&Parts) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<Option<T>, AppError>> + Send + 'static,
    {
        Self {
            open: true,
            ..Self::principal(resolve)
        }
    }

    /// Check every request without resolving who calls, as for a shared
    /// secret.
    pub fn guard(guard: McpGuard) -> Self {
        Self {
            guards: vec![guard],
            resolver: None,
            open: false,
        }
    }

    /// Let anyone in: Python's `allow_unauthenticated=True`. Whoever finds
    /// the URL runs the tools.
    pub fn open() -> Self {
        Self {
            guards: Vec::new(),
            resolver: None,
            open: true,
        }
    }

    /// Add a gate. The gates run in order, before the caller is resolved.
    pub fn and_guard(mut self, guard: McpGuard) -> Self {
        self.guards.push(guard);
        self
    }

    /// Run the gates and the resolver.
    pub(super) async fn admit(&self, parts: &Parts) -> Result<Caller, AppError> {
        for guard in &self.guards {
            guard(parts).await?;
        }
        let Some(resolve) = &self.resolver else {
            return Ok(Caller::Unresolved);
        };
        let caller: Caller = resolve(parts).await?;
        if matches!(caller, Caller::Anonymous) && !self.open {
            return Err(UnauthorizedException {
                message: Some(MISSING_TOKEN_MESSAGE.to_owned()),
                ..UnauthorizedException::default()
            }
            .into());
        }
        Ok(caller)
    }
}
