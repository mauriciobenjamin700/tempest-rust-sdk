//! The route guard: Python's `make_flag_dependency`, as a `tower::Layer`
//! (D32).

use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};

use axum::extract::Request;
use axum::response::{IntoResponse, Response};
use tower::{Layer, Service};

use super::service::{FeatureFlags, IsEnabledOptions};
use crate::exceptions::AppError;

/// The keyword arguments of Python's `make_flag_dependency`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FlagDependencyOptions {
    /// The flag state the route requires. `true` (default) opens the route
    /// while the flag is on; `false` opens it only while the flag is off (a
    /// deprecation kill switch).
    pub enabled: bool,
    /// Status of the refusal. Default `404`, so a disabled feature looks
    /// absent; `403` says it exists but is closed.
    pub status_code: u16,
    /// `detail` of the error envelope. Default `"Feature not available"`.
    /// Empty answers `"Internal server error"`, as Python's
    /// `message or cls.message` does.
    pub detail: String,
    /// `code` of the error envelope. Default `"FEATURE_DISABLED"`.
    pub code: String,
}

impl Default for FlagDependencyOptions {
    fn default() -> Self {
        Self {
            enabled: true,
            status_code: 404,
            detail: "Feature not available".to_owned(),
            code: "FEATURE_DISABLED".to_owned(),
        }
    }
}

struct Gate {
    flags: FeatureFlags,
    name: String,
    options: FlagDependencyOptions,
}

/// A route guard on one feature flag: what Python's
/// `make_flag_dependency` builds, as a [`Layer`]. Cheap to clone.
///
/// Put it on a route or a router with `.route_layer(gate)`, the place of
/// FastAPI's `dependencies=[Depends(gate)]`. While the flag's state differs
/// from [`FlagDependencyOptions::enabled`] the route answers the SDK error
/// envelope; a backend failure answers `500`. The flag is read on every
/// request, so a toggle takes effect at once.
///
/// ```
/// use std::sync::Arc;
/// use axum::{Router, routing::get};
/// use tempest_rust_sdk::flags::{
///     FeatureFlags, FeatureFlagsOptions, FlagDependencyOptions, MemoryFeatureFlagBackend,
///     make_flag_dependency,
/// };
///
/// let flags: FeatureFlags = FeatureFlags::new(
///     Arc::new(MemoryFeatureFlagBackend::default()),
///     FeatureFlagsOptions::default(),
/// );
/// let app: Router = Router::new().route(
///     "/checkout/v2",
///     get(|| async { "new checkout" })
///         .route_layer(make_flag_dependency(flags, "new_checkout", FlagDependencyOptions::default())),
/// );
/// ```
#[derive(Clone)]
pub struct FlagDependency {
    gate: Arc<Gate>,
}

impl fmt::Debug for FlagDependency {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("FlagDependency")
            .field("name", &self.gate.name)
            .field("options", &self.gate.options)
            .finish_non_exhaustive()
    }
}

/// Build the guard that opens a route only while flag `name` matches
/// `options.enabled`: Python's `make_flag_dependency`.
pub fn make_flag_dependency(
    flags: FeatureFlags,
    name: impl Into<String>,
    options: FlagDependencyOptions,
) -> FlagDependency {
    FlagDependency {
        gate: Arc::new(Gate {
            flags,
            name: name.into(),
            options,
        }),
    }
}

impl FlagDependency {
    /// Run the check the layer runs, for a gate outside the router.
    ///
    /// # Errors
    ///
    /// The configured envelope when the flag does not match; a `500` when
    /// the backend fails (logged).
    pub async fn check(&self) -> Result<(), AppError> {
        let gate: &Gate = &self.gate;
        if gate
            .flags
            .is_enabled(&gate.name, IsEnabledOptions::default())
            .await?
            == gate.options.enabled
        {
            return Ok(());
        }
        let mut error: AppError = AppError {
            status_code: gate.options.status_code,
            code: gate.options.code.clone(),
            ..AppError::default()
        };
        if !gate.options.detail.is_empty() {
            error.message.clone_from(&gate.options.detail);
        }
        Err(error)
    }
}

impl<S> Layer<S> for FlagDependency {
    type Service = FlagDependencyService<S>;

    fn layer(&self, inner: S) -> Self::Service {
        FlagDependencyService {
            inner,
            dependency: self.clone(),
        }
    }
}

/// The service [`FlagDependency`] wraps around a route.
#[derive(Debug, Clone)]
pub struct FlagDependencyService<S> {
    inner: S,
    dependency: FlagDependency,
}

type BoxFuture<T, E> = Pin<Box<dyn Future<Output = Result<T, E>> + Send>>;

impl<S> Service<Request> for FlagDependencyService<S>
where
    S: Service<Request, Response = Response> + Clone + Send + 'static,
    S::Future: Send + 'static,
{
    type Response = Response;
    type Error = S::Error;
    type Future = BoxFuture<Response, S::Error>;

    fn poll_ready(&mut self, context: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        self.inner.poll_ready(context)
    }

    fn call(&mut self, request: Request) -> Self::Future {
        let clone: S = self.inner.clone();
        let mut inner: S = std::mem::replace(&mut self.inner, clone);
        let dependency: FlagDependency = self.dependency.clone();
        Box::pin(async move {
            if let Err(error) = dependency.check().await {
                return Ok(error.into_response());
            }
            inner.call(request).await
        })
    }
}
