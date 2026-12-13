//! VAPID-signed Web Push delivery: the port of
//! `tempest_fastapi_sdk.webpush.dispatcher` together with the part of
//! `pywebpush` it calls (`webpush()`: the VAPID header, the `aes128gcm`
//! body, the `TTL` header and the status rule).
//!
//! The endpoint was chosen by a browser subscriber, so a dispatch is
//! untrusted egress: the host must resolve to public addresses only,
//! redirects are never followed, and every request has a timeout.

use std::fmt;
use std::net::IpAddr;
use std::sync::{Arc, Mutex, PoisonError};

use indexmap::IndexMap;
use p256::SecretKey;
use serde_json::{Map, Value};
use tokio::sync::Semaphore;
use tokio::task::JoinSet;

use super::schemas::{WebPushPayloadSchema, WebPushSubscriptionSchema, urlsplit};
use super::session::{ReqwestWebPushSession, WebPushRequest, WebPushSession, WebPushSessionError};
use super::{ece, vapid};
use crate::core::{Clock, monotonic_clock};
use crate::http_client::{Resolver, is_public_ip, system_resolver};
use crate::settings::check_vapid_subject;

/// Seconds a dispatch waits to connect and, separately, for each read.
pub const DEFAULT_WEBPUSH_TIMEOUT: f64 = 10.0;

/// Consecutive DNS-decided refusals after which `send_many` prunes.
pub const DEFAULT_PRUNE_AFTER_DNS_REFUSALS: u32 = 3;

/// Least time between the first and the pruning DNS refusal of an endpoint.
pub const DEFAULT_DNS_REFUSAL_WINDOW_SECONDS: f64 = 3600.0;

/// Most endpoints whose DNS refusals one dispatcher counts at once.
pub const MAX_TRACKED_DNS_REFUSALS: usize = 10_000;

/// Hosts (and their subdomains) of the browsers' push services: Chrome
/// (`fcm.googleapis.com`, `android.googleapis.com` for old GCM
/// subscriptions), Firefox, Safari and Edge (`*.notify.windows.com`). A DNS
/// refusal of one of these is a resolver problem of the deployment, never a
/// subscription that went away, so it is never pruned.
pub const KNOWN_PUSH_SERVICE_HOSTS: [&str; 5] = [
    "fcm.googleapis.com",
    "android.googleapis.com",
    "push.services.mozilla.com",
    "web.push.apple.com",
    WNS_HOST_SUFFIX,
];

/// Host suffix of WNS, Microsoft's push service (Edge).
const WNS_HOST_SUFFIX: &str = "notify.windows.com";

/// Seconds a VAPID JWT stays valid: `pywebpush`'s twelve hours.
const VAPID_LIFETIME_SECONDS: i64 = 12 * 60 * 60;

/// Statuses up to this one are a delivery (`pywebpush`'s `> 202` rule).
const LAST_SUCCESS_STATUS: u16 = 202;

/// What kind of failure a [`WebPushError`] is: Python's exception class.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WebPushErrorKind {
    /// `WebPushError` itself: any delivery failure that keeps the
    /// subscription.
    Delivery,
    /// `WebPushGoneError`: the push service reported the subscription dead
    /// (`404`/`410`, `400` from WNS). Delete it.
    Gone,
    /// `WebPushEndpointRefusedError`: the egress policy refused the
    /// endpoint and nothing was sent.
    EndpointRefused {
        /// The URL alone decided (the scheme, an IP-literal host), so no
        /// later attempt can succeed. `false` when a DNS answer decided,
        /// which can change.
        permanent: bool,
    },
}

/// A push delivery that failed: Python's `WebPushError` hierarchy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WebPushError {
    /// Which failure.
    pub kind: WebPushErrorKind,
    /// The message, with the endpoint masked.
    pub message: String,
    /// The push service's status, when it answered.
    pub status_code: Option<u16>,
    /// The subscription endpoint, when known.
    pub endpoint: Option<String>,
}

impl fmt::Display for WebPushError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for WebPushError {}

impl WebPushError {
    fn new(
        kind: WebPushErrorKind,
        message: String,
        status_code: Option<u16>,
        endpoint: &str,
    ) -> Self {
        Self {
            kind,
            message,
            status_code,
            endpoint: Some(endpoint.to_owned()),
        }
    }

    /// Whether this is a `WebPushGoneError`.
    #[must_use]
    pub const fn is_gone(&self) -> bool {
        matches!(self.kind, WebPushErrorKind::Gone)
    }

    /// Whether this is a refusal the URL alone decided.
    #[must_use]
    pub const fn is_permanent_refusal(&self) -> bool {
        matches!(
            self.kind,
            WebPushErrorKind::EndpointRefused { permanent: true }
        )
    }
}

/// The dispatcher's own configuration cannot sign: Python's
/// `WebPushConfigurationError`.
///
/// Python checks the `sub` claim on construction and finds a bad key, an
/// `exp` claim that is not a number, or a claim changed afterwards only on
/// the first push. Here the claims are fixed at construction, so every one
/// of those faults is refused there.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WebPushConfigurationError(pub String);

impl fmt::Display for WebPushConfigurationError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for WebPushConfigurationError {}

/// Fills a buffer with random bytes: the ephemeral key and the salt of
/// each encryption. Injectable so a test pins them, as the Python fixture
/// pins `ec.generate_private_key` and `os.urandom`.
pub type Entropy = Arc<dyn Fn(&mut [u8]) + Send + Sync>;

/// The operating system's random source.
///
/// # Panics
///
/// The returned function panics when the operating system has no random
/// source to read, as Python's `os.urandom` raises.
#[must_use]
pub fn system_entropy() -> Entropy {
    Arc::new(|buffer: &mut [u8]| getrandom::fill(buffer).expect("the OS random source works"))
}

/// The constructor arguments of [`WebPushDispatcher`] after the key and the
/// subject, with Python's defaults, plus the clocks, the random source and
/// the HTTP session.
#[derive(Clone)]
pub struct WebPushDispatcherOptions {
    /// Default `TTL`: how long the push service keeps a message for an
    /// offline device.
    pub ttl_seconds: i64,
    /// More JWT claims, merged over `sub` (an `aud` or `exp` here is kept
    /// as given, as `pywebpush` does).
    pub extra_vapid_claims: IndexMap<String, String>,
    /// Connect and read timeout of every dispatch, in seconds.
    pub timeout: f64,
    /// Skip the public-address check, for a self-hosted push service on the
    /// internal network. Redirects stay off and the timeout applies.
    pub allow_private_networks: bool,
    /// Hostname lookup of the public-address check.
    pub resolver: Resolver,
    /// Consecutive `send_many` refusals decided by a DNS answer that turn
    /// an endpoint into one to prune; they must also span
    /// `dns_refusal_window_seconds`. `None` never prunes on DNS refusals.
    pub prune_after_dns_refusals: Option<u32>,
    /// Least time between the first counted refusal and the pruning one.
    pub dns_refusal_window_seconds: f64,
    /// Monotonic clock of the refusal window: Python's `clock`.
    pub clock: Clock,
    /// Wall clock of the JWT `exp`, in unix seconds: `time.time()`.
    pub wall_clock: Clock,
    /// Random source of the ephemeral key and the salt.
    pub entropy: Entropy,
    /// Where the encrypted request is posted. `None` builds a
    /// [`ReqwestWebPushSession`] from `timeout`, `allow_private_networks`
    /// and `resolver`.
    pub session: Option<Arc<dyn WebPushSession>>,
}

impl Default for WebPushDispatcherOptions {
    fn default() -> Self {
        Self {
            ttl_seconds: 60,
            extra_vapid_claims: IndexMap::new(),
            timeout: DEFAULT_WEBPUSH_TIMEOUT,
            allow_private_networks: false,
            resolver: system_resolver(),
            prune_after_dns_refusals: Some(DEFAULT_PRUNE_AFTER_DNS_REFUSALS),
            dns_refusal_window_seconds: DEFAULT_DNS_REFUSAL_WINDOW_SECONDS,
            clock: monotonic_clock(),
            wall_clock: Arc::new(crate::core::unix_time),
            entropy: system_entropy(),
            session: None,
        }
    }
}

impl fmt::Debug for WebPushDispatcherOptions {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("WebPushDispatcherOptions")
            .field("ttl_seconds", &self.ttl_seconds)
            .field("extra_vapid_claims", &self.extra_vapid_claims)
            .field("timeout", &self.timeout)
            .field("allow_private_networks", &self.allow_private_networks)
            .field("prune_after_dns_refusals", &self.prune_after_dns_refusals)
            .field(
                "dns_refusal_window_seconds",
                &self.dns_refusal_window_seconds,
            )
            .finish_non_exhaustive()
    }
}

/// The body of a push: the payload shapes Python's `send` accepts.
#[expect(
    clippy::large_enum_variant,
    reason = "one body is built per fan-out and shared by reference; boxing only adds an allocation"
)]
#[derive(Debug, Clone, PartialEq)]
pub enum WebPushBody {
    /// A schema, serialized by [`WebPushPayloadSchema::to_json`].
    Payload(WebPushPayloadSchema),
    /// A `dict`: `json.dumps(payload, default=str)`, ASCII-only.
    Json(Value),
    /// A `str`, sent as UTF-8.
    Text(String),
    /// `bytes`, sent as they are.
    Bytes(Vec<u8>),
}

impl WebPushBody {
    /// The plaintext to encrypt.
    fn plaintext(&self) -> Vec<u8> {
        match self {
            Self::Payload(payload) => payload.to_json().into_bytes(),
            Self::Json(value) => crate::python::dumps_ascii(value, false).into_bytes(),
            Self::Text(text) => text.clone().into_bytes(),
            Self::Bytes(bytes) => bytes.clone(),
        }
    }
}

impl From<WebPushPayloadSchema> for WebPushBody {
    fn from(payload: WebPushPayloadSchema) -> Self {
        Self::Payload(payload)
    }
}

impl From<&str> for WebPushBody {
    fn from(text: &str) -> Self {
        Self::Text(text.to_owned())
    }
}

/// The per-call keyword arguments of `send`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WebPushSendOptions {
    /// Overrides [`WebPushDispatcherOptions::ttl_seconds`].
    pub ttl_seconds: Option<i64>,
    /// Extra HTTP headers. Names are case-insensitive; `Authorization`,
    /// `Content-Encoding` (with a body) and `TTL` (with a non-zero TTL) are
    /// replaced, as `pywebpush` does.
    pub headers: Vec<(String, String)>,
}

/// The per-call keyword arguments of `send_many`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WebPushSendManyOptions {
    /// Overrides [`WebPushDispatcherOptions::ttl_seconds`].
    pub ttl_seconds: Option<i64>,
    /// Extra HTTP headers, as in [`WebPushSendOptions::headers`].
    pub headers: Vec<(String, String)>,
    /// Dispatches in flight at once. `None` (or `0`) starts all at once,
    /// right for one user's devices; a broadcast should pass a bound.
    pub max_concurrency: Option<usize>,
}

struct Inner {
    key: SecretKey,
    claims: IndexMap<String, String>,
    options: WebPushDispatcherOptions,
    session: Arc<dyn WebPushSession>,
    refusals: Mutex<IndexMap<String, (u32, f64)>>,
}

/// Sends VAPID-signed Web Push notifications: Python's `WebPushDispatcher`.
///
/// `send` returns a [`WebPushError`] whose kind tells the caller what to
/// do: [`Gone`](WebPushErrorKind::Gone) means delete the subscription;
/// anything else keeps it. `send_many` fans out and returns the endpoints
/// to delete. Cheap to clone; clones share the DNS refusal counts.
#[derive(Clone)]
pub struct WebPushDispatcher {
    inner: Arc<Inner>,
}

impl fmt::Debug for WebPushDispatcher {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("WebPushDispatcher")
            .field("vapid_claims", &self.inner.claims)
            .field("options", &self.inner.options)
            .finish_non_exhaustive()
    }
}

/// `int(text)` for the `exp` claim: blanks and `_` separators allowed.
fn parse_int(text: &str) -> Option<i64> {
    let trimmed: &str = crate::python::strip(text);
    if trimmed.starts_with('_') || trimmed.ends_with('_') || trimmed.contains("__") {
        return None;
    }
    trimmed.replace('_', "").parse::<i64>().ok()
}

/// `<host>/<sha256 prefix>`: an endpoint as it may appear in a log line.
fn mask_endpoint(endpoint: &str) -> String {
    let Some(parts) = urlsplit(endpoint) else {
        return "<unparsable-endpoint>".to_owned();
    };
    let host: &str = if parts.netloc.is_empty() {
        "<unknown-host>"
    } else {
        &parts.netloc
    };
    format!("{host}/{}", &crate::encoding::sha256_hex(endpoint)[..12])
}

/// Whether a failed dispatch means the subscription is dead: `404`/`410`
/// anywhere, `400` from WNS only.
fn is_gone(status: u16, endpoint: &str) -> bool {
    match status {
        404 | 410 => true,
        400 => urlsplit(endpoint).is_some_and(|parts| parts.netloc.ends_with(WNS_HOST_SUFFIX)),
        _ => false,
    }
}

/// Whether `py_vapid` can sign an `aud` claim for `<scheme>://<netloc>`.
///
/// Matches Python's `_VAPID_AUDIENCE_PATTERN` (`^https?://[^/:]+(:\d+)?$`,
/// case-insensitive): refuses IPv6 literals and `user:password@` credentials.
fn vapid_can_sign_for(scheme: &str, netloc: &str) -> bool {
    if !(scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https")) {
        return false;
    }
    if netloc.is_empty() || netloc.contains('/') {
        return false;
    }
    match netloc.split_once(':') {
        None => true,
        Some((host, port)) => {
            !host.is_empty() && !port.is_empty() && port.bytes().all(|byte| byte.is_ascii_digit())
        }
    }
}

/// The IP literal a hostname spells, as `ipaddress.ip_address` reads it
/// (an IPv6 zone id allowed).
fn ip_literal(host: &str) -> Option<IpAddr> {
    if let Ok(address) = host.parse::<IpAddr>() {
        return Some(address);
    }
    let (address, _zone) = host.split_once('%')?;
    address.parse::<std::net::Ipv6Addr>().ok().map(IpAddr::V6)
}

impl WebPushDispatcher {
    /// A dispatcher signing with `vapid_private_key` (raw scalar or DER in
    /// URL-safe base64, or a path to a PEM/DER file) and the `sub` claim
    /// `vapid_subject`.
    ///
    /// # Errors
    ///
    /// [`WebPushConfigurationError`] with Python's message when
    /// `prune_after_dns_refusals` is below 1, the window is negative or the
    /// `sub` claim is not `mailto:<email>` nor `https://<host>`; and,
    /// where Python only fails on the first push, when the key is not a
    /// P-256 private key, an `exp` claim is not an integer, or the TLS
    /// backend of the default session fails to start.
    pub fn new(
        vapid_private_key: &str,
        vapid_subject: &str,
        options: WebPushDispatcherOptions,
    ) -> Result<Self, WebPushConfigurationError> {
        if options.prune_after_dns_refusals == Some(0) {
            return Err(WebPushConfigurationError(
                "prune_after_dns_refusals must be at least 1".to_owned(),
            ));
        }
        if options.dns_refusal_window_seconds < 0.0 {
            return Err(WebPushConfigurationError(
                "dns_refusal_window_seconds must not be negative".to_owned(),
            ));
        }
        let mut claims: IndexMap<String, String> = IndexMap::new();
        claims.insert("sub".to_owned(), vapid_subject.to_owned());
        claims.extend(options.extra_vapid_claims.clone());
        check_vapid_subject(&claims["sub"], "vapid_subject").map_err(WebPushConfigurationError)?;
        if let Some(exp) = claims.get("exp").filter(|exp| !exp.is_empty())
            && parse_int(exp).is_none()
        {
            return Err(WebPushConfigurationError(format!(
                "the exp claim must be an integer (got {})",
                crate::python::repr_str(exp)
            )));
        }
        let key: SecretKey = vapid::load_private_key(vapid_private_key).ok_or_else(|| {
            WebPushConfigurationError(
                "vapid_private_key is not a P-256 private key (raw or DER, URL-safe base64, or a PEM file)"
                    .to_owned(),
            )
        })?;
        let session: Arc<dyn WebPushSession> = match &options.session {
            Some(session) => Arc::clone(session),
            None => Arc::new(
                ReqwestWebPushSession::new(
                    options.timeout,
                    options.allow_private_networks,
                    Arc::clone(&options.resolver),
                )
                .map_err(|error| WebPushConfigurationError(error.0))?,
            ),
        };
        Ok(Self {
            inner: Arc::new(Inner {
                key,
                claims,
                options,
                session,
                refusals: Mutex::new(IndexMap::new()),
            }),
        })
    }

    /// The VAPID public key browsers subscribe with: the uncompressed point,
    /// URL-safe base64 (the `k` of every `Authorization` header).
    #[must_use]
    pub fn vapid_public_key(&self) -> String {
        crate::encoding::encode_base64(&ece::public_point(&self.inner.key))
    }

    /// The JWT claims every push carries before `aud` and `exp`.
    #[must_use]
    pub fn vapid_claims(&self) -> &IndexMap<String, String> {
        &self.inner.claims
    }

    /// The options the dispatcher was built with.
    #[must_use]
    pub fn options(&self) -> &WebPushDispatcherOptions {
        &self.inner.options
    }

    /// Refuse a non-public endpoint and return its hostname and, for a
    /// resolved name, the address the check accepted.
    async fn pin_destination(
        &self,
        endpoint: &str,
    ) -> Result<(String, Option<IpAddr>), WebPushError> {
        let masked: String = mask_endpoint(endpoint);
        let (scheme, netloc, host): (String, String, Option<String>) =
            urlsplit(endpoint).map_or((String::new(), String::new(), None), |parts| {
                let host: Option<String> = parts.hostname();
                (parts.scheme, parts.netloc, host)
            });
        let Some(host) = host.filter(|_| scheme == "https") else {
            return Err(WebPushError::new(
                WebPushErrorKind::EndpointRefused { permanent: true },
                format!("Refused Web Push endpoint {masked}: not an https URL"),
                None,
                endpoint,
            ));
        };
        let mut pinned: Option<IpAddr> = None;
        if !self.inner.options.allow_private_networks {
            let refused = |permanent: bool| {
                WebPushError::new(
                    WebPushErrorKind::EndpointRefused { permanent },
                    format!("Refused Web Push endpoint {masked}: non-public address"),
                    None,
                    endpoint,
                )
            };
            if let Some(literal) = ip_literal(&host) {
                if !is_public_ip(literal) {
                    return Err(refused(true));
                }
            } else {
                let addresses: Vec<IpAddr> = (self.inner.options.resolver)(host.clone())
                    .await
                    .map_err(|_| {
                        WebPushError::new(
                            WebPushErrorKind::Delivery,
                            format!("Could not resolve Web Push endpoint {masked}"),
                            None,
                            endpoint,
                        )
                    })?;
                if addresses.is_empty() || !addresses.iter().all(|address| is_public_ip(*address)) {
                    return Err(refused(false));
                }
                pinned = addresses.first().copied();
            }
        }
        if !vapid_can_sign_for(&scheme, &netloc) {
            return Err(WebPushError::new(
                WebPushErrorKind::EndpointRefused { permanent: true },
                format!(
                    "Refused Web Push endpoint {masked}: VAPID cannot sign for its origin \
                     (an IPv6 literal or credentials in the URL)"
                ),
                None,
                endpoint,
            ));
        }
        Ok((host, pinned))
    }

    /// Apply the egress check of a dispatch without sending: Python's
    /// `check_endpoint`. The same scheme, address and
    /// `allow_private_networks` rules, through the same resolver.
    ///
    /// # Errors
    ///
    /// [`WebPushErrorKind::EndpointRefused`] when refused;
    /// [`WebPushErrorKind::Delivery`] when the host does not resolve.
    pub async fn check_endpoint(&self, endpoint: &str) -> Result<(), WebPushError> {
        self.pin_destination(endpoint).await.map(|_| ())
    }

    /// The claims of one push: `aud` from the endpoint and `exp` twelve
    /// hours ahead, unless the configured claims set them.
    fn claims_for(&self, endpoint: &str) -> Map<String, Value> {
        let mut claims: Map<String, Value> = self
            .inner
            .claims
            .iter()
            .map(|(name, value)| (name.clone(), Value::from(value.as_str())))
            .collect();
        if claims
            .get("aud")
            .and_then(Value::as_str)
            .is_none_or(str::is_empty)
        {
            let parts = urlsplit(endpoint).unwrap_or(super::schemas::SplitUrl {
                scheme: String::new(),
                netloc: String::new(),
            });
            claims.insert(
                "aud".to_owned(),
                Value::from(format!("{}://{}", parts.scheme, parts.netloc)),
            );
        }
        #[expect(
            clippy::cast_possible_truncation,
            reason = "a unix time in seconds fits an i64"
        )]
        let now: i64 = (self.inner.options.wall_clock)().floor() as i64;
        let current: i64 = claims
            .get("exp")
            .and_then(Value::as_str)
            .and_then(parse_int)
            .unwrap_or(0);
        if current < now {
            claims.insert("exp".to_owned(), Value::from(now + VAPID_LIFETIME_SECONDS));
        }
        claims
    }

    /// A fresh ephemeral key and salt from the random source.
    fn draw_ephemeral(&self) -> (SecretKey, [u8; 16]) {
        let mut scalar: [u8; 32] = [0; 32];
        let key: SecretKey = loop {
            (self.inner.options.entropy)(&mut scalar);
            if let Ok(key) = SecretKey::from_slice(&scalar) {
                break key;
            }
        };
        let mut salt: [u8; 16] = [0; 16];
        (self.inner.options.entropy)(&mut salt);
        (key, salt)
    }

    /// Send one push notification: Python's `send`.
    ///
    /// # Errors
    ///
    /// [`WebPushErrorKind::Gone`] when the push service reports the
    /// subscription dead; [`WebPushErrorKind::EndpointRefused`] when the
    /// egress check refuses the endpoint (nothing sent);
    /// [`WebPushErrorKind::Delivery`] for anything else, including an
    /// unresolvable host, a redirect, a timeout, a connection error and
    /// subscription keys that cannot be used.
    pub async fn send(
        &self,
        subscription: &WebPushSubscriptionSchema,
        body: &WebPushBody,
        options: &WebPushSendOptions,
    ) -> Result<(), WebPushError> {
        let endpoint: &str = &subscription.endpoint;
        let (_, pinned_address) = self.pin_destination(endpoint).await?;
        let masked: String = mask_endpoint(endpoint);
        let unusable = |reason: &str| {
            WebPushError::new(
                WebPushErrorKind::Gone,
                format!(
                    "Web Push cannot encrypt for {masked}: the subscription's {reason} key is \
                     unusable"
                ),
                None,
                endpoint,
            )
        };
        let data: Vec<u8> = body.plaintext();
        let mut headers: IndexMap<String, String> = options
            .headers
            .iter()
            .map(|(name, value)| (name.to_lowercase(), value.clone()))
            .collect();
        headers.insert(
            "authorization".to_owned(),
            vapid::authorization(&self.inner.key, &self.claims_for(endpoint)),
        );
        let receiver: Vec<u8> =
            vapid::b64url_decode(&subscription.keys.p256dh).ok_or_else(|| unusable("p256dh"))?;
        let auth: Vec<u8> =
            vapid::b64url_decode(&subscription.keys.auth).ok_or_else(|| unusable("auth"))?;
        if receiver.len() != 65 {
            return Err(WebPushError::new(
                WebPushErrorKind::Delivery,
                format!("Web Push delivery failed for {masked} (HTTP None)"),
                None,
                endpoint,
            ));
        }
        let mut encrypted: Vec<u8> = Vec::new();
        if !data.is_empty() {
            if auth.is_empty() {
                return Err(unusable("auth"));
            }
            let (ephemeral, salt) = self.draw_ephemeral();
            encrypted = ece::encrypt(&data, &receiver, &auth, &ephemeral, &salt)
                .map_err(|_| unusable("p256dh"))?;
            headers.insert("content-encoding".to_owned(), "aes128gcm".to_owned());
        }
        let ttl: i64 = options
            .ttl_seconds
            .unwrap_or(self.inner.options.ttl_seconds);
        if !headers.contains_key("ttl") || ttl != 0 {
            headers.insert("ttl".to_owned(), ttl.to_string());
        }
        let request: WebPushRequest = WebPushRequest {
            url: endpoint.to_owned(),
            headers: headers.into_iter().collect(),
            body: encrypted,
            pinned_address,
        };
        let status: u16 = self
            .inner
            .session
            .post(request)
            .await
            .map_err(|error| match error {
                WebPushSessionError::Blocked(_) => WebPushError::new(
                    WebPushErrorKind::EndpointRefused { permanent: false },
                    format!("Refused Web Push endpoint {masked}: non-public address"),
                    None,
                    endpoint,
                ),
                WebPushSessionError::Request(name) => WebPushError::new(
                    WebPushErrorKind::Delivery,
                    format!("Web Push delivery failed for {masked} ({name})"),
                    None,
                    endpoint,
                ),
            })?;
        if status <= LAST_SUCCESS_STATUS {
            return Ok(());
        }
        if is_gone(status, endpoint) {
            return Err(WebPushError::new(
                WebPushErrorKind::Gone,
                format!("Subscription gone (HTTP {status}) for {masked}"),
                Some(status),
                endpoint,
            ));
        }
        Err(WebPushError::new(
            WebPushErrorKind::Delivery,
            format!("Web Push delivery failed for {masked} (HTTP {status})"),
            Some(status),
            endpoint,
        ))
    }

    /// Count one DNS-decided refusal; whether the endpoint is pruned now.
    fn count_dns_refusal(&self, endpoint: &str) -> bool {
        let Some(threshold) = self.inner.options.prune_after_dns_refusals else {
            return false;
        };
        let host: String = urlsplit(endpoint)
            .and_then(|parts| parts.hostname())
            .unwrap_or_default();
        if KNOWN_PUSH_SERVICE_HOSTS
            .iter()
            .any(|known| host == *known || host.ends_with(&format!(".{known}")))
        {
            return false;
        }
        let now: f64 = (self.inner.options.clock)();
        let mut refusals = self
            .inner
            .refusals
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let (count, first): (u32, f64) = refusals.shift_remove(endpoint).unwrap_or((0, now));
        let count: u32 = count + 1;
        if count >= threshold && now - first >= self.inner.options.dns_refusal_window_seconds {
            return true;
        }
        refusals.insert(endpoint.to_owned(), (count, first));
        while refusals.len() > MAX_TRACKED_DNS_REFUSALS {
            refusals.shift_remove_index(0);
        }
        false
    }

    /// Fan one payload out to many subscriptions: Python's `send_many`.
    ///
    /// Returns the endpoints that can never be delivered, in the order the
    /// dispatches finished: the ones the push service reported gone, the
    /// ones refused permanently, and the ones whose host kept resolving to
    /// non-public addresses `prune_after_dns_refusals` times in a row
    /// across `dns_refusal_window_seconds`. Every other failure is logged
    /// and kept. An endpoint listed twice counts one refusal per call.
    ///
    /// # Panics
    ///
    /// Never in practice: the concurrency semaphore is owned by this call
    /// and never closed.
    pub async fn send_many(
        &self,
        subscriptions: &[WebPushSubscriptionSchema],
        body: &WebPushBody,
        options: &WebPushSendManyOptions,
    ) -> Vec<String> {
        let limiter: Option<Arc<Semaphore>> = options
            .max_concurrency
            .filter(|bound| *bound >= 1)
            .map(|bound| Arc::new(Semaphore::new(bound)));
        let send_options: Arc<WebPushSendOptions> = Arc::new(WebPushSendOptions {
            ttl_seconds: options.ttl_seconds,
            headers: options.headers.clone(),
        });
        let body: Arc<WebPushBody> = Arc::new(body.clone());
        let mut tasks: JoinSet<(String, Result<(), WebPushError>)> = JoinSet::new();
        for subscription in subscriptions {
            let dispatcher: Self = self.clone();
            let subscription: WebPushSubscriptionSchema = subscription.clone();
            let body: Arc<WebPushBody> = Arc::clone(&body);
            let send_options: Arc<WebPushSendOptions> = Arc::clone(&send_options);
            let limiter: Option<Arc<Semaphore>> = limiter.clone();
            tasks.spawn(async move {
                let _permit = match &limiter {
                    Some(limiter) => {
                        Some(limiter.acquire().await.expect("the semaphore stays open"))
                    }
                    None => None,
                };
                let outcome: Result<(), WebPushError> =
                    dispatcher.send(&subscription, &body, &send_options).await;
                (subscription.endpoint, outcome)
            });
        }
        let mut gone: Vec<String> = Vec::new();
        let mut counted: std::collections::HashSet<String> = std::collections::HashSet::new();
        while let Some(joined) = tasks.join_next().await {
            let Ok((endpoint, outcome)) = joined else {
                continue;
            };
            match outcome {
                Ok(()) => {
                    self.inner
                        .refusals
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .shift_remove(&endpoint);
                }
                Err(error) if error.is_gone() => gone.push(endpoint),
                Err(error) => {
                    if let WebPushErrorKind::EndpointRefused { permanent } = error.kind {
                        let prunes: bool = permanent
                            || (counted.insert(endpoint.clone())
                                && self.count_dns_refusal(&endpoint));
                        if prunes {
                            if !gone.contains(&endpoint) {
                                gone.push(endpoint);
                            }
                            continue;
                        }
                    }
                    tracing::warn!(
                        "Web Push send failed for {}: {}",
                        mask_endpoint(&endpoint),
                        error
                    );
                }
            }
        }
        gone
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::{
        WebPushDispatcher, WebPushDispatcherOptions, ip_literal, is_gone, mask_endpoint, parse_int,
    };

    #[test]
    fn known_push_services_and_their_subdomains_are_never_pruned_on_dns() {
        let dispatcher: WebPushDispatcher = WebPushDispatcher::new(
            "n2QSiqRWzt9Nzt_e925s_JD-YO8cRfPQyQS7F8vcd8o",
            "mailto:ops@example.com",
            WebPushDispatcherOptions {
                prune_after_dns_refusals: Some(1),
                dns_refusal_window_seconds: 0.0,
                clock: Arc::new(|| 0.0),
                ..WebPushDispatcherOptions::default()
            },
        )
        .expect("builds");
        assert!(!dispatcher.count_dns_refusal("https://fcm.googleapis.com/fcm/send/a"));
        assert!(!dispatcher.count_dns_refusal("https://db5p.notify.windows.com/w/?token=a"));
        assert!(
            !dispatcher.count_dns_refusal("https://updates.push.services.mozilla.com/wpush/v2/a")
        );
        assert!(dispatcher.count_dns_refusal("https://push.example.com/a"));
    }

    #[test]
    fn exp_claims_parse_as_python_int() {
        assert_eq!(parse_int(" 1_000 "), Some(1000));
        assert_eq!(parse_int("+5"), Some(5));
        assert_eq!(parse_int("_1"), None);
        assert_eq!(parse_int("1.0"), None);
    }

    #[test]
    fn literals_accept_a_zone_id_on_ipv6_only() {
        assert!(ip_literal("fe80::1%eth0").is_some());
        assert!(ip_literal("10.0.0.1%eth0").is_none());
        assert!(ip_literal("push.example.com").is_none());
    }

    #[test]
    fn wns_answers_gone_with_400_and_others_do_not() {
        assert!(is_gone(400, "https://db5p.notify.windows.com/w"));
        assert!(!is_gone(400, "https://db5p.notify.windows.com:443/w"));
        assert!(!is_gone(400, "https://push.example.com/w"));
        assert!(is_gone(410, "https://push.example.com/w"));
        assert_eq!(mask_endpoint("https://[::1/x"), "<unparsable-endpoint>");
    }
}
