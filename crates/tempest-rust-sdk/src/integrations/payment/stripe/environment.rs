//! Where Stripe lives, and which version of it the crate talks to.
//!
//! The Stripe API is versioned **per account**: an account upgraded in the
//! dashboard starts answering other shapes to code that never changed.
//! Sending [`STRIPE_VERSION_HEADER`] on every request pins the behaviour.

use std::fmt;

use crate::http_client::{HttpClient, HttpClientConfigError, HttpClientOptions};
use crate::retry::RetryPolicy;

/// The API host. Test mode is selected by the key (`sk_test_...`), not by
/// the URL.
pub const STRIPE_BASE_URL: &str = "https://api.stripe.com";

/// The API version this integration is written against.
pub const STRIPE_API_VERSION: &str = "2026-07-29.dahlia";

/// Header carrying the pinned API version.
pub const STRIPE_VERSION_HEADER: &str = "Stripe-Version";

/// Header Stripe reads to deduplicate a retried write.
pub const STRIPE_IDEMPOTENCY_HEADER: &str = "Idempotency-Key";

/// The keyword arguments of [`stripe_http_client`].
#[derive(Clone)]
pub struct StripeHttpClientOptions {
    /// API host. Override only for a proxy or a local server in a test.
    pub base_url: String,
    /// Value of [`STRIPE_VERSION_HEADER`].
    pub api_version: String,
    /// Seconds each read may take. `30.0`, above the crate's usual `10.0`:
    /// a card authorization takes longer, and a client-side timeout on a
    /// charge leaves the caller not knowing whether money moved.
    pub timeout: f64,
    /// Retry behaviour; `None` keeps the crate's default. Safe on writes
    /// because of the idempotency key
    /// [`StripeClient`](super::StripeClient) attaches.
    pub retry_policy: Option<RetryPolicy>,
    /// More default headers, such as `Stripe-Account` for a Connect
    /// platform. One with the name of a header set here replaces it.
    pub extra_headers: Vec<(String, String)>,
}

impl Default for StripeHttpClientOptions {
    fn default() -> Self {
        Self {
            base_url: STRIPE_BASE_URL.to_owned(),
            api_version: STRIPE_API_VERSION.to_owned(),
            timeout: 30.0,
            retry_policy: None,
            extra_headers: Vec::new(),
        }
    }
}

impl fmt::Debug for StripeHttpClientOptions {
    /// The names of the extra headers, never their values.
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let names: Vec<&str> = self
            .extra_headers
            .iter()
            .map(|(name, _)| name.as_str())
            .collect();
        formatter
            .debug_struct("StripeHttpClientOptions")
            .field("base_url", &self.base_url)
            .field("api_version", &self.api_version)
            .field("timeout", &self.timeout)
            .field("retry_policy", &self.retry_policy)
            .field("extra_headers", &names)
            .finish()
    }
}

/// Build an [`HttpClient`] configured for Stripe: the secret key as a bearer
/// token, the pinned version and `Accept: application/json`.
///
/// # Errors
///
/// [`HttpClientConfigError`] when the base URL does not parse, the key or an
/// extra header is not a valid header value, or the TLS backend fails to
/// start. The message never carries the key.
pub fn stripe_http_client(
    api_key: &str,
    options: StripeHttpClientOptions,
) -> Result<HttpClient, HttpClientConfigError> {
    let mut default_headers: Vec<(String, String)> = vec![
        ("Authorization".to_owned(), format!("Bearer {api_key}")),
        (STRIPE_VERSION_HEADER.to_owned(), options.api_version),
        ("Accept".to_owned(), "application/json".to_owned()),
    ];
    for (name, value) in options.extra_headers {
        default_headers.retain(|(existing, _)| !existing.eq_ignore_ascii_case(&name));
        default_headers.push((name, value));
    }
    HttpClient::new(HttpClientOptions {
        base_url: options.base_url,
        timeout: options.timeout,
        retry_policy: options.retry_policy.unwrap_or_default(),
        default_headers,
        ..HttpClientOptions::default()
    })
}
