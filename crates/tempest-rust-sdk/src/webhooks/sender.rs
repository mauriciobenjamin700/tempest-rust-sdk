//! The outbound side: Python's `WebhookSender`.

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use axum::body::Bytes;
use axum::http::{HeaderMap, HeaderName, HeaderValue};
use reqwest::Url;
use serde_json::Value;
use tokio::task::JoinSet;

use super::WebhookSignatureVerifier;
use crate::core::{Clock, unix_clock};
use crate::http_client::{
    EgressGuard, EgressGuardOptions, HttpClientConfigError, HttpClientError, Resolver,
    system_resolver,
};
use crate::python::dumps_compact;
use crate::retry::{Sleep, seconds, tokio_sleep};

/// The constructor arguments of `WebhookSender`, with their defaults,
/// plus the egress policy, the wall clock and the sleep.
#[derive(Clone)]
pub struct WebhookSenderOptions {
    /// Signs each body with its `expected` HMAC (and prefix), in its
    /// header, so the receiver verifies with the same configuration.
    /// `None` sends unsigned.
    pub signer: Option<WebhookSignatureVerifier>,
    /// Total POST attempts; `0` is treated as `1`, as in Python.
    pub max_attempts: u32,
    /// Base of the backoff, `backoff_base * 2 ** (attempt - 1)` seconds.
    pub backoff_base: f64,
    /// Seconds a connect, and each read, may take.
    pub timeout: f64,
    /// Header carrying the event type.
    pub event_header: String,
    /// Header carrying the unique delivery id.
    pub id_header: String,
    /// Header carrying the unix timestamp of the delivery.
    pub timestamp_header: String,
    /// Deliver to private, loopback and link-local addresses too. Off by
    /// default: a subscriber URL is chosen by someone else, and Python's
    /// sender, which posts anywhere, lets a subscriber point it at the
    /// cloud metadata endpoint or an internal service.
    pub allow_private_networks: bool,
    /// Lookup the egress check uses.
    pub resolver: Resolver,
    /// The wall clock of the timestamp header.
    pub clock: Clock,
    /// What the retry loop awaits between attempts.
    pub sleep: Sleep,
}

impl Default for WebhookSenderOptions {
    fn default() -> Self {
        Self {
            signer: None,
            max_attempts: 3,
            backoff_base: 0.5,
            timeout: 10.0,
            event_header: "X-Webhook-Event".to_owned(),
            id_header: "X-Webhook-Id".to_owned(),
            timestamp_header: "X-Webhook-Timestamp".to_owned(),
            allow_private_networks: false,
            resolver: system_resolver(),
            clock: unix_clock(),
            sleep: tokio_sleep(),
        }
    }
}

impl fmt::Debug for WebhookSenderOptions {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("WebhookSenderOptions")
            .field("signer", &self.signer)
            .field("max_attempts", &self.max_attempts)
            .field("backoff_base", &self.backoff_base)
            .field("timeout", &self.timeout)
            .field("event_header", &self.event_header)
            .field("id_header", &self.id_header)
            .field("timestamp_header", &self.timestamp_header)
            .field("allow_private_networks", &self.allow_private_networks)
            .finish_non_exhaustive()
    }
}

/// The per-call keyword arguments of `WebhookSender.send`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WebhookSendOptions {
    /// Extra headers. One with the name of a header the sender writes
    /// (content type, event, id, timestamp, signature), in any case, is
    /// dropped. A name or value that is not valid HTTP fails the delivery
    /// before any attempt (`attempts == 0`, `error` starting with
    /// `InvalidHeader:`).
    pub headers: Vec<(String, String)>,
}

/// The outcome of one delivery: Python's `WebhookDelivery`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WebhookDelivery {
    /// The destination URL.
    pub url: String,
    /// The event type sent.
    pub event: String,
    /// Whether a `2xx` came back.
    pub delivered: bool,
    /// The last status, or `None` when no attempt got a response.
    pub status_code: Option<u16>,
    /// How many POSTs were made.
    pub attempts: u32,
    /// The unique id sent in the id header (`uuid4().hex`).
    pub delivery_id: String,
    /// What went wrong last (`"HTTP 503"`, a transport error), when not
    /// delivered.
    pub error: Option<String>,
}

struct Inner {
    client: reqwest::Client,
    guard: Option<EgressGuard>,
    options: WebhookSenderOptions,
}

/// Signs and delivers outbound webhooks with bounded retries: Python's
/// `WebhookSender`.
///
/// Connection errors, timeouts, `5xx` and `429` are retried with
/// exponential backoff (`Retry-After` is not read, as in Python); another
/// `4xx` or a `3xx` ends the delivery at once, and redirects are never
/// followed. Unlike Python, the sender owns its `reqwest` client: that is
/// where the egress guard lives, as the DNS resolver, so every connection
/// goes to an address the guard just validated.
///
/// ```no_run
/// use serde_json::json;
/// use tempest_rust_sdk::webhooks::{
///     WebhookSendOptions, WebhookSender, WebhookSenderOptions, WebhookSignatureVerifier,
///     WebhookSignatureVerifierOptions,
/// };
///
/// # async fn run() -> Result<(), Box<dyn std::error::Error>> {
/// let signer = WebhookSignatureVerifier::new("whsec", WebhookSignatureVerifierOptions::default())?;
/// let sender = WebhookSender::new(WebhookSenderOptions {
///     signer: Some(signer),
///     ..WebhookSenderOptions::default()
/// })?;
/// let delivery = sender
///     .send(
///         "https://subscriber.example.com/hooks",
///         "order.paid",
///         &json!({"id": "8c5e", "total": 4200}),
///         WebhookSendOptions::default(),
///     )
///     .await;
/// if !delivery.delivered {
///     eprintln!("enqueue for later: {:?}", delivery.error);
/// }
/// # Ok(())
/// # }
/// ```
#[derive(Clone)]
pub struct WebhookSender {
    inner: Arc<Inner>,
}

impl fmt::Debug for WebhookSender {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("WebhookSender")
            .field("options", &self.inner.options)
            .finish_non_exhaustive()
    }
}

impl WebhookSender {
    /// A sender configured by `options`.
    ///
    /// # Errors
    ///
    /// [`HttpClientConfigError`] when the TLS backend fails to start.
    pub fn new(options: WebhookSenderOptions) -> Result<Self, HttpClientConfigError> {
        let mut builder: reqwest::ClientBuilder = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(seconds(options.timeout));
        let guard: Option<EgressGuard> = (!options.allow_private_networks).then(|| {
            EgressGuard::new(EgressGuardOptions {
                allow_private_networks: false,
                resolver: Arc::clone(&options.resolver),
            })
        });
        if let Some(guard) = &guard {
            builder = builder.dns_resolver(Arc::new(guard.clone())).no_proxy();
        }
        let client: reqwest::Client = builder
            .build()
            .map_err(|error| HttpClientConfigError(error.to_string()))?;
        Ok(Self {
            inner: Arc::new(Inner {
                client,
                guard,
                options,
            }),
        })
    }

    /// The headers of every attempt, the extras first, or the first name or
    /// value that is not valid HTTP.
    fn headers(
        &self,
        event: &str,
        body: &[u8],
        delivery_id: &str,
        extra: &[(String, String)],
    ) -> Result<HeaderMap, String> {
        let options: &WebhookSenderOptions = &self.inner.options;
        #[expect(
            clippy::cast_possible_truncation,
            reason = "Python's int(time.time()): seconds fit an i64 for 292 billion years"
        )]
        let timestamp: i64 = (options.clock)().trunc() as i64;
        let mut own: Vec<(String, String)> = vec![
            ("content-type".to_owned(), "application/json".to_owned()),
            (options.event_header.clone(), event.to_owned()),
            (options.id_header.clone(), delivery_id.to_owned()),
            (options.timestamp_header.clone(), timestamp.to_string()),
        ];
        if let Some(signer) = &options.signer {
            own.push((
                signer.header_name().to_owned(),
                format!("{}{}", signer.prefix(), signer.expected(body)),
            ));
        }
        let mut headers: HeaderMap = HeaderMap::new();
        let pairs = extra
            .iter()
            .filter(|(name, _)| !own.iter().any(|(mine, _)| mine.eq_ignore_ascii_case(name)))
            .chain(own.iter());
        for (name, value) in pairs {
            let header: HeaderName = HeaderName::from_bytes(name.as_bytes())
                .map_err(|_| format!("InvalidHeader: invalid header name {name:?}"))?;
            let value: HeaderValue = HeaderValue::from_str(value)
                .map_err(|_| format!("InvalidHeader: invalid value for header {name:?}"))?;
            headers.append(header, value);
        }
        Ok(headers)
    }

    /// One POST: the status, or why there is none.
    async fn post(
        &self,
        url: &Url,
        headers: &HeaderMap,
        body: &Bytes,
    ) -> Result<u16, HttpClientError> {
        let timeout: Duration = seconds(self.inner.options.timeout);
        let request = self
            .inner
            .client
            .post(url.clone())
            .headers(headers.clone())
            .body(body.clone())
            .send();
        let mut response: reqwest::Response = match tokio::time::timeout(timeout, request).await {
            Err(_) => return Err(HttpClientError::ReadTimeout),
            Ok(Err(error)) => return Err(HttpClientError::from_reqwest(error)),
            Ok(Ok(response)) => response,
        };
        loop {
            match tokio::time::timeout(timeout, response.chunk()).await {
                Err(_) => return Err(HttpClientError::ReadTimeout),
                Ok(Err(error)) => return Err(HttpClientError::from_reqwest(error)),
                Ok(Ok(None)) => return Ok(response.status().as_u16()),
                Ok(Ok(Some(_))) => {}
            }
        }
    }

    /// Deliver one signed event, retrying transient failures.
    ///
    /// The body is Python's `json.dumps(payload, separators=(",", ":"))`
    /// (non-ASCII escaped), so the signature matches the Python sender's
    /// byte for byte.
    pub async fn send(
        &self,
        url: &str,
        event: &str,
        payload: &Value,
        options: WebhookSendOptions,
    ) -> WebhookDelivery {
        let sender: &WebhookSenderOptions = &self.inner.options;
        let delivery_id: String = uuid::Uuid::new_v4().simple().to_string();
        let mut delivery: WebhookDelivery = WebhookDelivery {
            url: url.to_owned(),
            event: event.to_owned(),
            delivered: false,
            status_code: None,
            attempts: 0,
            delivery_id: delivery_id.clone(),
            error: None,
        };
        let target: Url = match Url::parse(url) {
            Ok(target) => target,
            Err(error) => {
                delivery.error = Some(format!("InvalidURL: {error}"));
                return delivery;
            }
        };
        if let Some(guard) = &self.inner.guard
            && let Err(blocked) = guard.check_literal(&target)
        {
            delivery.error = Some(blocked.to_string());
            return delivery;
        }
        let body: Bytes = Bytes::from(dumps_compact(payload, true));
        let headers: HeaderMap = match self.headers(event, &body, &delivery_id, &options.headers) {
            Ok(headers) => headers,
            Err(error) => {
                delivery.error = Some(error);
                return delivery;
            }
        };
        let max_attempts: u32 = sender.max_attempts.max(1);
        for attempt in 1..=max_attempts {
            delivery.attempts = attempt;
            match self.post(&target, &headers, &body).await {
                Ok(status) if (200..300).contains(&status) => {
                    delivery.delivered = true;
                    delivery.status_code = Some(status);
                    delivery.error = None;
                    return delivery;
                }
                Ok(status) => {
                    delivery.status_code = Some(status);
                    delivery.error = Some(format!("HTTP {status}"));
                    if !(status >= 500 || status == 429) {
                        break;
                    }
                }
                Err(HttpClientError::BlockedDestination(blocked)) => {
                    delivery.status_code = None;
                    delivery.error = Some(blocked.to_string());
                    break;
                }
                Err(error) => {
                    delivery.status_code = None;
                    delivery.error = Some(transport_error(&error));
                }
            }
            if attempt < max_attempts {
                let exponent: i32 = i32::try_from(attempt - 1).unwrap_or(i32::MAX);
                (sender.sleep)(seconds(sender.backoff_base * 2f64.powi(exponent))).await;
            }
        }
        delivery
    }

    /// Deliver the same event to many URLs at once, one result per input,
    /// in order.
    ///
    /// # Panics
    ///
    /// When one delivery panicked: its panic is resumed here.
    pub async fn send_many(
        &self,
        deliveries: Vec<(String, Value)>,
        event: &str,
    ) -> Vec<WebhookDelivery> {
        let mut tasks: JoinSet<(usize, WebhookDelivery)> = JoinSet::new();
        for (index, (url, payload)) in deliveries.into_iter().enumerate() {
            let sender: Self = self.clone();
            let event: String = event.to_owned();
            tasks.spawn(async move {
                let delivery: WebhookDelivery = sender
                    .send(&url, &event, &payload, WebhookSendOptions::default())
                    .await;
                (index, delivery)
            });
        }
        let mut results: Vec<(usize, WebhookDelivery)> = Vec::new();
        while let Some(joined) = tasks.join_next().await {
            match joined {
                Ok(result) => results.push(result),
                Err(error) => std::panic::resume_unwind(error.into_panic()),
            }
        }
        results.sort_by_key(|(index, _)| *index);
        results.into_iter().map(|(_, delivery)| delivery).collect()
    }
}

/// `f"{type(exc).__name__}: {exc}"` of the `httpx` error the failure stands
/// for.
fn transport_error(error: &HttpClientError) -> String {
    let name: &str = match error {
        HttpClientError::Connect(_) => "ConnectError",
        HttpClientError::ReadTimeout => "ReadTimeout",
        _ => "TransportError",
    };
    format!("{name}: {error}")
}
