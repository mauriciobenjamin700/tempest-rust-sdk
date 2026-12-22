//! The [`HttpClient`] zap-api expects: the port of
//! `tempest_fastapi_sdk.integrations.messaging.zap.http_client`.

use std::fmt;

use crate::http_client::{HttpClient, HttpClientConfigError, HttpClientOptions};
use crate::python::strip;
use crate::retry::RetryPolicy;

/// Authentication header of every protected zap-api route.
pub const ZAP_API_KEY_HEADER: &str = "x-api-key";

/// The keyword arguments of [`zap_http_client`].
#[derive(Clone)]
pub struct ZapHttpClientOptions {
    /// Per-request timeout in seconds, positive and finite. Default `10.0`.
    pub timeout: f64,
    /// Retry behaviour; `None` keeps the SDK default.
    pub retry_policy: Option<RetryPolicy>,
    /// Headers sent on every request next to the key. One named
    /// [`ZAP_API_KEY_HEADER`] replaces it.
    pub extra_headers: Vec<(String, String)>,
}

impl Default for ZapHttpClientOptions {
    fn default() -> Self {
        Self {
            timeout: 10.0,
            retry_policy: None,
            extra_headers: Vec::new(),
        }
    }
}

impl fmt::Debug for ZapHttpClientOptions {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let names: Vec<&str> = self
            .extra_headers
            .iter()
            .map(|(name, _)| name.as_str())
            .collect();
        formatter
            .debug_struct("ZapHttpClientOptions")
            .field("timeout", &self.timeout)
            .field("retry_policy", &self.retry_policy)
            .field("extra_headers", &names)
            .finish()
    }
}

/// Build the [`HttpClient`] of a gateway, with the key in `x-api-key`.
///
/// `base_url` is the gateway's root (`"http://127.0.0.1:3000"`) and `api_key`
/// the consumer's key; both are stripped.
///
/// # Errors
///
/// [`HttpClientConfigError`] when `base_url` or `api_key` is blank, the
/// timeout is not a positive finite number (the messages are Python's), or
/// the URL or a header is not valid.
pub fn zap_http_client(
    base_url: &str,
    api_key: &str,
    options: ZapHttpClientOptions,
) -> Result<HttpClient, HttpClientConfigError> {
    let base_url: &str = strip(base_url);
    if base_url.is_empty() {
        return Err(HttpClientConfigError(
            "base_url must be a non-empty URL".to_owned(),
        ));
    }
    let api_key: &str = strip(api_key);
    if api_key.is_empty() {
        return Err(HttpClientConfigError(
            "api_key must be a non-empty string".to_owned(),
        ));
    }
    if !options.timeout.is_finite() || options.timeout <= 0.0 {
        return Err(HttpClientConfigError(
            "timeout must be a positive finite number".to_owned(),
        ));
    }
    let mut default_headers: Vec<(String, String)> = options.extra_headers;
    if !default_headers
        .iter()
        .any(|(name, _)| name.eq_ignore_ascii_case(ZAP_API_KEY_HEADER))
    {
        default_headers.insert(0, (ZAP_API_KEY_HEADER.to_owned(), api_key.to_owned()));
    }
    HttpClient::new(HttpClientOptions {
        base_url: base_url.to_owned(),
        timeout: options.timeout,
        retry_policy: options.retry_policy.unwrap_or_default(),
        default_headers,
        ..HttpClientOptions::default()
    })
}
