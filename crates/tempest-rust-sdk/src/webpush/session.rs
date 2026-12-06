//! The HTTP step of a dispatch: what `pywebpush` does with its
//! `requests_session`.

use std::fmt;
use std::sync::Arc;

use crate::core::BoxFuture;
use crate::http_client::egress::blocked_in;
use crate::http_client::{
    BlockedDestinationError, EgressGuard, EgressGuardOptions, HttpClientConfigError, Resolver,
};
use crate::retry::seconds;

/// One encrypted push, ready to post.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WebPushRequest {
    /// The subscription endpoint.
    pub url: String,
    /// Header names in lower case, as `pywebpush` writes them.
    pub headers: Vec<(String, String)>,
    /// The encrypted body; empty when the payload was empty.
    pub body: Vec<u8>,
    /// The address the egress check accepted for a resolved host: Python's
    /// pinned address. `None` for an IP literal or with
    /// `allow_private_networks`. [`ReqwestWebPushSession`] does not connect
    /// to it: its resolver is the egress guard, which validates the answer
    /// it connects to.
    pub pinned_address: Option<std::net::IpAddr>,
}

/// Why a post got no status back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WebPushSessionError {
    /// The connection's DNS answer was not public (the egress guard of the
    /// default session refused it).
    Blocked(BlockedDestinationError),
    /// Any other transport failure, named as the `requests` exception
    /// Python reports (`ConnectionError`, `ConnectTimeout`, `ReadTimeout`).
    Request(String),
}

impl fmt::Display for WebPushSessionError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Blocked(blocked) => blocked.fmt(formatter),
            Self::Request(name) => formatter.write_str(name),
        }
    }
}

impl std::error::Error for WebPushSessionError {}

/// Posts a [`WebPushRequest`] and returns the status: the seam where the
/// Python dispatcher builds a `requests` session per dispatch.
///
/// [`ReqwestWebPushSession`] is the one the dispatcher builds; another
/// implementation sends through a proxy, records, or (in the contract
/// tests) points every endpoint at a local server.
pub trait WebPushSession: Send + Sync {
    /// Post `request`, never following a redirect.
    ///
    /// # Errors
    ///
    /// [`WebPushSessionError`] when no status came back.
    fn post(&self, request: WebPushRequest) -> BoxFuture<'_, Result<u16, WebPushSessionError>>;
}

/// The default [`WebPushSession`], on `reqwest` with `rustls`.
///
/// A push without payload still sends `Content-Length: 0`, as `requests`
/// does: push services answer `411` to a `POST` without a length.
///
/// Redirects are never followed (a `3xx` is a failed delivery) and the
/// timeout bounds the connect and each read, as in Python. Unless private
/// networks are allowed, the egress guard is the client's DNS resolver, so
/// the connection goes to an address the guard validated from the same
/// answer, and the proxy settings of the environment are ignored.
#[derive(Clone)]
pub struct ReqwestWebPushSession {
    client: reqwest::Client,
}

impl fmt::Debug for ReqwestWebPushSession {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ReqwestWebPushSession")
            .finish_non_exhaustive()
    }
}

impl ReqwestWebPushSession {
    /// A session whose connect and reads wait at most `timeout` seconds,
    /// guarded by `resolver` unless `allow_private_networks`.
    ///
    /// # Errors
    ///
    /// [`HttpClientConfigError`] when the TLS backend fails to start.
    pub fn new(
        timeout: f64,
        allow_private_networks: bool,
        resolver: Resolver,
    ) -> Result<Self, HttpClientConfigError> {
        let mut builder: reqwest::ClientBuilder = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(seconds(timeout))
            .read_timeout(seconds(timeout));
        if !allow_private_networks {
            let guard: EgressGuard = EgressGuard::new(EgressGuardOptions {
                allow_private_networks: false,
                resolver,
            });
            builder = builder.dns_resolver(Arc::new(guard)).no_proxy();
        }
        let client: reqwest::Client = builder
            .build()
            .map_err(|error| HttpClientConfigError(error.to_string()))?;
        Ok(Self { client })
    }
}

/// The `requests` exception Python names for this transport failure.
fn request_error(error: &reqwest::Error) -> WebPushSessionError {
    if let Some(blocked) = blocked_in(error) {
        return WebPushSessionError::Blocked(blocked);
    }
    let name: &str = match (error.is_connect(), error.is_timeout()) {
        (true, true) => "ConnectTimeout",
        (false, true) => "ReadTimeout",
        (false, false) if error.is_builder() => "InvalidURL",
        (_, false) => "ConnectionError",
    };
    WebPushSessionError::Request(name.to_owned())
}

impl WebPushSession for ReqwestWebPushSession {
    fn post(&self, request: WebPushRequest) -> BoxFuture<'_, Result<u16, WebPushSessionError>> {
        Box::pin(async move {
            let empty: bool = request.body.is_empty();
            let mut builder: reqwest::RequestBuilder =
                self.client.post(&request.url).body(request.body);
            if empty {
                builder = builder.header(reqwest::header::CONTENT_LENGTH, "0");
            }
            for (name, value) in &request.headers {
                builder = builder.header(name.as_str(), value.as_str());
            }
            let response: reqwest::Response = builder
                .send()
                .await
                .map_err(|error| request_error(&error))?;
            let status: u16 = response.status().as_u16();
            let _ = response.bytes().await;
            Ok(status)
        })
    }
}
