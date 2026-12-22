//! One open connection to an MCP server, and how opening it fails.

use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;

use axum::http::{HeaderName, HeaderValue};
use reqwest::Url;
use rmcp::model::{ClientCapabilities, ErrorData, Implementation, InitializeRequestParams};
use rmcp::service::{ClientInitializeError, Peer, RunningService, ServiceError};
use rmcp::transport::StreamableHttpClientTransport;
use rmcp::transport::async_rw::AsyncRwTransport;
use rmcp::transport::streamable_http_client::StreamableHttpClientTransportConfig;
use rmcp::{RoleClient, serve_client};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};

use super::http::{QuietClient, status_of};
use crate::python::repr_str;

/// How long the handshake and the listing of tools may take. A call has a
/// limit of its own.
pub(super) const SESSION_REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

/// How long a subprocess may take to exit once its input closes.
const EXIT_GRACE: Duration = Duration::from_secs(2);

/// The variables a subprocess inherits. The rest of the environment, where
/// the secrets of a service live, is not passed on.
const INHERITED_VARIABLES: &[&str] = if cfg!(windows) {
    &[
        "APPDATA",
        "HOMEDRIVE",
        "HOMEPATH",
        "LOCALAPPDATA",
        "PATH",
        "PATHEXT",
        "PROCESSOR_ARCHITECTURE",
        "SYSTEMDRIVE",
        "SYSTEMROOT",
        "TEMP",
        "USERNAME",
        "USERPROFILE",
    ]
} else {
    &["HOME", "LOGNAME", "PATH", "SHELL", "TERM", "USER"]
};

/// What went wrong with an MCP server.
///
/// The text names the server and the kind of failure. It never carries the
/// URL, a header or what the server answered, which can hold a credential.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum McpToolsetError {
    /// The toolset is closed.
    NotConnected {
        /// The name of the server.
        name: String,
    },
    /// The URL is not one of `http` or `https`.
    InvalidUrl {
        /// The name of the server.
        name: String,
    },
    /// The token or a header cannot be sent.
    InvalidHeader {
        /// The name of the server.
        name: String,
        /// The name of the header.
        header: String,
    },
    /// The subprocess did not start.
    Spawn {
        /// The name of the server.
        name: String,
        /// What the system said.
        kind: std::io::ErrorKind,
    },
    /// The server did not answer in 30 seconds.
    TimedOut {
        /// The name of the server.
        name: String,
    },
    /// The server answered the handshake or the listing with an error.
    Refused {
        /// The name of the server.
        name: String,
        /// The JSON-RPC code.
        code: i32,
        /// The status, when the refusal was HTTP's.
        status: Option<u16>,
    },
    /// The connection could not be made, or broke, or carried something
    /// that is not MCP.
    Failed {
        /// The name of the server.
        name: String,
    },
}

impl fmt::Display for McpToolsetError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotConnected { name } => {
                write!(formatter, "MCP toolset {} is not connected", repr_str(name))
            }
            Self::InvalidUrl { name } => write!(
                formatter,
                "the URL of the MCP server {} is not an http(s) one",
                repr_str(name)
            ),
            Self::InvalidHeader { name, header } => write!(
                formatter,
                "the header {} of the MCP server {} cannot be sent",
                repr_str(header),
                repr_str(name)
            ),
            Self::Spawn { name, kind } => write!(
                formatter,
                "the MCP server {} did not start: {kind}",
                repr_str(name)
            ),
            Self::TimedOut { name } => write!(
                formatter,
                "the MCP server {} did not answer in {}s",
                repr_str(name),
                SESSION_REQUEST_TIMEOUT.as_secs()
            ),
            Self::Refused {
                name,
                status: Some(status),
                ..
            } => write!(
                formatter,
                "the MCP server {} answered HTTP {status}",
                repr_str(name)
            ),
            Self::Refused { name, code, .. } => write!(
                formatter,
                "the MCP server {} answered with the error {code}",
                repr_str(name)
            ),
            Self::Failed { name } => {
                write!(
                    formatter,
                    "cannot talk to the MCP server {}",
                    repr_str(name)
                )
            }
        }
    }
}

impl std::error::Error for McpToolsetError {}

/// The connection broke during a call. What broke it goes to the log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpConnectionError {
    /// The name of the server.
    pub server: String,
}

impl fmt::Display for McpConnectionError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "the connection to the MCP server {} broke",
            repr_str(&self.server)
        )
    }
}

impl std::error::Error for McpConnectionError {}

/// How to reach a server.
pub(super) enum Endpoint {
    Stdio {
        command: String,
        args: Vec<String>,
        env: BTreeMap<String, String>,
        cwd: Option<PathBuf>,
    },
    Http {
        url: Url,
        token: Option<String>,
        headers: HashMap<HeaderName, HeaderValue>,
    },
}

/// The connection, and the subprocess it talks to.
pub(super) struct Connection {
    service: RunningService<RoleClient, InitializeRequestParams>,
    child: Option<Child>,
}

fn client_info() -> InitializeRequestParams {
    InitializeRequestParams::new(
        ClientCapabilities::default(),
        Implementation::new("tempest-rust-sdk", crate::VERSION),
    )
}

fn spawn(
    command: &str,
    args: &[String],
    env: &BTreeMap<String, String>,
    cwd: Option<&PathBuf>,
) -> std::io::Result<(Child, ChildStdout, ChildStdin)> {
    let mut process: Command = Command::new(command);
    process
        .args(args)
        .env_clear()
        .envs(
            INHERITED_VARIABLES
                .iter()
                .filter_map(|name| Some((*name, std::env::var_os(name)?))),
        )
        .envs(env)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .kill_on_drop(true);
    if let Some(cwd) = cwd {
        process.current_dir(cwd);
    }
    let mut child: Child = process.spawn()?;
    match (child.stdout.take(), child.stdin.take()) {
        (Some(stdout), Some(stdin)) => Ok((child, stdout, stdin)),
        _ => Err(std::io::ErrorKind::BrokenPipe.into()),
    }
}

fn refused(name: &str, error: &ErrorData) -> McpToolsetError {
    McpToolsetError::Refused {
        name: name.to_owned(),
        code: error.code.0,
        status: None,
    }
}

fn transport_failure(name: &str, error: &(dyn std::error::Error + 'static)) -> McpToolsetError {
    match status_of(error) {
        Some(status) => McpToolsetError::Refused {
            name: name.to_owned(),
            code: 0,
            status: Some(status),
        },
        None => McpToolsetError::Failed {
            name: name.to_owned(),
        },
    }
}

fn handshake_failure(name: &str, error: &ClientInitializeError) -> McpToolsetError {
    match error {
        ClientInitializeError::JsonRpcError(error) => refused(name, error),
        ClientInitializeError::TransportError { error, .. } => {
            transport_failure(name, error.error.as_ref())
        }
        _ => McpToolsetError::Failed {
            name: name.to_owned(),
        },
    }
}

/// The failure of a request that is not a call.
pub(super) fn request_failure(name: &str, error: &ServiceError) -> McpToolsetError {
    match error {
        ServiceError::McpError(error) => refused(name, error),
        ServiceError::TransportSend(error) => transport_failure(name, error.error.as_ref()),
        _ => McpToolsetError::Failed {
            name: name.to_owned(),
        },
    }
}

impl Connection {
    /// Reach the server and shake hands with it.
    pub(super) async fn open(name: &str, endpoint: &Endpoint) -> Result<Self, McpToolsetError> {
        let (serving, child) = match endpoint {
            Endpoint::Stdio {
                command,
                args,
                env,
                cwd,
            } => {
                let (child, stdout, stdin) =
                    spawn(command, args, env, cwd.as_ref()).map_err(|error| {
                        McpToolsetError::Spawn {
                            name: name.to_owned(),
                            kind: error.kind(),
                        }
                    })?;
                let transport: AsyncRwTransport<RoleClient, ChildStdout, ChildStdin> =
                    AsyncRwTransport::new_client(stdout, stdin);
                let serving = tokio::time::timeout(
                    SESSION_REQUEST_TIMEOUT,
                    serve_client(client_info(), transport),
                )
                .await;
                (serving, Some(child))
            }
            Endpoint::Http {
                url,
                token,
                headers,
            } => {
                let client: QuietClient =
                    QuietClient::new().map_err(|_| McpToolsetError::Failed {
                        name: name.to_owned(),
                    })?;
                let mut config: StreamableHttpClientTransportConfig =
                    StreamableHttpClientTransportConfig::with_uri(url.as_str())
                        .custom_headers(headers.clone());
                config.auth_header.clone_from(token);
                let transport: StreamableHttpClientTransport<QuietClient> =
                    StreamableHttpClientTransport::with_client(client, config);
                let serving = tokio::time::timeout(
                    SESSION_REQUEST_TIMEOUT,
                    serve_client(client_info(), transport),
                )
                .await;
                (serving, None)
            }
        };
        let service: RunningService<RoleClient, InitializeRequestParams> = serving
            .map_err(|_| McpToolsetError::TimedOut {
                name: name.to_owned(),
            })?
            .map_err(|error| handshake_failure(name, &error))?;
        Ok(Self { service, child })
    }

    pub(super) fn peer(&self) -> Peer<RoleClient> {
        self.service.peer().clone()
    }

    /// Close the connection. A subprocess has two seconds to leave on its
    /// own before it is killed.
    pub(super) async fn close(mut self) {
        let _ = self.service.close_with_timeout(EXIT_GRACE).await;
        if let Some(mut child) = self.child
            && tokio::time::timeout(EXIT_GRACE, child.wait())
                .await
                .is_err()
        {
            let _ = child.kill().await;
        }
    }
}
