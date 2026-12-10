//! Who a request counts against: the `key_by_*` factories.

use std::fmt;
use std::sync::Arc;

use axum::http::request::Parts;
use serde_json::{Map, Value};

use crate::api::client_ip::{get_client_ip_from_scope, latin1};
use crate::encoding::sha256_hex;
use crate::python;

/// A key function: the bucket a request counts against.
///
/// Python's `Callable[[Request], str]`. It reads the request head (method,
/// URI, headers, extensions) because a middleware runs before the body is
/// read. The `key_by_*` factories build one; any closure works.
pub type RateLimitKeyFn = Arc<dyn Fn(&Parts) -> String + Send + Sync>;

/// A route key function reading the request head.
pub type HeadKeysFn = Arc<dyn Fn(&Parts) -> Vec<String> + Send + Sync>;

/// A route key function reading the request head and the whole body.
pub type BodyKeysFn = Arc<dyn Fn(&Parts, &[u8]) -> Vec<String> + Send + Sync>;

/// A key function of a route rate limit, which may read the body and
/// may produce zero, one or several keys.
///
/// Python's `RateLimitKeyFunc`. A request for which no function produces
/// a key is not limited.
#[derive(Clone)]
pub enum RateLimitKeyFunc {
    /// Keys from the request head.
    Head(HeadKeysFn),
    /// Keys from the request head and the whole body. The route layer
    /// buffers the body only when one of its functions is of this kind.
    Body(BodyKeysFn),
}

impl fmt::Debug for RateLimitKeyFunc {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::Head(_) => "RateLimitKeyFunc::Head(..)",
            Self::Body(_) => "RateLimitKeyFunc::Body(..)",
        })
    }
}

impl From<RateLimitKeyFn> for RateLimitKeyFunc {
    /// One key from the head, as every `key_by_*` factory but
    /// [`key_by_body_field`] gives.
    fn from(func: RateLimitKeyFn) -> Self {
        Self::Head(Arc::new(move |parts: &Parts| vec![func(parts)]))
    }
}

impl RateLimitKeyFunc {
    pub(crate) const fn reads_body(&self) -> bool {
        matches!(self, Self::Body(_))
    }

    pub(crate) fn keys(&self, parts: &Parts, body: &[u8]) -> Vec<String> {
        match self {
            Self::Head(func) => func(parts),
            Self::Body(func) => func(parts, body),
        }
    }
}

/// Decodes a bearer token, answering `None` when it is missing or
/// invalid.
///
/// Python's `_JWTDecoder` protocol; [`JwtUtils`](crate::auth::JwtUtils)
/// implements it under the `auth` feature.
pub trait JwtDecoder: Send + Sync {
    /// The claims of `token`, or `None` when it does not verify.
    fn decode_or_none(&self, token: &str) -> Option<Map<String, Value>>;
}

#[cfg(feature = "auth")]
impl JwtDecoder for crate::auth::JwtUtils {
    fn decode_or_none(&self, token: &str) -> Option<Map<String, Value>> {
        Self::decode_or_none(self, token)
    }
}

fn client_ip(parts: &Parts, trusted_header: Option<&str>) -> String {
    get_client_ip_from_scope(&parts.headers, &parts.extensions, trusted_header)
}

/// The bearer token of the `Authorization` header, Python's
/// `header.split(maxsplit=1)` with a case-insensitive `bearer`.
pub(crate) fn bearer_token(parts: &Parts) -> Option<String> {
    let raw: String = latin1(parts.headers.get("authorization")?.as_bytes());
    let text: &str = raw.trim_start_matches(python::is_python_whitespace);
    let split: usize = text.find(python::is_python_whitespace)?;
    let (scheme, rest) = text.split_at(split);
    let token: &str = python::strip(rest);
    (!token.is_empty() && scheme.to_lowercase() == "bearer").then(|| token.to_owned())
}

/// Bucket by client IP: `"ip:<addr>"`.
///
/// `trusted_header` names the single edge-set header holding the real
/// client IP (`"x-real-ip"`); `None` uses the transport peer only.
///
/// ```
/// use axum::http::Request;
/// use tempest_rust_sdk::api::key_by_ip;
///
/// let (parts, ()) = Request::builder().header("x-real-ip", "203.0.113.9").body(()).unwrap().into_parts();
/// assert_eq!(key_by_ip(Some("x-real-ip"))(&parts), "ip:203.0.113.9");
/// assert_eq!(key_by_ip(None)(&parts), "ip:unknown");
/// ```
#[must_use]
pub fn key_by_ip(trusted_header: Option<&str>) -> RateLimitKeyFn {
    let trusted_header: Option<String> = trusted_header.map(str::to_owned);
    Arc::new(move |parts: &Parts| format!("ip:{}", client_ip(parts, trusted_header.as_deref())))
}

/// The optional keyword arguments of [`key_by_header`].
#[derive(Debug, Clone)]
pub struct KeyByHeaderOptions {
    /// Prefix of the key. Default `"key"`.
    pub scope: String,
    /// Without a known value, key by client IP instead of one shared
    /// `"<scope>:anonymous"` bucket. Default `true`.
    pub fallback_to_ip: bool,
    /// Header the client IP is read from when falling back.
    pub trusted_ip_header: Option<String>,
}

impl Default for KeyByHeaderOptions {
    fn default() -> Self {
        Self {
            scope: "key".to_owned(),
            fallback_to_ip: true,
            trusted_ip_header: None,
        }
    }
}

/// Bucket by a **verified** header value: `"<scope>:<value>"`.
///
/// The middleware runs before any auth, so the header is whatever the
/// client sent. `is_known` turns it into an identity: only a value it
/// accepts gets its own bucket. Any other value is treated as a missing
/// header, so a client sending a fresh made-up key per request stays in
/// its IP bucket instead of getting a fresh budget each time. It receives
/// the stripped value and runs on every request: keep it cheap.
///
/// ```
/// use axum::http::Request;
/// use tempest_rust_sdk::api::{KeyByHeaderOptions, key_by_header};
///
/// let key = key_by_header("x-api-key", |value: &str| value == "key-a", KeyByHeaderOptions {
///     scope: "apikey".to_owned(),
///     ..KeyByHeaderOptions::default()
/// });
/// let (known, ()) = Request::builder().header("x-api-key", " key-a ").body(()).unwrap().into_parts();
/// let (made_up, ()) = Request::builder().header("x-api-key", "zzz").body(()).unwrap().into_parts();
/// assert_eq!(key(&known), "apikey:key-a");
/// assert_eq!(key(&made_up), "ip:unknown");
/// ```
#[must_use]
pub fn key_by_header<F>(
    header_name: &str,
    is_known: F,
    options: KeyByHeaderOptions,
) -> RateLimitKeyFn
where
    F: Fn(&str) -> bool + Send + Sync + 'static,
{
    let header_name: String = header_name.to_ascii_lowercase();
    Arc::new(move |parts: &Parts| {
        let raw: String = parts
            .headers
            .get(header_name.as_str())
            .map(|value| latin1(value.as_bytes()))
            .unwrap_or_default();
        let value: &str = python::strip(&raw);
        if !value.is_empty() && is_known(value) {
            return format!("{}:{value}", options.scope);
        }
        if options.fallback_to_ip {
            return format!(
                "ip:{}",
                client_ip(parts, options.trusted_ip_header.as_deref())
            );
        }
        format!("{}:anonymous", options.scope)
    })
}

/// The optional keyword arguments of [`key_by_jwt_claim`].
#[derive(Debug, Clone)]
pub struct KeyByJwtClaimOptions {
    /// Prefix of the key. `None` uses the claim name.
    pub scope: Option<String>,
    /// Key by client IP when no valid token carries the claim. Default
    /// `true`.
    pub fallback_to_ip: bool,
    /// Header the client IP is read from when falling back.
    pub trusted_ip_header: Option<String>,
}

impl Default for KeyByJwtClaimOptions {
    fn default() -> Self {
        Self {
            scope: None,
            fallback_to_ip: true,
            trusted_ip_header: None,
        }
    }
}

/// Bucket by a claim of the bearer token: `"<scope>:<value>"`.
///
/// The token is decoded opportunistically: a missing or invalid token, or
/// one without the claim (or with a `null` claim), falls back to the
/// client IP, so anonymous traffic is still limited. A non-string claim is
/// written as Python's `str()` writes it (`7`, `True`, `['a', 1]`).
#[must_use]
pub fn key_by_jwt_claim(
    jwt: Arc<dyn JwtDecoder>,
    claim: &str,
    options: KeyByJwtClaimOptions,
) -> RateLimitKeyFn {
    let claim: String = claim.to_owned();
    let label: String = options
        .scope
        .clone()
        .filter(|scope| !scope.is_empty())
        .unwrap_or_else(|| claim.clone());
    Arc::new(move |parts: &Parts| {
        if let Some(token) = bearer_token(parts)
            && let Some(claims) = jwt.decode_or_none(&token)
            && let Some(value) = claims.get(&claim).filter(|value| !value.is_null())
        {
            return format!("{label}:{}", python::str_value(value));
        }
        if options.fallback_to_ip {
            return format!(
                "ip:{}",
                client_ip(parts, options.trusted_ip_header.as_deref())
            );
        }
        format!("{label}:anonymous")
    })
}

/// The optional keyword arguments of [`key_by_jwt_subject`].
#[derive(Debug, Clone)]
pub struct KeyByJwtSubjectOptions {
    /// Key by client IP for anonymous traffic. Default `true`.
    pub fallback_to_ip: bool,
    /// Header the client IP is read from when falling back.
    pub trusted_ip_header: Option<String>,
}

impl Default for KeyByJwtSubjectOptions {
    fn default() -> Self {
        Self {
            fallback_to_ip: true,
            trusted_ip_header: None,
        }
    }
}

/// Bucket by the `sub` claim: `"user:<sub>"`, per authenticated user.
#[must_use]
pub fn key_by_jwt_subject(
    jwt: Arc<dyn JwtDecoder>,
    options: KeyByJwtSubjectOptions,
) -> RateLimitKeyFn {
    key_by_jwt_claim(
        jwt,
        "sub",
        KeyByJwtClaimOptions {
            scope: Some("user".to_owned()),
            fallback_to_ip: options.fallback_to_ip,
            trusted_ip_header: options.trusted_ip_header,
        },
    )
}

/// The optional keyword arguments of [`key_by_body_field`].
#[derive(Debug, Clone)]
pub struct KeyByBodyFieldOptions {
    /// Prefix of the key. `None` uses the field name.
    pub scope: Option<String>,
    /// Strip and lowercase the value, so `" Ana@X.com"` and `"ana@x.com"`
    /// share a bucket. Default `true`.
    pub normalize: bool,
    /// Key by the SHA-256 hex of the value, so the counter backend never
    /// holds the personal data in clear text. Default `true`.
    pub hash_value: bool,
}

impl Default for KeyByBodyFieldOptions {
    fn default() -> Self {
        Self {
            scope: None,
            normalize: true,
            hash_value: true,
        }
    }
}

/// Bucket by a top-level field of the JSON body: `["<scope>:<value>"]`.
///
/// A body that is not JSON, not an object, or lacks the field (or carries
/// anything but a string or a number) yields **no key**, not an error:
/// the handler's own validation answers it, and the other keys of the
/// route still count it.
///
/// ```
/// use axum::http::Request;
/// use tempest_rust_sdk::api::{KeyByBodyFieldOptions, RateLimitKeyFunc, key_by_body_field};
///
/// let key: RateLimitKeyFunc = key_by_body_field("email", KeyByBodyFieldOptions {
///     hash_value: false,
///     ..KeyByBodyFieldOptions::default()
/// });
/// let (parts, ()) = Request::builder().body(()).unwrap().into_parts();
/// let RateLimitKeyFunc::Body(read) = key else { unreachable!() };
/// assert_eq!(read(&parts, br#"{"email": " Ana@X.com"}"#), vec!["email:ana@x.com".to_owned()]);
/// assert!(read(&parts, b"not json").is_empty());
/// ```
#[must_use]
pub fn key_by_body_field(field: &str, options: KeyByBodyFieldOptions) -> RateLimitKeyFunc {
    let KeyByBodyFieldOptions {
        scope,
        normalize,
        hash_value,
    } = options;
    let field: String = field.to_owned();
    let label: String = scope
        .filter(|scope| !scope.is_empty())
        .unwrap_or_else(|| field.clone());
    RateLimitKeyFunc::Body(Arc::new(move |_parts: &Parts, body: &[u8]| {
        let Ok(Value::Object(payload)) = serde_json::from_slice::<Value>(body) else {
            return Vec::new();
        };
        let value: String = match payload.get(&field) {
            Some(Value::String(text)) => text.clone(),
            Some(number @ Value::Number(_)) => python::str_value(number),
            _ => return Vec::new(),
        };
        let value: String = if normalize {
            python::strip(&value).to_lowercase()
        } else {
            value
        };
        if value.is_empty() {
            return Vec::new();
        }
        let value: String = if hash_value {
            sha256_hex(&value)
        } else {
            value
        };
        vec![format!("{label}:{value}")]
    }))
}
