//! Drain in-flight requests before exit: Python's
//! `GracefulShutdownMiddleware`.
//!
//! An orchestrator removes a replica with `SIGTERM` and, after a grace
//! period, `SIGKILL`; a request still running then is severed, a `502` the
//! client sees as a flaky API. Once draining, the middleware answers new
//! requests `503` with `Retry-After`, so the load balancer stops routing
//! here, and counts the ones in flight so shutdown can wait them out.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::task::{Context, Poll};
use std::time::Duration;

use axum::body::Body;
use axum::extract::Request;
use axum::http::header::{CONNECTION, CONTENT_LENGTH, CONTENT_TYPE, RETRY_AFTER};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::Response;
use tokio::sync::Notify;
use tower::{Layer, Service};

use super::exempt::PathExemption;
use crate::schemas::link_headers::unquote;

/// The body of the `503` served while draining.
pub const SHUTTING_DOWN_BODY: &str = r#"{"detail":"Server is shutting down."}"#;

/// The keyword arguments of Python's `GracefulShutdownMiddleware`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GracefulShutdownOptions {
    /// How long [`GracefulShutdownMiddleware::wait_drained`] waits for the
    /// requests in flight. 30 seconds by default.
    pub drain_timeout: Duration,
    /// `Retry-After` seconds on the `503`. 5 by default.
    pub retry_after: u64,
    /// Paths, by equality, still served while draining. Usually none:
    /// a health route answering `503` is what deregisters the instance.
    pub exempt_paths: Vec<String>,
    /// Path prefixes still served while draining. Textual: `/api/sse`
    /// covers `/api/sse/stream` and `/api/sse-legacy`.
    pub exempt_prefixes: Vec<String>,
}

impl Default for GracefulShutdownOptions {
    fn default() -> Self {
        Self {
            drain_timeout: Duration::from_secs(30),
            retry_after: 5,
            exempt_paths: Vec::new(),
            exempt_prefixes: Vec::new(),
        }
    }
}

#[derive(Debug)]
struct DrainState {
    drain_timeout: Duration,
    retry_after: u64,
    exemption: PathExemption,
    in_flight: AtomicUsize,
    draining: AtomicBool,
    idle: Notify,
}

/// Count in-flight requests and refuse new ones with `503` while
/// draining: Python's `GracefulShutdownMiddleware`.
///
/// Keep a clone (they share the state), add it as a layer, and call
/// [`begin_drain`](Self::begin_drain) while the server still accepts
/// connections. Then [`wait_drained`](Self::wait_drained) waits for the
/// requests already running. A request counts until the app returns its
/// response; a streamed body is not waited for.
///
/// [`run_server`](super::run_server), like uvicorn, stops accepting
/// connections on `SIGTERM`, so a drain started there refuses nothing. Start
/// it **before** `SIGTERM`, from a signal the server leaves alone, sent by
/// the orchestrator's pre-stop hook (`kill -USR1 1 && sleep 15`).
///
/// ```
/// use axum::{Router, routing::get};
/// use tempest_rust_sdk::api::{GracefulShutdownMiddleware, GracefulShutdownOptions};
///
/// let shutdown: GracefulShutdownMiddleware =
///     GracefulShutdownMiddleware::new(GracefulShutdownOptions::default());
/// let app: Router = Router::new()
///     .route("/api/items", get(|| async { "ok" }))
///     .layer(shutdown.clone());
/// shutdown.begin_drain();
/// assert!(shutdown.is_draining());
/// ```
#[derive(Debug, Clone)]
pub struct GracefulShutdownMiddleware {
    state: Arc<DrainState>,
}

impl Default for GracefulShutdownMiddleware {
    fn default() -> Self {
        Self::new(GracefulShutdownOptions::default())
    }
}

impl GracefulShutdownMiddleware {
    /// A helper that is not draining and has nothing in flight.
    #[must_use]
    pub fn new(options: GracefulShutdownOptions) -> Self {
        Self {
            state: Arc::new(DrainState {
                drain_timeout: options.drain_timeout,
                retry_after: options.retry_after,
                exemption: PathExemption::new(options.exempt_paths, options.exempt_prefixes),
                in_flight: AtomicUsize::new(0),
                draining: AtomicBool::new(false),
                idle: Notify::new(),
            }),
        }
    }

    /// The configured drain timeout.
    #[must_use]
    pub fn drain_timeout(&self) -> Duration {
        self.state.drain_timeout
    }

    /// The configured `Retry-After` seconds.
    #[must_use]
    pub fn retry_after(&self) -> u64 {
        self.state.retry_after
    }

    /// The number of requests being served.
    #[must_use]
    pub fn in_flight(&self) -> usize {
        self.state.in_flight.load(Ordering::SeqCst)
    }

    /// Whether draining has begun.
    #[must_use]
    pub fn is_draining(&self) -> bool {
        self.state.draining.load(Ordering::SeqCst)
    }

    /// Start draining (idempotent): new non-exempt requests get `503`.
    pub fn begin_drain(&self) {
        if !self.state.draining.swap(true, Ordering::SeqCst) {
            tracing::info!(
                "graceful shutdown: draining (in-flight={})",
                self.in_flight()
            );
        }
    }

    /// Wait until no request is in flight, or the drain timeout passes.
    ///
    /// `true` when everything finished in time; `false`, with a warning
    /// logged, when the timeout passed with requests still running.
    pub async fn wait_drained(&self) -> bool {
        let idle = async {
            loop {
                let mut notified = std::pin::pin!(self.state.idle.notified());
                notified.as_mut().enable();
                if self.in_flight() == 0 {
                    return;
                }
                notified.await;
            }
        };
        if tokio::time::timeout(self.state.drain_timeout, idle)
            .await
            .is_ok()
        {
            return true;
        }
        tracing::warn!(
            "graceful shutdown: drain timed out with {} request(s) in flight",
            self.in_flight()
        );
        false
    }

    /// Start draining when one of `signals` arrives: Python's
    /// `install_signal_handlers`.
    ///
    /// Hook a signal the server leaves alone (`SignalKind::user_defined1()`,
    /// `SIGUSR1`). [`run_server`](super::run_server) handles `SIGTERM` and
    /// `SIGINT` itself. Must be called inside a tokio runtime; each signal
    /// gets a task that lives as long as the runtime.
    ///
    /// # Errors
    ///
    /// The [`std::io::Error`] of registering a signal.
    #[cfg(unix)]
    pub fn install_signal_handlers(
        &self,
        signals: &[tokio::signal::unix::SignalKind],
    ) -> std::io::Result<()> {
        for kind in signals {
            let mut stream: tokio::signal::unix::Signal = tokio::signal::unix::signal(*kind)?;
            let shutdown: Self = self.clone();
            tokio::spawn(async move {
                while stream.recv().await.is_some() {
                    shutdown.begin_drain();
                }
            });
        }
        Ok(())
    }
}

impl DrainState {
    fn refusal(&self) -> Response {
        let mut response: Response = Response::new(Body::from(SHUTTING_DOWN_BODY));
        *response.status_mut() = StatusCode::SERVICE_UNAVAILABLE;
        let headers: &mut HeaderMap = response.headers_mut();
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        headers.insert(CONTENT_LENGTH, HeaderValue::from(SHUTTING_DOWN_BODY.len()));
        headers.insert(RETRY_AFTER, HeaderValue::from(self.retry_after));
        headers.insert(CONNECTION, HeaderValue::from_static("close"));
        response
    }
}

/// Decrements the in-flight count when the request ends, even cancelled.
struct InFlight(Arc<DrainState>);

impl InFlight {
    fn enter(state: &Arc<DrainState>) -> Self {
        state.in_flight.fetch_add(1, Ordering::SeqCst);
        Self(Arc::clone(state))
    }
}

impl Drop for InFlight {
    fn drop(&mut self) {
        if self.0.in_flight.fetch_sub(1, Ordering::SeqCst) == 1 {
            self.0.idle.notify_waiters();
        }
    }
}

impl<S> Layer<S> for GracefulShutdownMiddleware {
    type Service = GracefulShutdownService<S>;

    fn layer(&self, inner: S) -> Self::Service {
        GracefulShutdownService {
            inner,
            state: Arc::clone(&self.state),
        }
    }
}

/// The service [`GracefulShutdownMiddleware`] wraps around the app.
#[derive(Debug, Clone)]
pub struct GracefulShutdownService<S> {
    inner: S,
    state: Arc<DrainState>,
}

type BoxFuture<T, E> = Pin<Box<dyn Future<Output = Result<T, E>> + Send>>;

impl<S> Service<Request> for GracefulShutdownService<S>
where
    S: Service<Request, Response = Response> + Send + 'static,
    S::Future: Send + 'static,
{
    type Response = Response;
    type Error = S::Error;
    type Future = BoxFuture<Response, S::Error>;

    fn poll_ready(&mut self, context: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        self.inner.poll_ready(context)
    }

    fn call(&mut self, request: Request) -> Self::Future {
        if self.state.draining.load(Ordering::SeqCst)
            && !self.state.exemption.matches(&unquote(request.uri().path()))
        {
            let response: Response = self.state.refusal();
            return Box::pin(async move { Ok(response) });
        }
        let guard: InFlight = InFlight::enter(&self.state);
        let future: S::Future = self.inner.call(request);
        Box::pin(async move {
            let response: Result<Response, S::Error> = future.await;
            drop(guard);
            response
        })
    }
}
