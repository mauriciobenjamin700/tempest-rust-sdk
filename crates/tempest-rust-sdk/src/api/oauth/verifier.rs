//! Offline verification of access tokens signed by an OIDC realm: the
//! port of `tempest_fastapi_sdk.api.oidc_verifier`, behind the `oidc`
//! feature.
//!
//! A realm (Keycloak, Auth0, Okta, Entra) signs its access tokens with a
//! private key and publishes the public half as a JWK Set. The set is
//! fetched once and cached, so verifying a token costs no request per
//! login.
//!
//! What matters is the **taxonomy** of the failure:
//!
//! - not a JWT, `alg` outside the configured list, `kid` absent from the
//!   set, bad signature, `iss` or `exp`:
//!   [`OAuthTokenRejectedException`], `401`, never retry;
//! - `aud`/`azp` naming another client:
//!   [`OAuthTokenAudienceMismatchException`], `401`;
//! - key set unreachable, non-2xx or invalid:
//!   [`OAuthProviderUnavailableException`], `502`, retry later.
//!
//! Every refusal carries `details` `{"issuer", "reason"}`; past the header
//! checks, `reason` is the `PyJWT` exception name (`ExpiredSignatureError`).

use std::fmt;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{Map, Value};
use tokio::sync::Mutex;

use super::jws::{ClaimRules, Jwk, Jws, JwtError, SUPPORTED_ALGORITHMS, parse_jwk};
use super::{
    OAuthClientConfigError, OAuthProviderUnavailableException, assert_audience_with,
    default_http_client,
};
use crate::core::{Clock, monotonic_clock};
use crate::exceptions::{AppError, Details, OAuthTokenRejectedException};
use crate::http_client::{HttpClient, HttpResponse, RequestOptions};
use crate::python::is_truthy;

/// Claims every verified token must carry, whatever the caller configures.
///
/// `exp` matters most: `PyJWT` checks it only **when present**, so a token
/// without it would otherwise verify forever.
pub const ALWAYS_REQUIRED_CLAIMS: [&str; 3] = ["exp", "iss", "sub"];

/// The options of [`OidcTokenVerifier`]: Python's keyword arguments.
#[derive(Debug, Clone)]
pub struct OidcTokenVerifierOptions {
    /// The accepted `alg` values. `none` (any case) is dropped. Default
    /// `["RS256"]`.
    pub algorithms: Vec<String>,
    /// Claims that must be present, added to [`ALWAYS_REQUIRED_CLAIMS`].
    pub required_claims: Vec<String>,
    /// Seconds of tolerance on `exp`, `nbf` and `iat`. Default `0`.
    pub leeway: f64,
    /// Seconds a fetched key set is trusted. Default `300`.
    pub lifespan: f64,
    /// Seconds between two fetches, so a flood of tokens with an unknown
    /// `kid` cannot hammer the realm. Default `60`.
    pub min_refresh_interval: f64,
    /// The client that fetches the key set. Default: a dedicated one with
    /// a 10 s timeout and no circuit breaker.
    pub http_client: Option<HttpClient>,
}

impl Default for OidcTokenVerifierOptions {
    fn default() -> Self {
        Self {
            algorithms: vec!["RS256".to_owned()],
            required_claims: ALWAYS_REQUIRED_CLAIMS.map(str::to_owned).to_vec(),
            leeway: 0.0,
            lifespan: 300.0,
            min_refresh_interval: 60.0,
            http_client: None,
        }
    }
}

/// The cached key set and the fetch bookkeeping.
#[derive(Debug, Default)]
struct KeyCache {
    keys: Vec<(Value, Arc<Jwk>)>,
    fetched_at: Option<f64>,
    attempted_at: Option<f64>,
    last_failure: Option<String>,
}

impl KeyCache {
    fn get(&self, kid: &str) -> Option<Arc<Jwk>> {
        self.keys
            .iter()
            .find(|(id, _)| id.as_str() == Some(kid))
            .map(|(_, key)| Arc::clone(key))
    }
}

/// Verify access tokens against an OIDC realm's JWK Set: Python's
/// `OIDCTokenVerifier`.
///
/// ```
/// use tempest_rust_sdk::api::oauth::{OidcTokenVerifier, OidcTokenVerifierOptions};
///
/// let verifier = OidcTokenVerifier::new(
///     "https://idp.example.com/realms/main",
///     "https://idp.example.com/realms/main/protocol/openid-connect/certs",
///     OidcTokenVerifierOptions::default(),
/// )
/// .unwrap();
/// assert_eq!(verifier.algorithms(), ["RS256"]);
/// ```
pub struct OidcTokenVerifier {
    issuer: String,
    jwks_url: String,
    algorithms: Vec<String>,
    required_claims: Vec<String>,
    leeway: f64,
    lifespan: f64,
    min_refresh_interval: f64,
    http: HttpClient,
    cache: Mutex<KeyCache>,
    clock: Clock,
}

impl fmt::Debug for OidcTokenVerifier {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("OidcTokenVerifier")
            .field("issuer", &self.issuer)
            .field("jwks_url", &self.jwks_url)
            .field("algorithms", &self.algorithms)
            .field("required_claims", &self.required_claims)
            .finish_non_exhaustive()
    }
}

impl OidcTokenVerifier {
    /// A verifier of tokens from `issuer`, with keys from `jwks_url`.
    ///
    /// # Errors
    ///
    /// [`OAuthClientConfigError`] with Python's messages when no signing
    /// algorithm is left after dropping `none`, or `leeway`, `lifespan` or
    /// `min_refresh_interval` is negative; and when an algorithm is not one
    /// this crate verifies (`RS256`/`384`/`512`, `PS256`/`384`/`512`,
    /// `ES256`, `EdDSA`), or the HTTP client cannot start.
    pub fn new(
        issuer: impl Into<String>,
        jwks_url: impl Into<String>,
        options: OidcTokenVerifierOptions,
    ) -> Result<Self, OAuthClientConfigError> {
        let algorithms: Vec<String> = options
            .algorithms
            .into_iter()
            .filter(|alg| !alg.eq_ignore_ascii_case("none"))
            .collect();
        if algorithms.is_empty() {
            return Err(OAuthClientConfigError(
                "algorithms must name at least one signing algorithm".to_owned(),
            ));
        }
        if [
            options.leeway,
            options.lifespan,
            options.min_refresh_interval,
        ]
        .iter()
        .any(|value| *value < 0.0)
        {
            return Err(OAuthClientConfigError(
                "leeway, lifespan and min_refresh_interval must be >= 0".to_owned(),
            ));
        }
        if let Some(alg) = algorithms
            .iter()
            .find(|alg| !SUPPORTED_ALGORITHMS.contains(&alg.as_str()))
        {
            return Err(OAuthClientConfigError(format!(
                "unsupported algorithm {alg:?}: use one of {}",
                SUPPORTED_ALGORITHMS.join(", ")
            )));
        }
        let mut required_claims: Vec<String> = Vec::new();
        for claim in ALWAYS_REQUIRED_CLAIMS
            .iter()
            .map(|claim| (*claim).to_owned())
            .chain(options.required_claims)
        {
            if !required_claims.contains(&claim) {
                required_claims.push(claim);
            }
        }
        let http: HttpClient = match options.http_client {
            Some(client) => client,
            None => {
                default_http_client().map_err(|error| OAuthClientConfigError(error.to_string()))?
            }
        };
        Ok(Self {
            issuer: issuer.into(),
            jwks_url: jwks_url.into(),
            algorithms,
            required_claims,
            leeway: options.leeway,
            lifespan: options.lifespan,
            min_refresh_interval: options.min_refresh_interval,
            http,
            cache: Mutex::new(KeyCache::default()),
            clock: monotonic_clock(),
        })
    }

    /// The same verifier reading the cache's time from `clock` (seconds,
    /// monotonic) instead of the process clock.
    #[must_use]
    pub fn with_clock(mut self, clock: Clock) -> Self {
        self.clock = clock;
        self
    }

    /// The expected `iss`.
    pub fn issuer(&self) -> &str {
        &self.issuer
    }

    /// The JWK Set URL.
    pub fn jwks_url(&self) -> &str {
        &self.jwks_url
    }

    /// The accepted algorithms, `none` dropped.
    pub fn algorithms(&self) -> &[String] {
        &self.algorithms
    }

    /// The required claims: [`ALWAYS_REQUIRED_CLAIMS`] then the configured
    /// ones, without repeats.
    pub fn required_claims(&self) -> &[String] {
        &self.required_claims
    }

    /// Seconds of tolerance on `exp`, `nbf` and `iat`.
    pub fn leeway(&self) -> f64 {
        self.leeway
    }

    /// Seconds a fetched key set is trusted.
    pub fn lifespan(&self) -> f64 {
        self.lifespan
    }

    /// Minimum seconds between two fetches.
    pub fn min_refresh_interval(&self) -> f64 {
        self.min_refresh_interval
    }

    fn details(&self, reason: &str) -> Details {
        let mut details: Details = Details::new();
        details.insert("issuer".to_owned(), Value::from(self.issuer.clone()));
        details.insert("reason".to_owned(), Value::from(reason));
        details
    }

    fn rejected(&self, reason: &str) -> AppError {
        let mut error: AppError = OAuthTokenRejectedException::default().into();
        error.details = self.details(reason);
        error
    }

    fn unavailable(&self, reason: &str) -> AppError {
        let mut error: AppError = OAuthProviderUnavailableException::default().into();
        error.details = self.details(reason);
        error
    }

    /// Python's `_fetch_keys`: the usable signing keys of the set, by
    /// `kid`, or the reason the set is unusable.
    async fn fetch_keys(&self) -> Result<Vec<(Value, Arc<Jwk>)>, String> {
        let response: HttpResponse = self
            .http
            .get(
                &self.jwks_url,
                RequestOptions {
                    headers: vec![("Accept".to_owned(), "application/json".to_owned())],
                    ..RequestOptions::default()
                },
            )
            .await
            .map_err(|_| "unreachable".to_owned())?;
        if !(200..300).contains(&response.status) {
            return Err(format!("status {}", response.status));
        }
        let payload: Value = response.json().map_err(|_| "not json".to_owned())?;
        let entries: &Vec<Value> = payload
            .get("keys")
            .and_then(Value::as_array)
            .filter(|entries| entries.iter().all(Value::is_object))
            .ok_or_else(|| "not a jwk set".to_owned())?;
        let parsed: Vec<Jwk> = entries
            .iter()
            .filter_map(Value::as_object)
            .filter_map(parse_jwk)
            .collect();
        if parsed.is_empty() {
            return Err("no usable key".to_owned());
        }
        let mut keys: Vec<(Value, Arc<Jwk>)> = Vec::new();
        for key in parsed {
            let usable_kid: bool =
                is_truthy(&key.kid) && !key.kid.is_array() && !key.kid.is_object();
            let signing: bool =
                key.public_key_use.is_null() || key.public_key_use.as_str() == Some("sig");
            if !usable_kid || !signing {
                continue;
            }
            let kid: Value = key.kid.clone();
            match keys.iter_mut().find(|(id, _)| *id == kid) {
                Some(slot) => slot.1 = Arc::new(key),
                None => keys.push((kid, Arc::new(key))),
            }
        }
        if keys.is_empty() {
            return Err("no signing key".to_owned());
        }
        Ok(keys)
    }

    /// Python's `_signing_key`: the cached key, or one fetch when the set
    /// is stale or lacks `kid` and the cool-down is over.
    async fn signing_key(&self, kid: &str) -> Result<Arc<Jwk>, AppError> {
        let mut cache = self.cache.lock().await;
        let now: f64 = (self.clock)();
        let fresh: bool = cache
            .fetched_at
            .is_some_and(|fetched| now - fetched < self.lifespan);
        if fresh && let Some(key) = cache.get(kid) {
            return Ok(key);
        }
        let cooling: bool = cache
            .attempted_at
            .is_some_and(|attempted| now - attempted < self.min_refresh_interval);
        if !cooling {
            cache.attempted_at = Some(now);
            match self.fetch_keys().await {
                Ok(keys) => {
                    cache.keys = keys;
                    cache.fetched_at = Some(now);
                    cache.last_failure = None;
                }
                Err(reason) => {
                    let error: AppError = self.unavailable(&reason);
                    cache.last_failure = Some(reason);
                    return Err(error);
                }
            }
        } else if let Some(reason) = &cache.last_failure {
            return Err(self.unavailable(reason));
        }
        cache.get(kid).ok_or_else(|| self.rejected("unknown kid"))
    }

    /// Verify `token` and return its claims: Python's `verify`.
    ///
    /// The signature, `iss`, `exp`/`nbf`/`iat` (with `leeway`) and the
    /// required claims are checked offline; then one of `aud`, `azp` or
    /// `client_id` must be one of `accepted_audiences` (Keycloak names the
    /// client in `azp`).
    ///
    /// # Errors
    ///
    /// [`OAuthTokenRejectedException`] (`401`) for a token that is not
    /// valid, [`OAuthTokenAudienceMismatchException`](crate::OAuthTokenAudienceMismatchException)
    /// (`401`) for one minted for another client,
    /// [`OAuthAudienceUnverifiableException`](crate::OAuthAudienceUnverifiableException)
    /// (`500`) when `accepted_audiences` has no non-empty id, and
    /// [`OAuthProviderUnavailableException`] (`502`) when the key set
    /// cannot be read.
    pub async fn verify(
        &self,
        token: &str,
        accepted_audiences: &[&str],
    ) -> Result<Map<String, Value>, AppError> {
        let jws: Jws = Jws::load(token).map_err(|_| self.rejected("malformed"))?;
        let alg: &str = match jws.header.get("alg").and_then(Value::as_str) {
            Some(alg) if self.algorithms.iter().any(|accepted| accepted == alg) => alg,
            _ => return Err(self.rejected("algorithm")),
        };
        let kid: &str = match jws.header.get("kid").and_then(Value::as_str) {
            Some(kid) if !kid.is_empty() => kid,
            _ => return Err(self.rejected("no kid")),
        };
        let key: Arc<Jwk> = self.signing_key(kid).await?;
        let claims: Map<String, Value> = self
            .decode(&jws, alg, &key)
            .map_err(|error| self.rejected(error.name()))?;
        assert_audience_with(&claims, accepted_audiences, &self.details("audience"))?;
        Ok(claims)
    }

    /// `PyJWT.decode` with the key in hand: detached payloads refused,
    /// signature, then claims.
    fn decode(&self, jws: &Jws, alg: &str, key: &Jwk) -> Result<Map<String, Value>, JwtError> {
        if jws.header.get("b64") == Some(&Value::Bool(false)) {
            let listed: bool = jws
                .header
                .get("crit")
                .and_then(Value::as_array)
                .is_some_and(|crit| crit.iter().any(|name| name == "b64"));
            return Err(if listed {
                JwtError::Decode
            } else {
                JwtError::InvalidToken
            });
        }
        key.verify(alg, jws.signing_input.as_bytes(), &jws.signature)?;
        let now: f64 = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0.0, |elapsed| elapsed.as_secs_f64());
        ClaimRules {
            required: &self.required_claims,
            issuer: &self.issuer,
            leeway: self.leeway,
            now,
        }
        .validate(&jws.payload)
    }
}
