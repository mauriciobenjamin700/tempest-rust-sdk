//! A minimal `RevenueCat` REST v1 client, for reconciliation.
//!
//! Port of `tempest_fastapi_sdk.integrations.subscriptions.revenuecat.client`.
//!
//! `RevenueCat` recommends calling `GET /v1/subscribers/{app_user_id}` after
//! receiving a webhook so the customer's state always arrives in one format.
//! Note that `RevenueCat` treats this endpoint as "Get or Create Customer": an
//! unseen `app_user_id` is created and answered with `201`, so reconcile only
//! ids that came from a webhook or from your own users table.

use std::fmt;

use super::schemas::RevenueCatCustomerInfo;
use crate::http_client::{
    HttpClient, HttpClientConfigError, HttpClientError, HttpClientOptions, HttpResponse,
    RequestOptions,
};
use crate::python::{quote, repr_str};
use crate::retry::RetryPolicy;

/// Base URL of the `RevenueCat` REST API v1.
pub const REVENUECAT_API_BASE_URL: &str = "https://api.revenuecat.com/v1";

/// Options for [`revenuecat_http_client`].
#[derive(Debug, Clone)]
pub struct RevenueCatHttpClientOptions {
    /// API root; override only for a proxy or a recorded fixture server.
    pub base_url: String,
    /// Per-request timeout in seconds. Default `10.0`.
    pub timeout: f64,
    /// Retry behaviour; `None` keeps the SDK default.
    pub retry_policy: Option<RetryPolicy>,
}

impl Default for RevenueCatHttpClientOptions {
    fn default() -> Self {
        Self {
            base_url: REVENUECAT_API_BASE_URL.to_owned(),
            timeout: 10.0,
            retry_policy: None,
        }
    }
}

/// Build the [`HttpClient`] configured as `RevenueCat` expects.
///
/// Sets `Authorization: Bearer <api_key>` and `Accept: application/json`.
///
/// # Errors
///
/// [`HttpClientConfigError`] when `options.base_url` is not a valid URL,
/// `api_key` produces an invalid HTTP header value, or the TLS backend fails
/// to initialize.
pub fn revenuecat_http_client(
    api_key: &str,
    options: RevenueCatHttpClientOptions,
) -> Result<HttpClient, HttpClientConfigError> {
    HttpClient::new(HttpClientOptions {
        base_url: options.base_url,
        timeout: options.timeout,
        retry_policy: options.retry_policy.unwrap_or_default(),
        default_headers: vec![
            ("Authorization".to_owned(), format!("Bearer {api_key}")),
            ("Accept".to_owned(), "application/json".to_owned()),
        ],
        ..HttpClientOptions::default()
    })
}

/// Errors returned by [`RevenueCatClient`].
#[derive(Debug)]
#[non_exhaustive]
pub enum RevenueCatClientError {
    /// `app_user_id` is empty, `"."` or `".."` (Python's `ValueError`).
    InvalidAppUserId(String),
    /// Transport, circuit breaker or egress error from [`HttpClient`].
    Http(HttpClientError),
    /// Non-2xx HTTP status answered by `RevenueCat` (Python's `HTTPStatusError`).
    Status(Box<HttpResponse>),
    /// The response body could not be parsed as [`RevenueCatCustomerInfo`].
    Decode(serde_json::Error),
}

impl fmt::Display for RevenueCatClientError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidAppUserId(message) => formatter.write_str(message),
            Self::Http(error) => error.fmt(formatter),
            Self::Status(response) => {
                write!(formatter, "HTTP {} from {}", response.status, response.url)
            }
            Self::Decode(error) => error.fmt(formatter),
        }
    }
}

impl std::error::Error for RevenueCatClientError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Http(error) => Some(error),
            Self::Decode(error) => Some(error),
            Self::InvalidAppUserId(_) | Self::Status(_) => None,
        }
    }
}

/// The `RevenueCat` REST v1 calls a subscription backend needs from the server.
#[derive(Debug, Clone)]
pub struct RevenueCatClient {
    http: HttpClient,
}

impl RevenueCatClient {
    /// Wrap an [`HttpClient`] already pointed at the `RevenueCat` API (from
    /// [`revenuecat_http_client`] or `HttpClient::new(settings.revenuecat_kwargs().into())`).
    #[must_use]
    pub const fn new(http: HttpClient) -> Self {
        Self { http }
    }

    /// Read a customer's current info (`GET /subscribers/{app_user_id}`).
    ///
    /// Does not send `X-Platform`, so calling it with a secret key does not
    /// overwrite the customer's `last_seen`. A `201` (customer just created)
    /// parses the same way as `200`. Every character outside the unreserved
    /// URI set (`A-Za-z0-9_.-~`) is percent-encoded.
    ///
    /// # Errors
    ///
    /// - [`RevenueCatClientError::InvalidAppUserId`] if `app_user_id` is empty,
    ///   `"."` or `".."`.
    /// - [`RevenueCatClientError::Http`] on transport, timeout or circuit
    ///   breaker failure.
    /// - [`RevenueCatClientError::Status`] on any non-2xx response (`401` for a
    ///   bad key, `400` for a malformed id).
    /// - [`RevenueCatClientError::Decode`] when the response JSON cannot be
    ///   parsed as [`RevenueCatCustomerInfo`].
    pub async fn get_subscriber(
        &self,
        app_user_id: &str,
    ) -> Result<RevenueCatCustomerInfo, RevenueCatClientError> {
        if matches!(app_user_id, "" | "." | "..") {
            return Err(RevenueCatClientError::InvalidAppUserId(format!(
                "invalid app_user_id: {}",
                repr_str(app_user_id)
            )));
        }
        let path: String = format!("/subscribers/{}", quote(app_user_id, b""));
        let response: HttpResponse = self
            .http
            .get(&path, RequestOptions::default())
            .await
            .map_err(RevenueCatClientError::Http)?;
        if !response.is_success() {
            return Err(RevenueCatClientError::Status(Box::new(response)));
        }
        response
            .json::<RevenueCatCustomerInfo>()
            .map_err(RevenueCatClientError::Decode)
    }
}
