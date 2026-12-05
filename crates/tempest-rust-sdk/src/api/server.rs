//! Serve an app.

use std::future::Future;
use std::io;
use std::net::SocketAddr;
use std::task::Poll;

use axum::Router;
use tokio::net::TcpListener;

/// Host bound when [`ServerOptions::host`] is `None`: loopback only.
pub const DEFAULT_HOST: &str = "127.0.0.1";

/// Port bound when [`ServerOptions::port`] is `None`.
pub const DEFAULT_PORT: u16 = 8000;

/// Where [`run_server`] listens.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ServerOptions {
    /// Interface to bind. `None` binds [`DEFAULT_HOST`]; `0.0.0.0` only
    /// when another machine must reach the service.
    pub host: Option<String>,
    /// Port to bind. `None` binds [`DEFAULT_PORT`]; `0` lets the system
    /// pick one.
    pub port: Option<u16>,
}

impl ServerOptions {
    /// The `host:port` address these options bind.
    ///
    /// ```
    /// use tempest_rust_sdk::api::ServerOptions;
    ///
    /// assert_eq!(ServerOptions::default().address(), "127.0.0.1:8000");
    /// ```
    #[must_use]
    pub fn address(&self) -> String {
        format!(
            "{}:{}",
            self.host.as_deref().unwrap_or(DEFAULT_HOST),
            self.port.unwrap_or(DEFAULT_PORT)
        )
    }
}

/// The address the server listens on, the ASGI `scope["server"]`.
///
/// [`run_server`] puts it in every request's extensions; read it with
/// `Extension<ServerAddress>` or `request.extensions().get::<ServerAddress>()`.
/// The OpenTelemetry middleware (feature `otel`) writes it to `http.host`
/// and `net.host.port`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerAddress {
    /// The bound interface (`"127.0.0.1"`, `"::1"`), or any name a test
    /// wants to report.
    pub host: String,
    /// The bound port.
    pub port: u16,
}

impl From<SocketAddr> for ServerAddress {
    fn from(address: SocketAddr) -> Self {
        Self {
            host: address.ip().to_string(),
            port: address.port(),
        }
    }
}

/// Bind [`ServerOptions::address`] and serve `app` until Ctrl+C or
/// `SIGTERM`.
///
/// On either signal the server stops accepting connections and finishes the
/// requests already running before it returns, as uvicorn does. The peer
/// address reaches the app as [`ConnectInfo<SocketAddr>`](axum::extract::ConnectInfo),
/// which [`get_client_ip_from_scope`](super::get_client_ip_from_scope) falls
/// back to, like the ASGI `client`, and the bound address as
/// [`ServerAddress`], like the ASGI `server`.
///
/// # Errors
///
/// The [`io::Error`] of binding the address or of the accept loop.
pub async fn run_server(app: Router, options: &ServerOptions) -> io::Result<()> {
    let listener: TcpListener = TcpListener::bind(options.address()).await?;
    let local: SocketAddr = listener.local_addr()?;
    tracing::info!("Serving on http://{local}");
    let app: Router = app.layer(axum::Extension(ServerAddress::from(local)));
    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(shutdown_signal())
    .await
}

/// Resolves on Ctrl+C or, on Unix, `SIGTERM`. A signal that cannot be
/// registered never fires.
async fn shutdown_signal() {
    let interrupt = async {
        if tokio::signal::ctrl_c().await.is_err() {
            std::future::pending::<()>().await;
        }
    };
    #[cfg(unix)]
    let terminate = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut stream) => {
                stream.recv().await;
            }
            Err(_) => std::future::pending::<()>().await,
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();
    let mut interrupt = std::pin::pin!(interrupt);
    let mut terminate = std::pin::pin!(terminate);
    std::future::poll_fn(|context| {
        if interrupt.as_mut().poll(context).is_ready()
            || terminate.as_mut().poll(context).is_ready()
        {
            Poll::Ready(())
        } else {
            Poll::Pending
        }
    })
    .await;
}
