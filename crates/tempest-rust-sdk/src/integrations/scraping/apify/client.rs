//! The Apify REST API v2 client: the port of
//! `tempest_fastapi_sdk.integrations.scraping.apify.client`.

use std::fmt;
use std::future::Future;
use std::pin::Pin;

use serde_json::{Map, Value};

use crate::exceptions::{ApifyRequestException, AppError};
use crate::http_client::{
    HttpClient, HttpClientConfigError, HttpClientError, HttpClientOptions, HttpResponse,
    RequestBody, RequestOptions,
};
use crate::python::{repr_str, strip};
use crate::retry::RetryPolicy;

/// Base URL of the Apify REST API v2.
pub const APIFY_BASE_URL: &str = "https://api.apify.com/v2";

/// Characters of an upstream error kept in the exception.
const MAX_ERROR_DETAIL_LENGTH: usize = 300;

/// One item of an actor's dataset.
pub type ApifyItem = Map<String, Value>;

/// Boxed future returned by [`ApifyClientProtocol::run_actor_sync_items`].
pub type ApifyFuture<'a> =
    Pin<Box<dyn Future<Output = Result<Vec<ApifyItem>, ApifyError>> + Send + 'a>>;

/// Why an Apify call failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ApifyError {
    /// A refused argument: Python's `ValueError`, with its message. Nothing
    /// was sent. A `500` if it reaches a response.
    Invalid(String),
    /// The run failed: Python's `ApifyRequestException`, a `502`.
    Request(ApifyRequestException),
}

impl fmt::Display for ApifyError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid(message) => formatter.write_str(message),
            Self::Request(error) => error.fmt(formatter),
        }
    }
}

impl std::error::Error for ApifyError {}

impl From<ApifyRequestException> for ApifyError {
    fn from(error: ApifyRequestException) -> Self {
        Self::Request(error)
    }
}

impl From<ApifyError> for AppError {
    /// The exception as it is; a refused argument as a logged `500`, as an
    /// unhandled Python exception.
    fn from(error: ApifyError) -> Self {
        match error {
            ApifyError::Request(error) => error.into(),
            ApifyError::Invalid(message) => {
                tracing::error!(error = %message, "Apify call refused");
                Self::default()
            }
        }
    }
}

impl axum::response::IntoResponse for ApifyError {
    fn into_response(self) -> axum::response::Response {
        AppError::from(self).into_response()
    }
}

/// Whether `part` matches `[A-Za-z0-9][A-Za-z0-9._-]*`.
fn is_actor_segment(part: &str) -> bool {
    part.starts_with(|first: char| first.is_ascii_alphanumeric())
        && part
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte))
}

/// Check an actor id and write it as one URL path segment.
///
/// Takes an opaque id (`"aYG0l9s7dbB7j3gbS"`) or an `owner~actor` /
/// `owner/actor` pair; the `/` becomes `~`.
///
/// # Errors
///
/// [`ApifyError::Invalid`] when the id is empty or has whitespace, `..`, a
/// second separator, or a character outside letters, digits and `._-`.
///
/// ```
/// use tempest_rust_sdk::integrations::scraping::apify::normalize_actor_id;
///
/// assert_eq!(normalize_actor_id("apify/instagram-scraper").unwrap(), "apify~instagram-scraper");
/// assert!(normalize_actor_id("../users/me").is_err());
/// ```
pub fn normalize_actor_id(actor_id: &str) -> Result<String, ApifyError> {
    let separator: char = if actor_id.contains('/') { '/' } else { '~' };
    let parts: Vec<&str> = actor_id.split(separator).collect();
    if parts.len() > 2 || actor_id.contains("..") || !parts.iter().copied().all(is_actor_segment) {
        return Err(ApifyError::Invalid(format!(
            "invalid Apify actor_id: {}",
            repr_str(actor_id)
        )));
    }
    Ok(parts.join("~"))
}

/// The keyword arguments of Python's `apify_http_client(...)`, other than
/// the token.
#[derive(Debug, Clone)]
pub struct ApifyHttpClientOptions {
    /// API root; override only for a proxy or a local server.
    pub base_url: String,
    /// Seconds per request, above zero. A synchronous run answers only when
    /// the actor ends, hence the two minutes.
    pub timeout: f64,
    /// `None` retries as [`RetryPolicy::default`] but never after a read
    /// timeout: the actor may still be running, and each retry would start,
    /// and bill, another run.
    pub retry_policy: Option<RetryPolicy>,
}

impl Default for ApifyHttpClientOptions {
    fn default() -> Self {
        Self {
            base_url: APIFY_BASE_URL.to_owned(),
            timeout: 120.0,
            retry_policy: None,
        }
    }
}

#[cfg(feature = "settings")]
impl From<&crate::settings::ApifyHttpKwargs> for ApifyHttpClientOptions {
    /// The URL and the timeout; the token goes on its own to
    /// [`apify_http_client`].
    fn from(kwargs: &crate::settings::ApifyHttpKwargs) -> Self {
        Self {
            base_url: kwargs.base_url.clone(),
            timeout: kwargs.timeout,
            retry_policy: None,
        }
    }
}

/// Build the [`HttpClient`] of [`ApifyClient`], authenticated by
/// `Authorization: Bearer <api_token>`.
///
/// # Errors
///
/// [`HttpClientConfigError`], with Python's message, when the token or the
/// URL is blank or the timeout is not above zero; also when the URL does not
/// parse or the token cannot be a header value.
pub fn apify_http_client(
    api_token: &str,
    options: ApifyHttpClientOptions,
) -> Result<HttpClient, HttpClientConfigError> {
    let refuse = |message: &str| Err(HttpClientConfigError(message.to_owned()));
    let api_token: &str = strip(api_token);
    if api_token.is_empty() {
        return refuse("api_token must be a non-empty string");
    }
    let base_url: &str = strip(&options.base_url).trim_end_matches('/');
    if base_url.is_empty() {
        return refuse("base_url must be a non-empty URL");
    }
    if options.timeout <= 0.0 {
        return refuse("timeout must be positive");
    }
    HttpClient::new(HttpClientOptions {
        base_url: base_url.to_owned(),
        timeout: options.timeout,
        retry_policy: options.retry_policy.unwrap_or_else(|| RetryPolicy {
            retry_on_read_timeout: false,
            ..RetryPolicy::default()
        }),
        default_headers: vec![
            ("Authorization".to_owned(), format!("Bearer {api_token}")),
            ("Accept".to_owned(), "application/json".to_owned()),
        ],
        ..HttpClientOptions::default()
    })
}

/// The first [`MAX_ERROR_DETAIL_LENGTH`] characters.
fn shortened(text: &str) -> String {
    text.chars().take(MAX_ERROR_DETAIL_LENGTH).collect()
}

/// A JSON string that is not blank, stripped.
fn filled(value: Option<&Value>) -> Option<&str> {
    value
        .and_then(Value::as_str)
        .map(strip)
        .filter(|text| !text.is_empty())
}

/// The `error` of Apify's envelope (`type: message`), or the body's text,
/// cut short. `None` for an empty body.
fn error_detail(response: &HttpResponse) -> Option<String> {
    let payload: Value = response.json().unwrap_or_default();
    let error: Option<&Value> = payload.get("error");
    let from_envelope: Option<String> = match error {
        Some(Value::Object(error)) => {
            let pieces: Vec<&str> = [error.get("type"), error.get("message")]
                .into_iter()
                .filter_map(filled)
                .collect();
            (!pieces.is_empty()).then(|| pieces.join(": "))
        }
        other => filled(other).map(str::to_owned),
    };
    from_envelope
        .or_else(|| {
            let text: String = response.text();
            let text: &str = strip(&text);
            (!text.is_empty()).then(|| text.to_owned())
        })
        .map(|detail| shortened(&detail))
}

/// The name of the `httpx` exception a transport failure stands for.
fn error_name(error: &HttpClientError) -> &'static str {
    match error {
        HttpClientError::CircuitOpen(_) => "CircuitOpenError",
        HttpClientError::Connect(error) if error.is_timeout() => "ConnectTimeout",
        HttpClientError::Connect(_) => "ConnectError",
        HttpClientError::ReadTimeout => "ReadTimeout",
        HttpClientError::Transport(_) => "RemoteProtocolError",
        HttpClientError::Status(_) => "HTTPStatusError",
        HttpClientError::InvalidUrl(_) => "UnsupportedProtocol",
        HttpClientError::InvalidHeader(_) => "LocalProtocolError",
        HttpClientError::BlockedDestination(_) => "BlockedDestinationError",
    }
}

/// What runs an actor: Python's `ApifyClientProtocol`. [`ApifyClient`] in
/// production, a double in tests.
pub trait ApifyClientProtocol: Send + Sync {
    /// Run `actor_id` with `run_input` and answer its dataset items.
    /// `timeout`, in seconds, overrides the client's for this call.
    fn run_actor_sync_items<'a>(
        &'a self,
        actor_id: &'a str,
        run_input: &'a Map<String, Value>,
        timeout: Option<f64>,
    ) -> ApifyFuture<'a>;
}

/// Runs Apify actors synchronously: Python's `ApifyClient`.
///
/// ```no_run
/// use serde_json::{Map, Value, json};
/// use tempest_rust_sdk::integrations::scraping::apify::{
///     ApifyClient, ApifyHttpClientOptions, apify_http_client,
/// };
///
/// # async fn run() -> Result<(), Box<dyn std::error::Error>> {
/// let http = apify_http_client("apify_api_secret", ApifyHttpClientOptions::default())?;
/// let input: Map<String, Value> = Map::from_iter([("usernames".to_owned(), json!(["instagram"]))]);
/// let items = ApifyClient::new(http)
///     .run_actor_sync_items("apify/instagram-profile-scraper", &input, None)
///     .await?;
/// # Ok(())
/// # }
/// ```
#[derive(Debug, Clone)]
pub struct ApifyClient {
    http: HttpClient,
}

impl ApifyClient {
    /// Wrap a client built by [`apify_http_client`].
    #[must_use]
    pub const fn new(http: HttpClient) -> Self {
        Self { http }
    }

    /// `POST /acts/{actor_id}/run-sync-get-dataset-items` with `run_input`
    /// as the JSON body. `timeout`, in seconds, overrides the client's for
    /// this call.
    ///
    /// # Errors
    ///
    /// [`ApifyError::Invalid`] when the actor id is malformed or the timeout
    /// is not above zero, before anything is sent; [`ApifyError::Request`]
    /// when the request fails, the status is not `2xx`, or the body is not a
    /// JSON list of objects.
    pub async fn run_actor_sync_items(
        &self,
        actor_id: &str,
        run_input: &Map<String, Value>,
        timeout: Option<f64>,
    ) -> Result<Vec<ApifyItem>, ApifyError> {
        let actor_id: String = normalize_actor_id(actor_id)?;
        if timeout.is_some_and(|seconds| seconds <= 0.0) {
            return Err(ApifyError::Invalid("timeout must be positive".to_owned()));
        }
        let actor: String = repr_str(&actor_id);
        let failed =
            |status: Option<u16>, detail: Option<String>, message: String| ApifyRequestException {
                upstream_status: status,
                actor_id: Some(actor_id.clone()),
                upstream_detail: detail,
                message: Some(message),
            };
        let response: HttpResponse = self
            .http
            .post(
                &format!("/acts/{actor_id}/run-sync-get-dataset-items"),
                RequestOptions {
                    body: Some(RequestBody::Json(Value::Object(run_input.clone()))),
                    timeout,
                    ..RequestOptions::default()
                },
            )
            .await
            .map_err(|error| {
                let name: &str = error_name(&error);
                failed(
                    None,
                    Some(name.to_owned()),
                    format!("Apify request failed for actor {actor}: {name}"),
                )
            })?;
        let status: u16 = response.status;
        if !response.is_success() {
            let detail: Option<String> = error_detail(&response);
            let suffix: String = detail
                .as_ref()
                .map_or_else(String::new, |detail| format!(": {detail}"));
            return Err(failed(
                Some(status),
                detail,
                format!("Apify actor {actor} failed with HTTP {status}{suffix}"),
            )
            .into());
        }
        let payload: Value = response.json().map_err(|_| {
            failed(
                Some(status),
                Some("invalid_json".to_owned()),
                format!("Apify actor {actor} returned invalid JSON"),
            )
        })?;
        let items: Option<Vec<ApifyItem>> = match payload {
            Value::Array(entries) => entries
                .into_iter()
                .map(|entry| match entry {
                    Value::Object(item) => Some(item),
                    _ => None,
                })
                .collect(),
            _ => None,
        };
        items.ok_or_else(|| {
            failed(
                Some(status),
                Some("invalid_items_payload".to_owned()),
                format!("Apify actor {actor} returned a non-list or non-object dataset payload"),
            )
            .into()
        })
    }
}

impl ApifyClientProtocol for ApifyClient {
    fn run_actor_sync_items<'a>(
        &'a self,
        actor_id: &'a str,
        run_input: &'a Map<String, Value>,
        timeout: Option<f64>,
    ) -> ApifyFuture<'a> {
        Box::pin(self.run_actor_sync_items(actor_id, run_input, timeout))
    }
}
