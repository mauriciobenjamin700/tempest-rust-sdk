//! Async HTTP client with retry, a per-host circuit breaker and request id
//! propagation, plus the egress policy for untrusted destinations.
//!
//! Port of `tempest_fastapi_sdk.utils.http_client` (and `utils._egress`),
//! behind the `http` feature, as the Python `[http]` extra. [`HttpClient`]
//! sits on `reqwest` with `rustls`; what `httpx` does to a request (the
//! `base_url` merge, `params=`, the JSON, form and multipart bodies, the
//! line splitting of a stream) is reproduced byte for byte and compared
//! with the Python SDK in `tests/http_contract.rs`.
//!
//! * Retries cover connect errors, read timeouts (while
//!   [`RetryPolicy::retry_on_read_timeout`]) and the statuses of
//!   [`RetryPolicy::retry_statuses`]. Another `4xx` is never retried, and a
//!   body that cannot be replayed ([`RequestContent::Stream`]) is sent once.
//! * `Retry-After` is not read: the backoff is the policy's, as in Python.
//! * The current request id ([`get_request_id`])
//!   goes out in [`REQUEST_ID_HEADER`] unless the call sets that header.
//! * Redirects are not followed, as `httpx` does by default.
//!
//! ```no_run
//! use tempest_rust_sdk::http_client::{HttpClient, HttpClientOptions, RequestOptions};
//!
//! # async fn run() -> Result<(), Box<dyn std::error::Error>> {
//! let client: HttpClient = HttpClient::new(HttpClientOptions {
//!     base_url: "https://api.example.com".to_owned(),
//!     ..HttpClientOptions::default()
//! })?;
//! let response = client.get("/users/me", RequestOptions::default()).await?;
//! let me: serde_json::Value = response.json()?;
//! # Ok(())
//! # }
//! ```

mod breaker;
pub(crate) mod egress;
mod encode;
mod form;
#[cfg(feature = "testing")]
mod in_process;
mod stream;

#[cfg(feature = "testing")]
pub(crate) use in_process::InProcess;

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use axum::body::Bytes;
use axum::http::header::{CONTENT_LENGTH, CONTENT_TYPE};
use axum::http::{HeaderMap, HeaderName, HeaderValue};
use reqwest::{Method, Url};
use serde::de::DeserializeOwned;
use serde_json::Value;

pub use breaker::CircuitOpenError;
pub use egress::{
    AddressParseError, BlockedDestinationError, EgressGuard, EgressGuardOptions, Resolver,
    is_public_address, is_public_ip, system_resolver,
};
pub use encode::FilePart;
pub use form::form_encode;
pub use reqwest;
pub use stream::{ByteStream, LineStream};

use crate::core::{Clock, get_request_id, monotonic_clock};
use crate::python::dumps_compact;
use crate::retry::{RetryPolicy, Sleep, seconds, tokio_sleep};
use crate::schemas::link_headers::urlencode;
use breaker::Breakers;
use egress::{Host, blocked_in, url_host};
use encode::{apply_params, merge_url, multipart_body};

/// Default outbound header carrying the inbound correlation id.
pub const REQUEST_ID_HEADER: &str = "X-Request-ID";

/// The constructor arguments of [`HttpClient`]: Python's keyword
/// arguments, with their defaults, plus the clock and sleep the tests fix.
#[derive(Clone)]
pub struct HttpClientOptions {
    /// Prefix of relative URLs. Empty requires absolute URLs.
    pub base_url: String,
    /// Seconds a connect, and each read, may take. A call's own
    /// [`RequestOptions::timeout`] overrides it for the reads.
    pub timeout: f64,
    /// Attempts, backoff and retried statuses.
    pub retry_policy: RetryPolicy,
    /// Failed calls in a row that open a host's circuit. `0` turns the
    /// breaker off.
    pub failure_threshold: u32,
    /// Seconds an open circuit refuses calls before letting one through.
    pub recovery_seconds: f64,
    /// Headers on every request (an `Authorization`, say). A call's header
    /// of the same name, in any case, wins.
    pub default_headers: Vec<(String, String)>,
    /// Verify TLS certificates. Turn off only for internal mTLS or a
    /// self-signed development certificate.
    pub verify_tls: bool,
    /// Send the current request id in [`request_id_header`](Self::request_id_header).
    pub propagate_request_id: bool,
    /// Header the request id goes out in (surrounding blanks stripped).
    pub request_id_header: String,
    /// Refuse destinations inside the server's network. `None` (default,
    /// as in Python) reaches any host, which suits a client that only calls
    /// URLs the service itself configures. With a guard, the proxy settings
    /// of the environment are ignored, since a proxy would resolve the name
    /// past the guard.
    pub egress: Option<EgressGuard>,
    /// The breaker's clock (seconds, monotonic).
    pub clock: Clock,
    /// What the retry loop awaits between attempts.
    pub sleep: Sleep,
}

impl Default for HttpClientOptions {
    fn default() -> Self {
        Self {
            base_url: String::new(),
            timeout: 10.0,
            retry_policy: RetryPolicy::default(),
            failure_threshold: 5,
            recovery_seconds: 30.0,
            default_headers: Vec::new(),
            verify_tls: true,
            propagate_request_id: true,
            request_id_header: REQUEST_ID_HEADER.to_owned(),
            egress: None,
            clock: monotonic_clock(),
            sleep: tokio_sleep(),
        }
    }
}

#[cfg(feature = "settings")]
impl From<crate::settings::HttpClientKwargs> for HttpClientOptions {
    fn from(kwargs: crate::settings::HttpClientKwargs) -> Self {
        Self {
            base_url: kwargs.base_url,
            default_headers: kwargs.default_headers.into_iter().collect(),
            ..Self::default()
        }
    }
}

impl fmt::Debug for HttpClientOptions {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("HttpClientOptions")
            .field("base_url", &self.base_url)
            .field("timeout", &self.timeout)
            .field("retry_policy", &self.retry_policy)
            .field("failure_threshold", &self.failure_threshold)
            .field("recovery_seconds", &self.recovery_seconds)
            .field("verify_tls", &self.verify_tls)
            .field("propagate_request_id", &self.propagate_request_id)
            .field("request_id_header", &self.request_id_header)
            .field("egress", &self.egress)
            .finish_non_exhaustive()
    }
}

/// A raw body: Python's `content=`.
#[derive(Debug)]
pub enum RequestContent {
    /// Bytes, sent again on every retry.
    Bytes(Bytes),
    /// A body read once (a stream, a file): the request gets a single
    /// attempt, because a retry would send a drained body.
    Stream(reqwest::Body),
}

/// The body of a request. One kind at a time, where `httpx` takes four
/// keyword arguments and picks the first one set.
#[derive(Debug)]
pub enum RequestBody {
    /// Python's `json=`: compact JSON, non-ASCII kept, `application/json`.
    Json(Value),
    /// Python's `data=` alone: `application/x-www-form-urlencoded`. An
    /// empty list sends no body.
    Form(Vec<(String, String)>),
    /// Python's `data=` with `files=`: `multipart/form-data`, the fields
    /// first. Without files it is [`Form`](Self::Form).
    Multipart {
        /// The text fields.
        data: Vec<(String, String)>,
        /// The files, by field name.
        files: Vec<(String, FilePart)>,
    },
    /// Python's `content=`.
    Content(RequestContent),
}

/// The per-call keyword arguments of `HTTPClient.request`.
#[derive(Debug, Default)]
pub struct RequestOptions {
    /// Query-string parameters. Like `httpx` 0.28, a list (even an empty
    /// one) **replaces** the URL's own query; `None` keeps it.
    pub params: Option<Vec<(String, String)>>,
    /// The body.
    pub body: Option<RequestBody>,
    /// Headers merged over [`HttpClientOptions::default_headers`] and the
    /// propagated request id.
    pub headers: Vec<(String, String)>,
    /// Seconds each read of this call may take.
    pub timeout: Option<f64>,
}

/// A response whose body was read: the `httpx.Response` a non-streaming
/// call returns.
#[derive(Debug, Clone)]
pub struct HttpResponse {
    /// The status code.
    pub status: u16,
    /// The response headers.
    pub headers: HeaderMap,
    /// The body.
    pub content: Bytes,
    /// The URL that was requested.
    pub url: Url,
}

impl HttpResponse {
    /// The body as text (UTF-8, invalid bytes replaced).
    #[must_use]
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.content).into_owned()
    }

    /// The body parsed as JSON.
    ///
    /// # Errors
    ///
    /// The `serde_json` error when the body is not a `T`.
    pub fn json<T: DeserializeOwned>(&self) -> Result<T, serde_json::Error> {
        serde_json::from_slice(&self.content)
    }

    /// Whether the status is `2xx`.
    #[must_use]
    pub fn is_success(&self) -> bool {
        (200..300).contains(&self.status)
    }
}

/// Why a call failed. The Python exception each variant stands for is in
/// its documentation.
#[derive(Debug)]
#[non_exhaustive]
pub enum HttpClientError {
    /// The host's circuit is open: `CircuitOpenError`.
    CircuitOpen(CircuitOpenError),
    /// No connection could be made (refused, unreachable, DNS failure, or
    /// the connect timeout): `httpx.ConnectError`.
    Connect(reqwest::Error),
    /// The response, or a piece of a streamed one, did not arrive in time:
    /// `httpx.ReadTimeout`.
    ReadTimeout,
    /// Any other transport failure, such as a server that closed the
    /// connection without answering: `httpx.RemoteProtocolError` and the
    /// rest of `httpx.TransportError`.
    Transport(reqwest::Error),
    /// A streamed call answered a status that is not `2xx` and is not
    /// retried: `httpx.HTTPStatusError`. A `4xx`/`5xx` carries its body.
    Status(Box<HttpResponse>),
    /// The URL cannot be requested: `httpx.InvalidURL` /
    /// `httpx.UnsupportedProtocol`.
    InvalidUrl(String),
    /// A header name or value is not valid HTTP.
    InvalidHeader(String),
    /// The egress guard refused the destination.
    BlockedDestination(BlockedDestinationError),
}

impl fmt::Display for HttpClientError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::CircuitOpen(error) => error.fmt(formatter),
            Self::Connect(error) | Self::Transport(error) => error.fmt(formatter),
            Self::ReadTimeout => formatter.write_str("read timed out"),
            Self::Status(response) => {
                write!(formatter, "HTTP {} from {}", response.status, response.url)
            }
            Self::InvalidUrl(message) | Self::InvalidHeader(message) => {
                formatter.write_str(message)
            }
            Self::BlockedDestination(error) => error.fmt(formatter),
        }
    }
}

impl std::error::Error for HttpClientError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Connect(error) | Self::Transport(error) => Some(error),
            Self::CircuitOpen(error) => Some(error),
            Self::BlockedDestination(error) => Some(error),
            _ => None,
        }
    }
}

impl HttpClientError {
    /// Map a `reqwest` failure onto the `httpx` classes.
    pub(crate) fn from_reqwest(error: reqwest::Error) -> Self {
        if let Some(blocked) = blocked_in(&error) {
            return Self::BlockedDestination(blocked);
        }
        if error.is_connect() {
            Self::Connect(error)
        } else if error.is_timeout() {
            Self::ReadTimeout
        } else {
            Self::Transport(error)
        }
    }

    /// Whether another attempt may follow under `policy`.
    fn retryable(&self, policy: &RetryPolicy) -> bool {
        match self {
            Self::Connect(_) => true,
            Self::ReadTimeout => policy.retry_on_read_timeout,
            _ => false,
        }
    }

    /// Whether the failure counts against the host's breaker: every attempt
    /// that ended without a response.
    fn counts(&self) -> bool {
        matches!(
            self,
            Self::Connect(_) | Self::ReadTimeout | Self::Transport(_)
        )
    }
}

/// Configuration error of [`HttpClient::new`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpClientConfigError(pub String);

impl fmt::Display for HttpClientConfigError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for HttpClientConfigError {}

/// The body of one attempt, rebuilt from what the call passed.
#[derive(Debug)]
enum PreparedBody {
    Empty,
    Bytes {
        content: Bytes,
        content_type: Option<String>,
    },
    Multipart {
        data: Vec<(String, String)>,
        files: Vec<(String, FilePart)>,
    },
    Stream(Option<reqwest::Body>),
}

impl PreparedBody {
    fn new(body: Option<RequestBody>) -> Self {
        match body {
            None => Self::Empty,
            Some(RequestBody::Json(value)) => Self::Bytes {
                content: Bytes::from(dumps_compact(&value, false)),
                content_type: Some("application/json".to_owned()),
            },
            Some(RequestBody::Multipart { data, files }) if !files.is_empty() => {
                Self::Multipart { data, files }
            }
            Some(RequestBody::Form(data) | RequestBody::Multipart { data, .. }) => {
                if data.is_empty() {
                    Self::Empty
                } else {
                    Self::Bytes {
                        content: Bytes::from(urlencode(&data)),
                        content_type: Some("application/x-www-form-urlencoded".to_owned()),
                    }
                }
            }
            Some(RequestBody::Content(RequestContent::Bytes(content))) => Self::Bytes {
                content,
                content_type: None,
            },
            Some(RequestBody::Content(RequestContent::Stream(body))) => Self::Stream(Some(body)),
        }
    }

    fn replayable(&self) -> bool {
        !matches!(self, Self::Stream(_))
    }
}

/// A call, ready to be sent as many times as its policy allows.
#[derive(Debug)]
pub(crate) struct Prepared {
    method: Method,
    url: Url,
    host: String,
    headers: HeaderMap,
    body: PreparedBody,
    timeout: Duration,
}

pub(crate) struct Inner {
    client: reqwest::Client,
    base_url: Option<Url>,
    timeout: f64,
    policy: RetryPolicy,
    breakers: Breakers,
    propagate_request_id: bool,
    request_id_header: HeaderName,
    egress: Option<EgressGuard>,
    sleep: Sleep,
    #[cfg(feature = "testing")]
    in_process: Option<in_process::InProcess>,
}

impl Inner {
    /// Send one attempt and wait for the response head.
    async fn send(&self, prepared: &mut Prepared) -> Result<reqwest::Response, HttpClientError> {
        let mut builder: reqwest::RequestBuilder = self
            .client
            .request(prepared.method.clone(), prepared.url.clone())
            .headers(prepared.headers.clone());
        let content_type: Option<String> = match &mut prepared.body {
            PreparedBody::Empty => {
                if matches!(prepared.method, Method::POST | Method::PUT | Method::PATCH)
                    && !prepared.headers.contains_key(CONTENT_LENGTH)
                {
                    builder = builder.header(CONTENT_LENGTH, "0").body(Bytes::new());
                }
                None
            }
            PreparedBody::Bytes {
                content,
                content_type,
            } => {
                builder = builder.body(content.clone());
                content_type.clone()
            }
            PreparedBody::Multipart { data, files } => {
                let boundary: String = uuid::Uuid::new_v4().simple().to_string();
                builder = builder.body(multipart_body(&boundary, data, files));
                Some(format!("multipart/form-data; boundary={boundary}"))
            }
            PreparedBody::Stream(body) => {
                if let Some(body) = body.take() {
                    builder = builder.body(body);
                }
                None
            }
        };
        if let Some(content_type) = content_type
            && !prepared.headers.contains_key(CONTENT_TYPE)
        {
            builder = builder.header(CONTENT_TYPE, content_type);
        }
        #[cfg(feature = "testing")]
        if let Some(answer) = &self.in_process {
            return answer(builder.build().map_err(HttpClientError::from_reqwest)?).await;
        }
        match tokio::time::timeout(prepared.timeout, builder.send()).await {
            Err(_) => Err(HttpClientError::ReadTimeout),
            Ok(Err(error)) => Err(HttpClientError::from_reqwest(error)),
            Ok(Ok(response)) => Ok(response),
        }
    }

    /// Read a whole body, each piece within the call's timeout.
    async fn read(
        response: &mut reqwest::Response,
        timeout: Duration,
    ) -> Result<Bytes, HttpClientError> {
        let mut content: Vec<u8> = Vec::new();
        loop {
            match tokio::time::timeout(timeout, response.chunk()).await {
                Err(_) => return Err(HttpClientError::ReadTimeout),
                Ok(Err(error)) => return Err(HttpClientError::from_reqwest(error)),
                Ok(Ok(None)) => return Ok(Bytes::from(content)),
                Ok(Ok(Some(chunk))) => content.extend_from_slice(&chunk),
            }
        }
    }

    async fn backoff(&self, attempt: u32) {
        (self.sleep)(seconds(self.policy.sleep_for(attempt))).await;
    }
}

/// Async HTTP client with retries, a per-host circuit breaker and request
/// id propagation: Python's `HTTPClient`.
///
/// Cheap to clone and safe to share: clones use the same connection pool
/// and the same breakers.
#[derive(Clone)]
pub struct HttpClient {
    inner: Arc<Inner>,
}

impl fmt::Debug for HttpClient {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("HttpClient")
            .field("base_url", &self.inner.base_url)
            .finish_non_exhaustive()
    }
}

fn header_map(pairs: &[(String, String)]) -> Result<HeaderMap, String> {
    let mut headers: HeaderMap = HeaderMap::new();
    for (name, value) in pairs {
        let name: HeaderName = HeaderName::from_bytes(name.as_bytes())
            .map_err(|_| format!("invalid header name: {name}"))?;
        let value: HeaderValue =
            HeaderValue::from_str(value).map_err(|_| format!("invalid value for header {name}"))?;
        headers.append(name, value);
    }
    Ok(headers)
}

impl HttpClient {
    /// A client configured by `options`.
    ///
    /// # Errors
    ///
    /// [`HttpClientConfigError`] when the request id header is blank (the
    /// message is Python's `ValueError`), the base URL does not parse, a
    /// default header is not valid HTTP, or the TLS backend fails to start.
    pub fn new(options: HttpClientOptions) -> Result<Self, HttpClientConfigError> {
        let request_id_header: &str = options.request_id_header.trim();
        if request_id_header.is_empty() {
            return Err(HttpClientConfigError(
                "request_id_header must be a non-empty header name".to_owned(),
            ));
        }
        let request_id_header: HeaderName = HeaderName::from_bytes(request_id_header.as_bytes())
            .map_err(|_| {
                HttpClientConfigError(format!("invalid header name: {request_id_header}"))
            })?;
        let base_url: Option<Url> = if options.base_url.is_empty() {
            None
        } else {
            Some(Url::parse(&options.base_url).map_err(|error| {
                HttpClientConfigError(format!("invalid base_url {}: {error}", options.base_url))
            })?)
        };
        let default_headers: HeaderMap =
            header_map(&options.default_headers).map_err(HttpClientConfigError)?;
        let mut builder: reqwest::ClientBuilder = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(seconds(options.timeout))
            .default_headers(default_headers)
            .tls_danger_accept_invalid_certs(!options.verify_tls);
        if let Some(guard) = &options.egress {
            builder = builder.dns_resolver(Arc::new(guard.clone())).no_proxy();
        }
        let client: reqwest::Client = builder
            .build()
            .map_err(|error| HttpClientConfigError(error.to_string()))?;
        Ok(Self {
            inner: Arc::new(Inner {
                client,
                base_url,
                timeout: options.timeout,
                breakers: Breakers::new(
                    options.failure_threshold,
                    options.recovery_seconds,
                    options.clock,
                ),
                policy: options.retry_policy,
                propagate_request_id: options.propagate_request_id,
                request_id_header,
                egress: options.egress,
                sleep: options.sleep,
                #[cfg(feature = "testing")]
                in_process: None,
            }),
        })
    }

    /// Resolve the URL, merge the headers and freeze the body.
    fn prepare(
        &self,
        method: Method,
        url: &str,
        options: RequestOptions,
    ) -> Result<Prepared, HttpClientError> {
        let inner: &Inner = &self.inner;
        let mut url: Url =
            merge_url(inner.base_url.as_ref(), url).map_err(HttpClientError::InvalidUrl)?;
        if let Some(params) = &options.params {
            apply_params(&mut url, params);
        }
        if let Some(guard) = &inner.egress {
            guard
                .check_literal(&url)
                .map_err(HttpClientError::BlockedDestination)?;
        }
        let host: String = match url_host(&url) {
            Some(Host::Ipv4(address)) => address.to_string(),
            Some(Host::Ipv6(address)) => address.to_string(),
            Some(Host::Domain(name)) => name.to_owned(),
            None => "_unknown_".to_owned(),
        };
        let mut headers: HeaderMap =
            header_map(&options.headers).map_err(HttpClientError::InvalidHeader)?;
        if inner.propagate_request_id
            && !headers.contains_key(&inner.request_id_header)
            && let Some(request_id) = get_request_id()
            && let Ok(value) = HeaderValue::from_str(&request_id)
        {
            headers.insert(inner.request_id_header.clone(), value);
        }
        Ok(Prepared {
            method,
            url,
            host,
            headers,
            body: PreparedBody::new(options.body),
            timeout: seconds(options.timeout.unwrap_or(inner.timeout)),
        })
    }

    /// Perform a request with retries and the circuit breaker.
    ///
    /// Any status comes back as a response: the caller checks `4xx`, which
    /// is never retried. A retried status that is still there after the
    /// last attempt comes back too.
    ///
    /// # Errors
    ///
    /// [`HttpClientError::CircuitOpen`] when the host's breaker is open,
    /// the last transport error when every attempt failed, or the first one
    /// that is not retried.
    pub async fn request(
        &self,
        method: Method,
        url: &str,
        options: RequestOptions,
    ) -> Result<HttpResponse, HttpClientError> {
        self.request_limited(method, url, options, u32::MAX).await
    }

    /// [`request`](Self::request) with at most `limit` attempts, for a call
    /// that must not reach the server twice. The breaker counts it as any
    /// other.
    pub(crate) async fn request_limited(
        &self,
        method: Method,
        url: &str,
        options: RequestOptions,
        limit: u32,
    ) -> Result<HttpResponse, HttpClientError> {
        let inner: &Inner = &self.inner;
        let mut prepared: Prepared = self.prepare(method, url, options)?;
        inner
            .breakers
            .check(&prepared.host)
            .map_err(HttpClientError::CircuitOpen)?;
        let max_attempts: u32 = if prepared.body.replayable() {
            inner.policy.max_attempts.get().min(limit)
        } else {
            1
        };
        let mut attempt: u32 = 1;
        loop {
            let outcome: Result<HttpResponse, HttpClientError> = async {
                let mut response: reqwest::Response = inner.send(&mut prepared).await?;
                let content: Bytes = Inner::read(&mut response, prepared.timeout).await?;
                Ok(HttpResponse {
                    status: response.status().as_u16(),
                    headers: response.headers().clone(),
                    content,
                    url: prepared.url.clone(),
                })
            }
            .await;
            match outcome {
                Err(error) => {
                    if attempt < max_attempts && error.retryable(&inner.policy) {
                        inner.backoff(attempt).await;
                        attempt += 1;
                        continue;
                    }
                    if error.counts() {
                        inner.breakers.record(&prepared.host, true);
                    }
                    return Err(error);
                }
                Ok(response) if inner.policy.retries_status(response.status) => {
                    if attempt == max_attempts {
                        inner.breakers.record(&prepared.host, true);
                        return Ok(response);
                    }
                    inner.backoff(attempt).await;
                    attempt += 1;
                }
                Ok(response) => {
                    inner.breakers.record(&prepared.host, false);
                    return Ok(response);
                }
            }
        }
    }

    /// Send one attempt, outside the retry policy and the breaker, for a
    /// caller whose protocol decides what may be sent again (a resumable
    /// upload asks the server how much it holds first).
    #[cfg(feature = "google-drive")]
    pub(crate) async fn request_once(
        &self,
        method: Method,
        url: &str,
        options: RequestOptions,
    ) -> Result<HttpResponse, HttpClientError> {
        let mut prepared: Prepared = self.prepare(method, url, options)?;
        let mut response: reqwest::Response = self.inner.send(&mut prepared).await?;
        let content: Bytes = Inner::read(&mut response, prepared.timeout).await?;
        Ok(HttpResponse {
            status: response.status().as_u16(),
            headers: response.headers().clone(),
            content,
            url: prepared.url,
        })
    }

    /// `request(GET, ...)`.
    ///
    /// # Errors
    ///
    /// As [`request`](Self::request).
    pub async fn get(
        &self,
        url: &str,
        options: RequestOptions,
    ) -> Result<HttpResponse, HttpClientError> {
        self.request(Method::GET, url, options).await
    }

    /// `request(POST, ...)`.
    ///
    /// # Errors
    ///
    /// As [`request`](Self::request).
    pub async fn post(
        &self,
        url: &str,
        options: RequestOptions,
    ) -> Result<HttpResponse, HttpClientError> {
        self.request(Method::POST, url, options).await
    }

    /// `request(PUT, ...)`.
    ///
    /// # Errors
    ///
    /// As [`request`](Self::request).
    pub async fn put(
        &self,
        url: &str,
        options: RequestOptions,
    ) -> Result<HttpResponse, HttpClientError> {
        self.request(Method::PUT, url, options).await
    }

    /// `request(PATCH, ...)`.
    ///
    /// # Errors
    ///
    /// As [`request`](Self::request).
    pub async fn patch(
        &self,
        url: &str,
        options: RequestOptions,
    ) -> Result<HttpResponse, HttpClientError> {
        self.request(Method::PATCH, url, options).await
    }

    /// `request(DELETE, ...)`.
    ///
    /// # Errors
    ///
    /// As [`request`](Self::request).
    pub async fn delete(
        &self,
        url: &str,
        options: RequestOptions,
    ) -> Result<HttpResponse, HttpClientError> {
        self.request(Method::DELETE, url, options).await
    }

    /// Stream a response body line by line (NDJSON, a token stream).
    ///
    /// Retries and the breaker cover **opening** the stream: connect errors,
    /// read timeouts and retried statuses before the first line are retried
    /// with the backoff of [`request`](Self::request). Once a line was
    /// handed over the connection is committed, and a failure is returned
    /// instead of sending the request again. Lines split as Python's
    /// `str.splitlines` (empty lines included); the body is read as UTF-8.
    ///
    /// # Errors
    ///
    /// [`HttpClientError::Status`] when the final status is not `2xx`,
    /// with the body of a `4xx`/`5xx`; the rest as [`request`](Self::request).
    pub async fn stream(
        &self,
        method: Method,
        url: &str,
        options: RequestOptions,
    ) -> Result<LineStream, HttpClientError> {
        let prepared: Prepared = self.prepare(method, url, options)?;
        stream::Opened::open(Arc::clone(&self.inner), prepared)
            .await
            .map(LineStream::new)
    }

    /// Stream a response body as raw chunks (audio, a download), with the
    /// retry and error contract of [`stream`](Self::stream).
    ///
    /// # Errors
    ///
    /// As [`stream`](Self::stream).
    pub async fn stream_bytes(
        &self,
        method: Method,
        url: &str,
        options: RequestOptions,
    ) -> Result<ByteStream, HttpClientError> {
        let prepared: Prepared = self.prepare(method, url, options)?;
        stream::Opened::open(Arc::clone(&self.inner), prepared)
            .await
            .map(ByteStream::new)
    }
}
