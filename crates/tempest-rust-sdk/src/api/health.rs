//! Liveness and readiness endpoints.

use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Json, Response};
use axum::routing::get;
use indexmap::IndexMap;
use serde_json::{Map, Value};
use tokio::task::JoinSet;

#[cfg(feature = "db")]
use crate::db::AsyncDatabaseManager;

/// An async dependency check: `true` when healthy.
///
/// A check that panics or runs past the timeout counts as `false`.
pub type HealthCheck = Arc<dyn Fn() -> Pin<Box<dyn Future<Output = bool> + Send>> + Send + Sync>;

/// Wrap an async function as a [`HealthCheck`].
///
/// ```
/// use tempest_rust_sdk::api::{HealthCheck, health_check};
///
/// let cache: HealthCheck = health_check(|| async { true });
/// ```
pub fn health_check<F, Fut>(check: F) -> HealthCheck
where
    F: Fn() -> Fut + Send + Sync + 'static,
    Fut: Future<Output = bool> + Send + 'static,
{
    Arc::new(move || Box::pin(check()))
}

/// How [`make_health_router`] builds its routes.
#[derive(Clone)]
pub struct HealthRouterOptions {
    /// Checked as `database`, before the other checks.
    #[cfg(feature = "db")]
    pub db: Option<Arc<AsyncDatabaseManager>>,
    /// Named checks, reported in this order.
    pub checks: IndexMap<String, HealthCheck>,
    /// Path prefix of both routes.
    pub prefix: String,
    /// OpenAPI tag of the routes.
    pub tag: String,
    /// Sent as `version` in the readiness body when set.
    pub version: Option<String>,
    /// Send each check's result in `checks`. Turn off when the names
    /// should not reach a public load balancer.
    pub expose_checks: bool,
    /// Longest a single check may run. `None` waits forever.
    pub timeout: Option<Duration>,
}

impl Default for HealthRouterOptions {
    fn default() -> Self {
        Self {
            #[cfg(feature = "db")]
            db: None,
            checks: IndexMap::new(),
            prefix: "/health".to_owned(),
            tag: "health".to_owned(),
            version: None,
            expose_checks: true,
            timeout: Some(Duration::from_secs(3)),
        }
    }
}

impl fmt::Debug for HealthRouterOptions {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("HealthRouterOptions")
            .field("checks", &self.checks.keys().collect::<Vec<_>>())
            .field("prefix", &self.prefix)
            .field("tag", &self.tag)
            .field("version", &self.version)
            .field("expose_checks", &self.expose_checks)
            .field("timeout", &self.timeout)
            .finish_non_exhaustive()
    }
}

/// A [`HealthRouterOptions`] value [`make_health_router`] refuses.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HealthConfigError(pub String);

impl fmt::Display for HealthConfigError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for HealthConfigError {}

async fn run_check(name: String, check: HealthCheck, timeout: Option<Duration>) -> bool {
    let outcome = match timeout {
        Some(limit) => tokio::time::timeout(limit, check()).await.ok(),
        None => Some(check().await),
    };
    if outcome.is_none() {
        tracing::warn!("Health check '{name}' timed out after {timeout:?}");
    }
    outcome.unwrap_or(false)
}

async fn readiness(
    checks: Arc<IndexMap<String, HealthCheck>>,
    timeout: Option<Duration>,
    expose_checks: bool,
    version: Option<String>,
) -> Response {
    let mut running: JoinSet<(usize, bool)> = JoinSet::new();
    for (index, (name, check)) in checks.iter().enumerate() {
        let (name, check): (String, HealthCheck) = (name.clone(), Arc::clone(check));
        running.spawn(async move { (index, run_check(name, check, timeout).await) });
    }
    let mut outcomes: Vec<bool> = vec![false; checks.len()];
    while let Some(joined) = running.join_next().await {
        match joined {
            Ok((index, healthy)) => outcomes[index] = healthy,
            Err(error) => tracing::warn!("Health check raised {error}"),
        }
    }
    let ready: bool = outcomes.iter().all(|healthy| *healthy);
    let mut payload: Map<String, Value> = Map::new();
    payload.insert(
        "status".to_owned(),
        Value::from(if ready { "ready" } else { "not_ready" }),
    );
    if expose_checks {
        let results: Map<String, Value> = checks
            .keys()
            .cloned()
            .zip(outcomes.into_iter().map(Value::from))
            .collect();
        payload.insert("checks".to_owned(), Value::Object(results));
    }
    if let Some(version) = version {
        payload.insert("version".to_owned(), Value::from(version));
    }
    let status: StatusCode = if ready {
        StatusCode::OK
    } else {
        StatusCode::SERVICE_UNAVAILABLE
    };
    (status, Json(Value::Object(payload))).into_response()
}

/// `GET {prefix}/liveness` and `GET {prefix}/readiness`.
///
/// Liveness always answers `200 {"status": "ok"}`: the process is up.
/// Readiness runs every check at once and answers `200` with
/// `"status": "ready"` when all pass, `503` with `"not_ready"` otherwise.
/// With no check, the service is ready.
///
/// ```
/// use axum::Router;
/// use tempest_rust_sdk::api::{HealthRouterOptions, health_check, make_health_router};
///
/// let options = HealthRouterOptions {
///     checks: [("cache".to_owned(), health_check(|| async { true }))].into_iter().collect(),
///     version: Some("1.2.3".to_owned()),
///     ..HealthRouterOptions::default()
/// };
/// let health: Router = make_health_router(options).unwrap();
/// ```
///
/// # Errors
///
/// [`HealthConfigError`] when `timeout` is zero.
pub fn make_health_router<S>(options: HealthRouterOptions) -> Result<Router<S>, HealthConfigError>
where
    S: Clone + Send + Sync + 'static,
{
    if options.timeout.is_some_and(|limit| limit.is_zero()) {
        return Err(HealthConfigError(format!(
            "timeout must be positive or None, got {}",
            options.timeout.unwrap_or_default().as_secs_f64()
        )));
    }
    let mut checks: IndexMap<String, HealthCheck> = IndexMap::new();
    #[cfg(feature = "db")]
    if let Some(db) = options.db {
        checks.insert(
            "database".to_owned(),
            health_check(move || {
                let db: Arc<AsyncDatabaseManager> = Arc::clone(&db);
                async move { db.health_check().await }
            }),
        );
    }
    checks.extend(options.checks);
    let checks: Arc<IndexMap<String, HealthCheck>> = Arc::new(checks);
    let (timeout, expose_checks, version) =
        (options.timeout, options.expose_checks, options.version);
    let routes: Router<S> = Router::new()
        .route(
            "/liveness",
            get(|| async { Json(serde_json::json!({"status": "ok"})) }),
        )
        .route(
            "/readiness",
            get(move || readiness(Arc::clone(&checks), timeout, expose_checks, version.clone())),
        );
    if options.prefix.is_empty() {
        return Ok(routes);
    }
    Ok(Router::new().nest(&options.prefix, routes))
}
