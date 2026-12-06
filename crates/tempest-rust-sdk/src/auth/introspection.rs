//! Bearer authentication by token introspection (an OAuth 2.0 resource server):
//! the port of `tempest_fastapi_sdk.auth.introspection`.
//!
//! A service that never issues tokens receives an opaque bearer minted by
//! an upstream identity provider and asks that provider who the caller is.
//! [`IntrospectionAuth`] calls the `userinfo` / introspection endpoint
//! (`GET` with `Authorization: Bearer <token>`), caches a success for a
//! short TTL, binds the bearer to this service with
//! [`IntrospectionOptions::audiences`], gates on an application-membership
//! claim and reads the user id from the subject claim.
//!
//! The configuration travels as a request extension (D15): set it with
//! `.layer(Extension(auth))` and take [`IntrospectionClaims`] or
//! [`IntrospectionUser`] in a handler.
//!
//! ```
//! use axum::{Extension, Json, Router, routing::get};
//! use serde_json::{Map, Value};
//! use tempest_rust_sdk::auth::introspection::{
//!     IntrospectionAuth, IntrospectionClaims, IntrospectionOptions, IntrospectionUser,
//! };
//!
//! async fn me(IntrospectionClaims(claims): IntrospectionClaims) -> Json<Map<String, Value>> {
//!     Json(claims)
//! }
//!
//! async fn things(IntrospectionUser(user_id): IntrospectionUser) -> String {
//!     user_id.to_string()
//! }
//!
//! # fn build() -> Result<(), Box<dyn std::error::Error>> {
//! let auth: IntrospectionAuth = IntrospectionAuth::new(
//!     "https://id.example.com/users/me",
//!     IntrospectionOptions {
//!         audiences: vec!["my-service".to_owned()],
//!         ..IntrospectionOptions::default()
//!     },
//! )?;
//! let app: Router = Router::new()
//!     .route("/me", get(me))
//!     .route("/things", get(things))
//!     .layer(Extension(auth));
//! # Ok(())
//! # }
//! # build().unwrap();
//! ```

use std::collections::HashMap;
use std::fmt;
use std::num::NonZeroU32;
use std::sync::{Arc, Mutex, PoisonError};

use axum::extract::FromRequestParts;
use axum::http::request::Parts;
use serde_json::{Map, Value};
use uuid::Uuid;

use super::bearer::bearer_credentials;
use crate::core::{Clock, monotonic_clock};
use crate::exceptions::{AppError, ForbiddenException, UnauthorizedException, missing_extension};
use crate::http_client::{
    HttpClient, HttpClientConfigError, HttpClientError, HttpClientOptions, HttpResponse,
    RequestOptions,
};
use crate::python::{parse_uuid, str_value};
use crate::retry::RetryPolicy;

/// The response claims compared with [`IntrospectionOptions::audiences`].
///
/// Ported from `tempest_fastapi_sdk.auth.introspection._AUDIENCE_CLAIMS`:
/// `aud` (a string or a list) and `azp` are the OIDC spellings,
/// `client_id` is RFC 7662's.
pub const INTROSPECTION_AUDIENCE_CLAIMS: [&str; 3] = ["aud", "azp", "client_id"];

/// Where the upstream endpoint is: fixed, or resolved on every call, as
/// Python's `userinfo_url: str | Callable[[], str]`.
#[derive(Clone)]
pub enum UserinfoUrl {
    /// One URL for the life of the instance.
    Fixed(String),
    /// Called on every lookup, so a late-bound setting is honored.
    Resolver(Arc<dyn Fn() -> String + Send + Sync>),
}

impl UserinfoUrl {
    /// The URL for the current call.
    #[must_use]
    pub fn resolve(&self) -> String {
        match self {
            Self::Fixed(url) => url.clone(),
            Self::Resolver(resolver) => resolver(),
        }
    }
}

impl fmt::Debug for UserinfoUrl {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Fixed(url) => formatter.debug_tuple("Fixed").field(url).finish(),
            Self::Resolver(_) => formatter.write_str("Resolver(..)"),
        }
    }
}

impl From<&str> for UserinfoUrl {
    fn from(url: &str) -> Self {
        Self::Fixed(url.to_owned())
    }
}

impl From<String> for UserinfoUrl {
    fn from(url: String) -> Self {
        Self::Fixed(url)
    }
}

/// The keyword arguments of Python's `IntrospectionAuth`, with its
/// defaults, plus the clock the cache reads.
#[derive(Clone)]
pub struct IntrospectionOptions {
    /// Seconds a successful lookup stays cached. `0` or less disables the
    /// cache.
    pub cache_ttl_seconds: i64,
    /// When set, the value [`app_claim`](Self::app_claim) must hold, or
    /// the request answers `403`.
    pub required_app: Option<String>,
    /// Claim listing the applications the subject may access.
    pub app_claim: String,
    /// Claim holding the subject id, parsed as a UUID.
    pub subject_claim: String,
    /// Seconds each upstream connect and read may take. Ignored with
    /// [`http_client`](Self::http_client).
    pub timeout: f64,
    /// A client to call the upstream with, in place of the one built from
    /// [`timeout`](Self::timeout) (one attempt, no breaker, no request id).
    pub http_client: Option<HttpClient>,
    /// The client ids / audiences this service answers to. A response
    /// must name one of them in `aud`, `azp` or `client_id`. Empty strings
    /// are ignored; empty means the bearer is not bound to the service,
    /// and the constructor logs a warning.
    pub audiences: Vec<String>,
    /// Monotonic seconds the cache TTL is measured on.
    pub clock: Clock,
}

impl Default for IntrospectionOptions {
    fn default() -> Self {
        Self {
            cache_ttl_seconds: 30,
            required_app: None,
            app_claim: "access_apps".to_owned(),
            subject_claim: "sub".to_owned(),
            timeout: 10.0,
            http_client: None,
            audiences: Vec::new(),
            clock: monotonic_clock(),
        }
    }
}

impl fmt::Debug for IntrospectionOptions {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("IntrospectionOptions")
            .field("cache_ttl_seconds", &self.cache_ttl_seconds)
            .field("required_app", &self.required_app)
            .field("app_claim", &self.app_claim)
            .field("subject_claim", &self.subject_claim)
            .field("timeout", &self.timeout)
            .field("audiences", &self.audiences)
            .finish_non_exhaustive()
    }
}

type CacheEntry = (Map<String, Value>, f64);

struct Inner {
    userinfo_url: UserinfoUrl,
    options: IntrospectionOptions,
    client: HttpClient,
    cache: Mutex<HashMap<String, CacheEntry>>,
}

/// Validates opaque bearers against an upstream `userinfo` endpoint.
///
/// The cache (keyed by the raw token, TTL on
/// [`IntrospectionOptions::clock`]) and the HTTP client are per instance:
/// one instance per upstream. Cheap to clone; clones share the cache.
#[derive(Clone)]
pub struct IntrospectionAuth {
    inner: Arc<Inner>,
}

impl fmt::Debug for IntrospectionAuth {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("IntrospectionAuth")
            .field("userinfo_url", &self.inner.userinfo_url)
            .field("options", &self.inner.options)
            .finish_non_exhaustive()
    }
}

impl IntrospectionAuth {
    /// An authenticator calling `userinfo_url`.
    ///
    /// A `200` from the endpoint proves the token is valid at the provider,
    /// not that it was issued to this service; set
    /// [`IntrospectionOptions::audiences`] to bind it. Without audiences a
    /// warning is logged, once per instance.
    ///
    /// # Errors
    ///
    /// The [`HttpClientConfigError`] of the client built from
    /// [`IntrospectionOptions::timeout`] (never with an injected client).
    pub fn new(
        userinfo_url: impl Into<UserinfoUrl>,
        mut options: IntrospectionOptions,
    ) -> Result<Self, HttpClientConfigError> {
        let client: HttpClient = match options.http_client.take() {
            Some(client) => client,
            None => HttpClient::new(HttpClientOptions {
                timeout: options.timeout,
                retry_policy: RetryPolicy {
                    max_attempts: NonZeroU32::MIN,
                    ..RetryPolicy::default()
                },
                failure_threshold: 0,
                propagate_request_id: false,
                ..HttpClientOptions::default()
            })?,
        };
        options.audiences.retain(|audience| !audience.is_empty());
        if options.audiences.is_empty() {
            tracing::warn!(
                "IntrospectionAuth built without audiences=: any token the upstream userinfo \
                 endpoint accepts authenticates here, including one issued to another client \
                 of the same identity provider. Pass audiences= with this service's client id"
            );
        }
        Ok(Self {
            inner: Arc::new(Inner {
                userinfo_url: userinfo_url.into(),
                options,
                client,
                cache: Mutex::new(HashMap::new()),
            }),
        })
    }

    /// The options in use (`http_client` is always `None` here).
    #[must_use]
    pub fn options(&self) -> &IntrospectionOptions {
        &self.inner.options
    }

    fn cache(&self) -> std::sync::MutexGuard<'_, HashMap<String, CacheEntry>> {
        self.inner
            .cache
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    fn cache_get(&self, token: &str) -> Option<Map<String, Value>> {
        if self.inner.options.cache_ttl_seconds <= 0 {
            return None;
        }
        let mut cache = self.cache();
        let (claims, expires_at): &CacheEntry = cache.get(token)?;
        if (self.inner.options.clock)() >= *expires_at {
            cache.remove(token);
            return None;
        }
        Some(claims.clone())
    }

    fn cache_set(&self, token: &str, claims: &Map<String, Value>) {
        let ttl: i64 = self.inner.options.cache_ttl_seconds;
        if ttl <= 0 {
            return;
        }
        #[expect(
            clippy::cast_precision_loss,
            reason = "a TTL is far below 2**52 seconds"
        )]
        let expires_at: f64 = (self.inner.options.clock)() + ttl as f64;
        self.cache()
            .insert(token.to_owned(), (claims.clone(), expires_at));
    }

    fn check_audience(&self, claims: &Map<String, Value>) -> Result<(), AppError> {
        let audiences: &[String] = &self.inner.options.audiences;
        if audiences.is_empty() {
            return Ok(());
        }
        let named: bool = INTROSPECTION_AUDIENCE_CLAIMS
            .iter()
            .filter_map(|key| claims.get(*key))
            .flat_map(|value| match value {
                Value::String(text) => vec![text.as_str()],
                Value::Array(items) => items.iter().filter_map(Value::as_str).collect(),
                _ => Vec::new(),
            })
            .any(|name| audiences.iter().any(|audience| audience == name));
        if named {
            Ok(())
        } else {
            Err(unauthorized("Token was not issued to this service"))
        }
    }

    /// The claims the upstream returns for `token`, from the cache within
    /// the TTL.
    ///
    /// A `200` whose audience passes is cached and returned; one that
    /// fails the audience check is never cached.
    ///
    /// # Errors
    ///
    /// `401 UNAUTHORIZED` when the upstream is unreachable, answers `401` /
    /// `403` (the token also leaves the cache) or any other non-`200`, or
    /// answers for a token issued to another client. `500` when a `200`
    /// carries no JSON object (D11).
    pub async fn fetch_userinfo(&self, token: &str) -> Result<Map<String, Value>, AppError> {
        if let Some(claims) = self.cache_get(token) {
            return Ok(claims);
        }
        let url: String = self.inner.userinfo_url.resolve();
        let response: HttpResponse = self
            .inner
            .client
            .get(
                &url,
                RequestOptions {
                    headers: vec![("Authorization".to_owned(), format!("Bearer {token}"))],
                    ..RequestOptions::default()
                },
            )
            .await
            .map_err(|error: HttpClientError| match error {
                HttpClientError::InvalidUrl(_) | HttpClientError::InvalidHeader(_) => {
                    tracing::error!(error = %error, "cannot call the userinfo endpoint");
                    AppError::default()
                }
                _ => unauthorized("Could not reach the authentication provider"),
            })?;
        if matches!(response.status, 401 | 403) {
            self.cache().remove(token);
            return Err(unauthorized("Invalid or expired token"));
        }
        if response.status != 200 {
            return Err(unauthorized("Invalid or expired token"));
        }
        let claims: Map<String, Value> = response.json().map_err(|error: serde_json::Error| {
            tracing::error!(error = %error, "the userinfo endpoint answered no JSON object");
            AppError::default()
        })?;
        self.check_audience(&claims)?;
        self.cache_set(token, &claims);
        Ok(claims)
    }

    /// The validated claims of the request's bearer: Python's
    /// `get_claims`.
    ///
    /// # Errors
    ///
    /// `401` when no bearer was sent or it does not validate (see
    /// [`fetch_userinfo`](Self::fetch_userinfo)); `403 FORBIDDEN` when
    /// [`IntrospectionOptions::required_app`] is not in the app claim;
    /// `500` when that claim is a number or `true`, as Python's `in`
    /// raises on them.
    pub async fn claims(&self, parts: &Parts) -> Result<Map<String, Value>, AppError> {
        let token: String =
            bearer_credentials(parts).ok_or_else(|| unauthorized("Authentication required"))?;
        let claims: Map<String, Value> = self.fetch_userinfo(&token).await?;
        if let Some(required) = &self.inner.options.required_app
            && !app_granted(claims.get(&self.inner.options.app_claim), required)?
        {
            return Err(ForbiddenException {
                message: Some("Application access is not granted for this user".to_owned()),
                ..ForbiddenException::default()
            }
            .into());
        }
        Ok(claims)
    }

    /// The subject claim of the request's bearer as a UUID: Python's
    /// `get_user_id`. The claim is read as Python's `UUID(str(value))`.
    ///
    /// # Errors
    ///
    /// As [`claims`](Self::claims), plus `401 UNAUTHORIZED` when the
    /// subject claim is absent or no UUID.
    pub async fn user_id(&self, parts: &Parts) -> Result<Uuid, AppError> {
        let claims: Map<String, Value> = self.claims(parts).await?;
        claims
            .get(&self.inner.options.subject_claim)
            .and_then(|subject| parse_uuid(&str_value(subject)))
            .ok_or_else(|| unauthorized("Token is missing a valid subject claim"))
    }
}

/// Whether the app claim grants `required`: Python's
/// `required_app in (claims.get(app_claim) or [])`.
///
/// A list holds it as an element and an object as a key. A string is one
/// application name and must equal it, where Python's `in` tests a
/// substring (D11). A falsy value grants nothing.
fn app_granted(claim: Option<&Value>, required: &str) -> Result<bool, AppError> {
    match claim {
        None | Some(Value::Null | Value::Bool(false)) => Ok(false),
        Some(Value::Array(items)) => Ok(items.iter().any(|item| item.as_str() == Some(required))),
        Some(Value::Object(entries)) => Ok(entries.contains_key(required)),
        Some(Value::String(text)) => Ok(text == required),
        Some(Value::Number(number)) if number.as_f64() == Some(0.0) => Ok(false),
        Some(other) => {
            tracing::error!(claim = %other, "the app claim is not a collection");
            Err(AppError::default())
        }
    }
}

fn unauthorized(message: &str) -> AppError {
    UnauthorizedException {
        message: Some(message.to_owned()),
        ..UnauthorizedException::default()
    }
    .into()
}

fn configured(parts: &Parts) -> Result<IntrospectionAuth, AppError> {
    parts
        .extensions
        .get::<IntrospectionAuth>()
        .cloned()
        .ok_or_else(|| missing_extension("IntrospectionAuth"))
}

/// The validated claims of the request's bearer, read with the
/// [`IntrospectionAuth`] of the request extensions: Python's
/// `Depends(auth.get_claims)`.
#[derive(Debug, Clone, PartialEq)]
pub struct IntrospectionClaims(pub Map<String, Value>);

impl<S: Send + Sync> FromRequestParts<S> for IntrospectionClaims {
    type Rejection = AppError;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Self::Rejection> {
        configured(parts)?.claims(parts).await.map(Self)
    }
}

/// The caller's subject id, read with the [`IntrospectionAuth`] of the
/// request extensions: Python's `Depends(auth.get_user_id)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IntrospectionUser(pub Uuid);

impl<S: Send + Sync> FromRequestParts<S> for IntrospectionUser {
    type Rejection = AppError;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Self::Rejection> {
        configured(parts)?.user_id(parts).await.map(Self)
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::app_granted;

    #[test]
    fn a_string_app_claim_is_one_name_not_a_substring() {
        assert!(app_granted(Some(&json!("admin")), "admin").unwrap());
        assert!(!app_granted(Some(&json!("superadmin")), "admin").unwrap());
    }

    #[test]
    fn the_app_claim_follows_python_membership() {
        assert!(app_granted(Some(&json!(["a", "admin"])), "admin").unwrap());
        assert!(app_granted(Some(&json!({"admin": 1})), "admin").unwrap());
        assert!(!app_granted(Some(&json!([1, "b"])), "admin").unwrap());
        for falsy in [
            json!(null),
            json!(false),
            json!(0),
            json!(0.0),
            json!(""),
            json!([]),
        ] {
            assert!(!app_granted(Some(&falsy), "admin").unwrap(), "{falsy}");
        }
        assert!(!app_granted(None, "admin").unwrap());
        for invalid in [json!(true), json!(3), json!(1.5)] {
            assert_eq!(
                app_granted(Some(&invalid), "admin")
                    .unwrap_err()
                    .status_code,
                500
            );
        }
    }
}
