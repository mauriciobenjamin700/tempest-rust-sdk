//! Serve an app.

use std::io;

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

/// Bind [`ServerOptions::address`] and serve `app` until Ctrl+C.
///
/// On Ctrl+C the server stops accepting connections and finishes the
/// requests already running before it returns.
///
/// # Errors
///
/// The [`io::Error`] of binding the address or of the accept loop.
pub async fn run_server(app: Router, options: &ServerOptions) -> io::Result<()> {
    let listener: TcpListener = TcpListener::bind(options.address()).await?;
    tracing::info!("Serving on http://{}", listener.local_addr()?);
    axum::serve(listener, app)
        .with_graceful_shutdown(async {
            if tokio::signal::ctrl_c().await.is_err() {
                std::future::pending::<()>().await;
            }
        })
        .await
}
