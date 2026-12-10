//! `OAuth2` / OIDC clients for social login: the port of
//! `tempest_fastapi_sdk.api.oauth`, behind the `api` and `http` features.
//!
//! Three clients: [`GoogleOAuthClient`], [`GitHubOAuthClient`] and the
//! generic [`OidcProvider`]. They cover the `OAuth2` dance only (authorize
//! URL, code exchange, user lookup, audience check of a presented token);
//! turning the [`OAuthUser`] into a session is
//! `UserAuthService::login_with_oauth`, and the routes are in
//! `make_auth_router`.
//!
//! The provider calls go through the SDK's [`HttpClient`]: give each client
//! the endpoints it should call when they are not the provider's public
//! ones (a staging realm, a test server).
//!
//! With the `oidc` feature, [`OidcTokenVerifier`] checks an access token
//! offline against the realm's JWK Set, and [`OidcProvider`] uses it in
//! place of the userinfo and introspection round-trips.

#[cfg(feature = "oidc")]
mod jws;
mod providers;
#[cfg(feature = "oidc")]
mod verifier;

pub use providers::{
    GITHUB_API_URL, GITHUB_AUTHORIZE_URL, GITHUB_TOKEN_URL, GOOGLE_AUTHORIZE_URL, GOOGLE_TOKEN_URL,
    GOOGLE_TOKENINFO_URL, GOOGLE_USERINFO_URL, GitHubEndpoints, GitHubOAuthClient, GoogleEndpoints,
    GoogleOAuthClient, OidcProvider, OidcProviderOptions,
};
#[cfg(feature = "oidc")]
pub use verifier::{ALWAYS_REQUIRED_CLAIMS, OidcTokenVerifier, OidcTokenVerifierOptions};

use std::fmt;

use serde_json::{Map, Value};

pub use crate::api::csrf::generate_csrf_token as generate_oauth_state;
use crate::core::BoxFuture;
use crate::exceptions::{
    AppError, AppException, Details, OAuthAudienceUnverifiableException,
    OAuthTokenAudienceMismatchException,
};
use crate::http_client::{HttpClient, HttpClientConfigError, HttpClientOptions};
use crate::python::{is_truthy, str_value};

/// Random bytes of the `state` the bundled router draws:
/// `generate_oauth_state()`'s default.
pub const OAUTH_STATE_BYTES: usize = 32;

/// 502: an OAuth exchange failed at the provider: Python's `OAuthError`.
///
/// The token exchange or the userinfo call answered an error status, or an
/// introspection endpoint refused this service's client credentials. The
/// message names the call and the status; `details` carries the provider's
/// body or the status.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct OAuthError {
    /// The message. `None` keeps [`OAuthError::MESSAGE`].
    pub message: Option<String>,
    /// Sent as `details`.
    pub details: Details,
}

impl fmt::Display for OAuthError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.message.as_deref().unwrap_or(Self::MESSAGE))
    }
}

impl std::error::Error for OAuthError {}

impl AppException for OAuthError {
    const STATUS_CODE: u16 = 502;
    const CODE: &'static str = "OAUTH_ERROR";
    const MESSAGE: &'static str = "Internal server error";
    const SUMMARY: &'static str = "Raised when an OAuth exchange fails — wraps the IdP message.";

    fn message(&self) -> String {
        self.message
            .clone()
            .unwrap_or_else(|| Self::MESSAGE.to_owned())
    }

    fn details(&self) -> Details {
        self.details.clone()
    }
}

/// 502: the provider cannot answer whether a token is valid.
///
/// Unreachable, an error status, or a body that is not a usable
/// introspection response: retrying later can work, unlike a token signed
/// by nobody ([`OAuthTokenRejectedException`](crate::OAuthTokenRejectedException), `401`).
#[derive(Debug, Clone, Default, PartialEq, Eq, crate::AppException)]
#[app_exception(
    status = 502,
    code = "OAUTH_PROVIDER_UNAVAILABLE",
    message = "The identity provider could not be reached",
    summary = "Raised when the IdP cannot answer whether a token is valid."
)]
pub struct OAuthProviderUnavailableException {
    /// The provider key.
    pub provider: String,
    /// Which part of the call failed (`unreachable`, `status 503`,
    /// `not json`).
    pub reason: String,
}

/// The identity every provider resolves to: Python's `OAuthUser`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct OAuthUser {
    /// Provider key (`google`, `github`, `oidc:auth0`).
    pub provider: String,
    /// Stable per-provider user id.
    pub subject: String,
    /// The e-mail the provider returned. Not necessarily verified.
    pub email: Option<String>,
    /// Whether the provider states it verified `email`. `None` means it
    /// said nothing, which is not `Some(true)`.
    pub email_verified: Option<bool>,
    /// Display name.
    pub name: Option<String>,
    /// Avatar URL.
    pub picture: Option<String>,
    /// The provider's payload, for custom claims.
    pub raw: Map<String, Value>,
}

/// What the token endpoint answered: Python's `OAuthTokens`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct OAuthTokens {
    /// Bearer token for the provider's APIs.
    pub access_token: String,
    /// Usually `Bearer`.
    pub token_type: String,
    /// Refresh token, with offline access.
    pub refresh_token: Option<String>,
    /// OIDC ID token.
    pub id_token: Option<String>,
    /// Lifetime of `access_token`, in seconds.
    pub expires_in: Option<i64>,
    /// Space-separated granted scopes.
    pub scope: Option<String>,
    /// The whole token-endpoint answer.
    pub raw: Map<String, Value>,
}

impl OAuthTokens {
    /// A token the client already holds (`POST /oauth/{provider}/token`).
    #[must_use]
    pub fn presented(access_token: &str, token_type: &str) -> Self {
        Self {
            access_token: access_token.to_owned(),
            token_type: token_type.to_owned(),
            ..Self::default()
        }
    }
}

/// The calls the bundled router makes on a provider: Python's
/// `OAuthClient` protocol.
///
/// Every client of this module implements it, and so can a provider the
/// SDK does not ship or a test double: the router resolves
/// `/auth/oauth/{provider}/…` against the map the application registered.
pub trait OAuthClient: Send + Sync {
    /// Key this client answers to, stored on every linked-identity row.
    fn provider_name(&self) -> &str;

    /// The provider's authorize URL for `state`, with `extra` query
    /// parameters merged over the standard ones.
    fn build_authorize_url(&self, state: &str, extra: &[(&str, &str)]) -> String;

    /// Swap an authorization code for tokens.
    ///
    /// # Errors
    ///
    /// [`OAuthError`] (`502`) when the provider refuses the exchange.
    fn exchange_code<'a>(&'a self, code: &'a str) -> BoxFuture<'a, Result<OAuthTokens, AppError>>;

    /// Resolve tokens to a normalized identity.
    ///
    /// # Errors
    ///
    /// [`OAuthError`] (`502`) when the provider refuses the token.
    fn fetch_user<'a>(
        &'a self,
        tokens: &'a OAuthTokens,
    ) -> BoxFuture<'a, Result<OAuthUser, AppError>>;

    /// The audience check of the token-in-hand route: Python's
    /// `isinstance(client, OAuthAudienceVerifier)`. `None` (the default)
    /// makes the route answer `501 OAUTH_AUDIENCE_UNVERIFIABLE`.
    fn audience_verifier(&self) -> Option<&dyn OAuthAudienceVerifier> {
        None
    }
}

/// Asks who a presented token was issued to: Python's
/// `OAuthAudienceVerifier` protocol.
///
/// Kept apart from [`OAuthClient`]: the redirect flow exchanges a code this
/// service asked for and never needs it.
pub trait OAuthAudienceVerifier: Send + Sync {
    /// Assert the token was issued to this application.
    ///
    /// # Errors
    ///
    /// `401 OAUTH_TOKEN_AUDIENCE_MISMATCH`, `401 OAUTH_TOKEN_REJECTED`,
    /// `501 OAUTH_AUDIENCE_UNVERIFIABLE`, or a `502` of the provider.
    fn verify_token_audience<'a>(
        &'a self,
        tokens: &'a OAuthTokens,
    ) -> BoxFuture<'a, Result<(), AppError>>;
}

/// The constructor arguments every bundled client shares.
#[derive(Debug, Clone, Default)]
pub struct OAuthClientOptions {
    /// The application's client id at the provider.
    pub client_id: String,
    /// The matching secret.
    pub client_secret: String,
    /// The callback URL registered with the provider, byte for byte.
    pub redirect_uri: String,
    /// Scopes to request. `None`: the provider's defaults.
    pub scopes: Option<Vec<String>>,
    /// A shared client. `None`: a dedicated one, 10 s timeout, no breaker.
    pub http_client: Option<HttpClient>,
    /// Other client ids of the same application (the Android and iOS
    /// apps) whose tokens the token-in-hand route accepts. Every entry is
    /// an application allowed to log people in.
    pub extra_audiences: Vec<String>,
}

#[cfg(feature = "settings")]
impl From<crate::settings::GoogleOAuthKwargs> for OAuthClientOptions {
    fn from(kwargs: crate::settings::GoogleOAuthKwargs) -> Self {
        Self {
            client_id: kwargs.client_id,
            client_secret: kwargs.client_secret,
            redirect_uri: kwargs.redirect_uri,
            extra_audiences: kwargs.extra_audiences,
            ..Self::default()
        }
    }
}

#[cfg(feature = "settings")]
impl From<crate::settings::GitHubOAuthKwargs> for OAuthClientOptions {
    fn from(kwargs: crate::settings::GitHubOAuthKwargs) -> Self {
        Self {
            client_id: kwargs.client_id,
            client_secret: kwargs.client_secret,
            redirect_uri: kwargs.redirect_uri,
            ..Self::default()
        }
    }
}

/// A client could not be built: Python's `ValueError` of `OIDCProvider`,
/// or the HTTP client's configuration error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OAuthClientConfigError(pub String);

impl fmt::Display for OAuthClientConfigError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for OAuthClientConfigError {}

impl From<HttpClientConfigError> for OAuthClientConfigError {
    fn from(error: HttpClientConfigError) -> Self {
        Self(error.0)
    }
}

/// The dedicated client Python builds: `HTTPClient(timeout=10.0,
/// failure_threshold=0)`.
fn default_http_client() -> Result<HttpClient, HttpClientConfigError> {
    HttpClient::new(HttpClientOptions {
        timeout: 10.0,
        failure_threshold: 0,
        ..HttpClientOptions::default()
    })
}

/// Python's `_as_bool`: an OIDC boolean claim that may come as a string.
/// Anything unrecognized is `None` (the provider did not say), never
/// `Some(false)`.
fn as_bool(value: Option<&Value>) -> Option<bool> {
    match value? {
        Value::Bool(flag) => Some(*flag),
        Value::String(text) => match text.trim().to_lowercase().as_str() {
            "true" | "1" | "yes" => Some(true),
            "false" | "0" | "no" => Some(false),
            _ => None,
        },
        _ => None,
    }
}

/// Python's `_assert_audience`: accept when one of `aud`, `azp` or
/// `client_id` is one of `accepted`.
///
/// Keycloak puts the resource in `aud` and the client in `azp`, so `aud`
/// alone would refuse every legitimate token.
fn assert_audience(
    payload: &Map<String, Value>,
    accepted: &[&str],
    provider: &str,
) -> Result<(), AppError> {
    let mut details: Details = Details::new();
    details.insert("provider".to_owned(), Value::from(provider));
    assert_audience_with(payload, accepted, &details)
}

/// [`assert_audience`] with the `details` the refusal carries (`reason`
/// is added when no client id is configured): the provider for the
/// tokeninfo and introspection paths, the issuer for the verifier.
fn assert_audience_with(
    payload: &Map<String, Value>,
    accepted: &[&str],
    details: &Details,
) -> Result<(), AppError> {
    let accepted: Vec<&str> = accepted
        .iter()
        .copied()
        .filter(|id| !id.is_empty())
        .collect();
    if accepted.is_empty() {
        let mut error: AppError = OAuthAudienceUnverifiableException::default().into();
        error.details.clone_from(details);
        error
            .details
            .insert("reason".to_owned(), Value::from("no client id"));
        return Err(error);
    }
    let mut audiences: Vec<String> = Vec::new();
    for key in ["aud", "azp", "client_id"] {
        match payload.get(key) {
            Some(Value::Array(items)) => audiences.extend(items.iter().map(str_value)),
            Some(value) if is_truthy(value) => audiences.push(str_value(value)),
            _ => {}
        }
    }
    if audiences
        .iter()
        .any(|audience| accepted.contains(&audience.as_str()))
    {
        return Ok(());
    }
    let mut error: AppError = OAuthTokenAudienceMismatchException::default().into();
    error.details.clone_from(details);
    Err(error)
}

/// A text claim: a string as is, anything else as Python's `str()`.
fn claim_text(payload: &Map<String, Value>, key: &str) -> Option<String> {
    match payload.get(key)? {
        Value::Null => None,
        Value::String(text) => Some(text.clone()),
        other => Some(str_value(other)),
    }
}

/// Python's `payload.get(a) or payload.get(b)` over text claims.
fn first_truthy(payload: &Map<String, Value>, keys: &[&str]) -> Option<String> {
    let mut last: Option<String> = None;
    for key in keys {
        let value: Option<&Value> = payload.get(*key);
        if value.is_some_and(is_truthy) {
            return claim_text(payload, key);
        }
        last = claim_text(payload, key);
    }
    last
}

/// The `500` of a call Python leaves unhandled (`KeyError`, an `httpx`
/// transport error, a body that is not JSON): logged, never sent.
fn unhandled(provider: &str, what: &str) -> AppError {
    tracing::error!(provider, "OAuth {what}");
    AppError::default()
}

/// Python's `str(payload[key])`: the subject claim, which must be there.
fn required_subject(
    payload: &Map<String, Value>,
    keys: &[&str],
    provider: &str,
) -> Result<String, AppError> {
    for key in keys {
        match payload.get(*key) {
            Some(value) if is_truthy(value) || keys.len() == 1 => return Ok(str_value(value)),
            _ => {}
        }
    }
    keys.last()
        .and_then(|key| payload.get(*key))
        .map(str_value)
        .ok_or_else(|| unhandled(provider, "profile has no subject"))
}

#[cfg(test)]
mod tests {
    use serde_json::{Map, Value, json};

    use super::{as_bool, assert_audience, claim_text, first_truthy, required_subject};

    fn object(value: &Value) -> Map<String, Value> {
        value.as_object().expect("object").clone()
    }

    #[test]
    fn a_string_flag_is_parsed_and_an_unknown_one_is_unstated() {
        assert_eq!(as_bool(Some(&json!(" TRUE "))), Some(true));
        assert_eq!(as_bool(Some(&json!("no"))), Some(false));
        assert_eq!(as_bool(Some(&json!("maybe"))), None);
        assert_eq!(as_bool(Some(&json!(1))), None);
        assert_eq!(as_bool(None), None);
    }

    #[test]
    fn the_audience_matches_on_any_of_the_three_claims() {
        assert!(assert_audience(&object(&json!({"aud": ["x", "app"]})), &["app"], "p").is_ok());
        assert!(assert_audience(&object(&json!({"azp": "app"})), &["", "app"], "p").is_ok());
        let wrong = assert_audience(&object(&json!({"aud": "other"})), &["app"], "p");
        assert_eq!(
            wrong.expect_err("refused").code,
            "OAUTH_TOKEN_AUDIENCE_MISMATCH"
        );
        let none = assert_audience(&object(&json!({"aud": "app"})), &[""], "p");
        assert_eq!(none.expect_err("refused").status_code, 501);
    }

    #[test]
    fn subjects_and_names_read_like_python() {
        let payload: Map<String, Value> = object(&json!({"sub": "", "id": 7, "login": "ana"}));
        assert_eq!(
            required_subject(&payload, &["sub", "id"], "p").expect("id"),
            "7"
        );
        assert_eq!(required_subject(&payload, &["sub"], "p").expect("sub"), "");
        assert!(required_subject(&payload, &["missing"], "p").is_err());
        assert_eq!(
            first_truthy(&payload, &["name", "login"]).as_deref(),
            Some("ana")
        );
        assert_eq!(
            first_truthy(&object(&json!({"name": ""})), &["name", "login"]),
            None
        );
    }

    #[test]
    fn a_text_claim_that_is_not_a_string_is_its_python_str() {
        let payload: Map<String, Value> =
            object(&json!({"email": 42, "name": true, "picture": null}));
        assert_eq!(claim_text(&payload, "email").as_deref(), Some("42"));
        assert_eq!(claim_text(&payload, "name").as_deref(), Some("True"));
        assert_eq!(claim_text(&payload, "picture"), None);
    }
}
