//! Firebase ID token verification: the port of
//! `tempest_fastapi_sdk.auth.firebase`, behind the `firebase` feature.
//!
//! A client signs in with Firebase and sends its **ID token**; the service
//! only proves the token is genuine and reads who the caller is. Python
//! hands that to `firebase_admin.auth.verify_id_token`; here the same
//! checks run locally (D48): the RS256 signature against Google's public
//! keys, fetched from [`FIREBASE_JWKS_URL`] and cached for the response's
//! `max-age`, then `aud` (the project), `iss`
//! (`https://securetoken.google.com/<project>`), `sub`, `iat` and `exp`.
//!
//! The configuration travels as a request extension (D15). Extract
//! [`FirebaseIdentity`] (Python's `get_identity`), `Option<FirebaseIdentity>`
//! (`get_optional_identity`), [`FirebaseUid`] (`get_uid`) or, through a
//! [`FirebaseUserResolver`], [`FirebaseUser`] (`get_user`) and
//! `Option<FirebaseUser>` (`get_optional_user`).
//!
//! ```
//! use axum::{Extension, Json, Router, routing::get};
//! use tempest_rust_sdk::auth::firebase::{FirebaseAuth, FirebaseIdentity, FirebaseOptions};
//!
//! async fn me(identity: FirebaseIdentity) -> Json<FirebaseIdentity> {
//!     Json(identity)
//! }
//!
//! # fn build() -> Result<(), Box<dyn std::error::Error>> {
//! let auth: FirebaseAuth = FirebaseAuth::new(FirebaseOptions {
//!     project_id: Some("my-project".to_owned()),
//!     ..FirebaseOptions::default()
//! })?;
//! let app: Router = Router::new().route("/me", get(me)).layer(Extension(auth));
//! # Ok(())
//! # }
//! # build().unwrap();
//! ```

use std::fmt;
use std::future::Future;
use std::num::NonZeroU32;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};

use axum::extract::{FromRequestParts, OptionalFromRequestParts};
use axum::http::header::CACHE_CONTROL;
use axum::http::request::Parts;
use rsa::pkcs1v15::{Signature, VerifyingKey};
use rsa::signature::Verifier;
use rsa::{BoxedUint, PublicKey as RsaPublicKey};
use serde::Serialize;
use serde_json::{Map, Value};
use sha2::Sha256;

use super::bearer::bearer_credentials;
use crate::core::{BoxFuture, Clock, unix_clock};
use crate::encoding::decode_base64_lenient;
use crate::exceptions::{
    AppError, IntegrationDisabledException, UnauthorizedException, missing_extension,
};
use crate::http_client::{
    HttpClient, HttpClientConfigError, HttpClientOptions, HttpResponse, RequestOptions,
};
use crate::python::{is_truthy, str_value};
use crate::retry::RetryPolicy;

/// Google's JWKS of the keys that sign Firebase ID tokens.
///
/// Python's `firebase_admin` reads the X.509 form of the same keys
/// (`https://www.googleapis.com/robot/v1/metadata/x509/securetoken@system.gserviceaccount.com`);
/// the JWKS spares an X.509 parser (D48).
pub const FIREBASE_JWKS_URL: &str =
    "https://www.googleapis.com/service_accounts/v1/jwk/securetoken@system.gserviceaccount.com";

/// Prefix of a Firebase ID token's `iss`; the project id follows.
///
/// Ported from `firebase_admin._token_gen.ID_TOKEN_ISSUER_PREFIX`.
pub const FIREBASE_ID_TOKEN_ISSUER_PREFIX: &str = "https://securetoken.google.com/";

/// Largest `clock_skew_seconds` `firebase_admin` accepts.
pub const FIREBASE_MAX_CLOCK_SKEW_SECONDS: u32 = 60;

/// Longest `sub` (in characters) of an ID token, as `firebase_admin`
/// checks it.
pub const FIREBASE_MAX_SUBJECT_CHARS: usize = 128;

/// The integration name of the `503` a disabled [`FirebaseAuth`] answers.
pub const FIREBASE_INTEGRATION: &str = "firebase";

const RSA_MAX_BITS: usize = 16_384;

/// 401: the request carries no `Authorization: Bearer` header.
#[derive(Debug, Clone, Default, PartialEq, Eq, crate::AppException)]
#[app_exception(
    parent = UnauthorizedException,
    code = "FIREBASE_TOKEN_MISSING",
    message = "Authentication required",
    summary = "Raised when a request carries no `Authorization: Bearer` header."
)]
pub struct FirebaseTokenMissingError;

/// 401: the ID token is malformed or fails verification.
#[derive(Debug, Clone, Default, PartialEq, Eq, crate::AppException)]
#[app_exception(
    parent = UnauthorizedException,
    code = "FIREBASE_TOKEN_INVALID",
    message = "Invalid Firebase ID token",
    summary = "Raised when the ID token is malformed or fails verification."
)]
pub struct FirebaseTokenInvalidError {
    /// The Firebase uid, when the token verified but no local user is
    /// linked to it.
    pub uid: Option<String>,
}

/// 401: the ID token's `exp` is past.
#[derive(Debug, Clone, Default, PartialEq, Eq, crate::AppException)]
#[app_exception(
    parent = UnauthorizedException,
    code = "FIREBASE_TOKEN_EXPIRED",
    message = "Firebase ID token expired",
    summary = "Raised when the ID token's `exp` claim is in the past."
)]
pub struct FirebaseTokenExpiredError;

/// 401: Google's public keys could not be fetched, so the token can be
/// neither accepted nor refused.
#[derive(Debug, Clone, Default, PartialEq, Eq, crate::AppException)]
#[app_exception(
    parent = UnauthorizedException,
    code = "FIREBASE_UNAVAILABLE",
    message = "Could not reach the Firebase certificate endpoint",
    summary = "Raised when Google's public certificates cannot be fetched."
)]
pub struct FirebaseUnavailableError;

/// The configuration cannot build a [`FirebaseAuth`]: a construction
/// failure, never a request one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FirebaseCredentialError(pub String);

impl fmt::Display for FirebaseCredentialError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for FirebaseCredentialError {}

impl From<HttpClientConfigError> for FirebaseCredentialError {
    fn from(error: HttpClientConfigError) -> Self {
        Self(error.to_string())
    }
}

/// The keyword arguments of Python's `FirebaseAuth`, plus where the keys
/// come from and the clock.
///
/// The project id is the first of [`project_id`](Self::project_id), the
/// `project_id` of the service account
/// ([`credentials_json`](Self::credentials_json), then
/// [`credentials_path`](Self::credentials_path)), and the
/// `GOOGLE_CLOUD_PROJECT` / `GCLOUD_PROJECT` variables. The service
/// account is only read for it: verification needs no private key.
#[derive(Clone)]
pub struct FirebaseOptions {
    /// The Firebase project id.
    pub project_id: Option<String>,
    /// The service-account JSON itself. Wins over
    /// [`credentials_path`](Self::credentials_path).
    pub credentials_json: Option<String>,
    /// A service-account JSON file.
    pub credentials_path: Option<PathBuf>,
    /// Seconds of tolerance on `iat` and `exp`, `0..=60`.
    pub clock_skew_seconds: u32,
    /// `false` builds the authenticator of an integration switched off by
    /// `FIREBASE_ENABLED=false`: nothing is read, and every extractor
    /// answers `503 INTEGRATION_DISABLED`.
    pub enabled: bool,
    /// The JWKS endpoint. Defaults to [`FIREBASE_JWKS_URL`].
    pub certs_url: String,
    /// Seconds the key fetch may take (`firebase_admin`'s `httpTimeout`).
    pub timeout: f64,
    /// A client to fetch the keys with, in place of the one built from
    /// [`timeout`](Self::timeout) (one attempt, no breaker, no request id).
    pub http_client: Option<HttpClient>,
    /// Unix seconds, read for `iat`, `exp` and the key cache.
    pub clock: Clock,
}

impl Default for FirebaseOptions {
    fn default() -> Self {
        Self {
            project_id: None,
            credentials_json: None,
            credentials_path: None,
            clock_skew_seconds: 0,
            enabled: true,
            certs_url: FIREBASE_JWKS_URL.to_owned(),
            timeout: 120.0,
            http_client: None,
            clock: unix_clock(),
        }
    }
}

impl fmt::Debug for FirebaseOptions {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("FirebaseOptions")
            .field("project_id", &self.project_id)
            .field("credentials_path", &self.credentials_path)
            .field("clock_skew_seconds", &self.clock_skew_seconds)
            .field("enabled", &self.enabled)
            .field("certs_url", &self.certs_url)
            .field("timeout", &self.timeout)
            .finish_non_exhaustive()
    }
}

/// The verified caller, as handlers see it.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct FirebaseIdentity {
    /// The Firebase user id (the token's `sub`).
    pub uid: String,
    /// The e-mail on the token, when the provider gave one.
    pub email: Option<String>,
    /// Whether Firebase considers that e-mail verified.
    pub email_verified: bool,
    /// The phone number, for phone sign-in.
    pub phone_number: Option<String>,
    /// `firebase.sign_in_provider` (`password`, `google.com`, `phone`, …),
    /// empty when absent.
    pub provider: String,
    /// Every claim of the token, custom claims included.
    pub claims: Map<String, Value>,
}

impl FirebaseIdentity {
    /// The identity of verified claims: Python's `from_claims`, read with
    /// Python's truthiness and `str()`. `uid` comes first, then `sub`.
    ///
    /// # Errors
    ///
    /// `401 FIREBASE_TOKEN_INVALID` when neither `uid` nor `sub` is set.
    pub fn from_claims(claims: &Map<String, Value>) -> Result<Self, AppError> {
        let present = |key: &str| -> Option<String> {
            claims
                .get(key)
                .filter(|value| is_truthy(value))
                .map(str_value)
        };
        let uid: String = present("uid").or_else(|| present("sub")).ok_or_else(|| {
            let mut error: AppError = FirebaseTokenInvalidError::default().into();
            "Firebase ID token is missing a subject claim".clone_into(&mut error.message);
            error
        })?;
        let provider: String = match claims.get("firebase") {
            Some(Value::Object(firebase)) => firebase
                .get("sign_in_provider")
                .filter(|value| is_truthy(value))
                .map(str_value)
                .unwrap_or_default(),
            _ => String::new(),
        };
        Ok(Self {
            uid,
            email: present("email"),
            email_verified: claims.get("email_verified").is_some_and(is_truthy),
            phone_number: present("phone_number"),
            provider,
            claims: claims.clone(),
        })
    }
}

struct CachedKeys {
    keys: Vec<(String, RsaPublicKey)>,
    expires_at: f64,
}

struct Inner {
    project_id: String,
    options: FirebaseOptions,
    client: Option<HttpClient>,
    keys: Mutex<Option<CachedKeys>>,
}

/// Verifies Firebase ID tokens. Cheap to clone; clones share the key
/// cache.
#[derive(Clone)]
pub struct FirebaseAuth {
    inner: Arc<Inner>,
}

impl fmt::Debug for FirebaseAuth {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("FirebaseAuth")
            .field("project_id", &self.inner.project_id)
            .field("options", &self.inner.options)
            .finish_non_exhaustive()
    }
}

/// Why a token was refused, before it becomes an exception.
enum Refusal {
    Invalid,
    Expired,
    Unavailable,
    Internal,
}

impl From<Refusal> for AppError {
    fn from(refusal: Refusal) -> Self {
        match refusal {
            Refusal::Invalid => FirebaseTokenInvalidError::default().into(),
            Refusal::Expired => FirebaseTokenExpiredError.into(),
            Refusal::Unavailable => FirebaseUnavailableError.into(),
            Refusal::Internal => Self::default(),
        }
    }
}

impl FirebaseAuth {
    /// An authenticator for the project `options` resolves.
    ///
    /// # Errors
    ///
    /// [`FirebaseCredentialError`] when the service account does not parse
    /// or is not one, no project id is found, `clock_skew_seconds` is above
    /// 60, or the HTTP client cannot be built. A disabled authenticator
    /// reads nothing and never fails.
    pub fn new(mut options: FirebaseOptions) -> Result<Self, FirebaseCredentialError> {
        if !options.enabled {
            return Ok(Self {
                inner: Arc::new(Inner {
                    project_id: String::new(),
                    options,
                    client: None,
                    keys: Mutex::new(None),
                }),
            });
        }
        if options.clock_skew_seconds > FIREBASE_MAX_CLOCK_SKEW_SECONDS {
            return Err(FirebaseCredentialError(format!(
                "Illegal clock_skew_seconds value: {}. Must be between 0 and 60, inclusive.",
                options.clock_skew_seconds
            )));
        }
        let project_id: String = resolve_project_id(&options)?;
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
        Ok(Self {
            inner: Arc::new(Inner {
                project_id,
                options,
                client: Some(client),
                keys: Mutex::new(None),
            }),
        })
    }

    /// The project the tokens must be issued for; empty when disabled.
    #[must_use]
    pub fn project_id(&self) -> &str {
        &self.inner.project_id
    }

    /// Whether the integration is on.
    #[must_use]
    pub fn enabled(&self) -> bool {
        self.inner.options.enabled
    }

    fn disabled() -> AppError {
        IntegrationDisabledException::new(FIREBASE_INTEGRATION).into()
    }

    /// Verify a raw ID token (without `Bearer `) and return its identity:
    /// Python's `verify`.
    ///
    /// # Errors
    ///
    /// `503 INTEGRATION_DISABLED` when disabled; `401
    /// FIREBASE_TOKEN_EXPIRED` past `exp`; `401 FIREBASE_UNAVAILABLE` when
    /// the keys cannot be fetched; `401 FIREBASE_TOKEN_INVALID` for
    /// anything else that fails; `500` when `iat` or `exp` is not a number,
    /// as Python's comparison raises `TypeError`.
    pub async fn verify(&self, token: &str) -> Result<FirebaseIdentity, AppError> {
        if !self.enabled() {
            return Err(Self::disabled());
        }
        let claims: Map<String, Value> = self.verify_claims(token).await?;
        FirebaseIdentity::from_claims(&claims)
    }

    async fn verify_claims(&self, token: &str) -> Result<Map<String, Value>, Refusal> {
        let decoded: Decoded = decode_unverified(token).ok_or(Refusal::Invalid)?;
        let subject: String = self.precheck(&decoded).ok_or(Refusal::Invalid)?;
        let keys: Vec<(String, RsaPublicKey)> = self.public_keys().await?;
        let kid: &str = decoded
            .header
            .get("kid")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let (_, key): &(String, RsaPublicKey) = keys
            .iter()
            .find(|(candidate, _)| candidate == kid)
            .ok_or(Refusal::Invalid)?;
        let signature: Signature =
            Signature::try_from(decoded.signature.as_slice()).map_err(|_| Refusal::Invalid)?;
        VerifyingKey::<Sha256>::new(key.clone())
            .verify(decoded.signed_section.as_bytes(), &signature)
            .map_err(|_| Refusal::Invalid)?;
        self.check_times(&decoded.payload)?;
        let mut claims: Map<String, Value> = decoded.payload;
        claims.insert("uid".to_owned(), Value::String(subject));
        Ok(claims)
    }

    /// `firebase_admin`'s checks before any key is fetched, the subject
    /// when they pass.
    fn precheck(&self, decoded: &Decoded) -> Option<String> {
        let project: &str = &self.inner.project_id;
        let payload: &Map<String, Value> = &decoded.payload;
        let audience: Option<&str> = payload.get("aud").and_then(Value::as_str);
        let issuer_ok: bool = payload.get("iss").and_then(Value::as_str)
            == Some(format!("{FIREBASE_ID_TOKEN_ISSUER_PREFIX}{project}").as_str());
        let kid_ok: bool = decoded.header.get("kid").is_some_and(is_truthy);
        let alg_ok: bool = decoded.header.get("alg").and_then(Value::as_str) == Some("RS256");
        let subject: &str = payload.get("sub").and_then(Value::as_str)?;
        let subject_ok: bool =
            !subject.is_empty() && subject.chars().count() <= FIREBASE_MAX_SUBJECT_CHARS;
        (audience == Some(project) && kid_ok && alg_ok && issuer_ok && subject_ok)
            .then(|| subject.to_owned())
    }

    /// `google.auth.jwt._verify_iat_and_exp`: both present, `iat` not
    /// ahead of now and `exp` not behind it, each within the skew.
    fn check_times(&self, payload: &Map<String, Value>) -> Result<(), Refusal> {
        let (Some(issued), Some(expires)) = (payload.get("iat"), payload.get("exp")) else {
            return Err(Refusal::Invalid);
        };
        let now: f64 = (self.inner.options.clock)().floor();
        let skew: f64 = f64::from(self.inner.options.clock_skew_seconds);
        if now < seconds(issued)? - skew {
            return Err(Refusal::Invalid);
        }
        if seconds(expires)? + skew < now {
            return Err(Refusal::Expired);
        }
        Ok(())
    }

    /// The signing keys, from the cache while its `max-age` lasts.
    async fn public_keys(&self) -> Result<Vec<(String, RsaPublicKey)>, Refusal> {
        let now: f64 = (self.inner.options.clock)();
        if let Some(cached) = self
            .inner
            .keys
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
            .filter(|cached| now < cached.expires_at)
        {
            return Ok(cached.keys.clone());
        }
        let client: &HttpClient = self.inner.client.as_ref().ok_or(Refusal::Internal)?;
        let response: HttpResponse = client
            .get(&self.inner.options.certs_url, RequestOptions::default())
            .await
            .map_err(|error| {
                tracing::warn!(error = %error, "cannot fetch the Firebase signing keys");
                Refusal::Unavailable
            })?;
        if response.status != 200 {
            tracing::warn!(
                status = response.status,
                "the Firebase key endpoint refused"
            );
            return Err(Refusal::Unavailable);
        }
        let jwks: Value = response.json().map_err(|_| Refusal::Invalid)?;
        let keys: Vec<(String, RsaPublicKey)> = parse_jwks(&jwks);
        if let Some(max_age) = max_age(&response) {
            #[expect(
                clippy::cast_precision_loss,
                reason = "a max-age is far below 2**52 seconds"
            )]
            let expires_at: f64 = now + max_age as f64;
            *self
                .inner
                .keys
                .lock()
                .unwrap_or_else(PoisonError::into_inner) = Some(CachedKeys {
                keys: keys.clone(),
                expires_at,
            });
        }
        Ok(keys)
    }

    /// The identity of the request's bearer: Python's `get_identity`.
    ///
    /// # Errors
    ///
    /// `503` when disabled (checked first), `401 FIREBASE_TOKEN_MISSING`
    /// without a bearer, else as [`verify`](Self::verify).
    pub async fn identity(&self, parts: &Parts) -> Result<FirebaseIdentity, AppError> {
        if !self.enabled() {
            return Err(Self::disabled());
        }
        let token: String = bearer_credentials(parts).ok_or(FirebaseTokenMissingError)?;
        self.verify(&token).await
    }

    /// The identity of the request's bearer, `None` without one or when it
    /// fails with a `401`: Python's `get_optional_identity`.
    ///
    /// # Errors
    ///
    /// `503` when disabled; any refusal that is not a `401` (the `500` of
    /// a non-numeric `iat` / `exp`).
    pub async fn optional_identity(
        &self,
        parts: &Parts,
    ) -> Result<Option<FirebaseIdentity>, AppError> {
        if !self.enabled() {
            return Err(Self::disabled());
        }
        let Some(token) = bearer_credentials(parts) else {
            return Ok(None);
        };
        match self.verify(&token).await {
            Ok(identity) => Ok(Some(identity)),
            Err(error) if error.status_code == 401 => {
                tracing::debug!(code = %error.code, "Firebase soft auth rejected a token");
                Ok(None)
            }
            Err(error) => Err(error),
        }
    }
}

/// A token split and decoded, nothing verified.
struct Decoded {
    header: Map<String, Value>,
    payload: Map<String, Value>,
    signed_section: String,
    signature: Vec<u8>,
}

/// `google.auth.jwt._unverified_decode`: three segments, each read with
/// [`padded_urlsafe_b64decode`], header and payload JSON objects.
fn decode_unverified(token: &str) -> Option<Decoded> {
    let mut segments = token.split('.');
    let (Some(header), Some(payload), Some(signature), None) = (
        segments.next(),
        segments.next(),
        segments.next(),
        segments.next(),
    ) else {
        return None;
    };
    let signature: Vec<u8> = padded_urlsafe_b64decode(signature)?;
    let object = |segment: &str| -> Option<Map<String, Value>> {
        let bytes: Vec<u8> = padded_urlsafe_b64decode(segment)?;
        let text: String = String::from_utf8(bytes).ok()?;
        match serde_json::from_str::<Value>(&text).ok()? {
            Value::Object(entries) => Some(entries),
            _ => None,
        }
    };
    Some(Decoded {
        header: object(header)?,
        payload: object(payload)?,
        signed_section: format!("{header}.{payload}"),
        signature,
    })
}

/// `google.auth._helpers.padded_urlsafe_b64decode`: pad to a multiple of
/// four, swap the URL-safe alphabet, decode leniently.
fn padded_urlsafe_b64decode(segment: &str) -> Option<Vec<u8>> {
    let padding: usize = (4 - segment.len() % 4) % 4;
    let standard: Vec<u8> = segment
        .bytes()
        .map(|byte| match byte {
            b'-' => b'+',
            b'_' => b'/',
            other => other,
        })
        .chain(std::iter::repeat_n(b'=', padding))
        .collect();
    decode_base64_lenient(&standard)
}

/// A time claim as Python compares it: a number, or a `bool` as `0` / `1`.
fn seconds(value: &Value) -> Result<f64, Refusal> {
    match value {
        Value::Number(number) => number.as_f64().ok_or(Refusal::Internal),
        Value::Bool(flag) => Ok(f64::from(u8::from(*flag))),
        _ => {
            tracing::error!(claim = %value, "a Firebase time claim is not a number");
            Err(Refusal::Internal)
        }
    }
}

/// The RSA keys of a JWKS, by `kid`; an entry that is no RSA key is
/// skipped.
fn parse_jwks(jwks: &Value) -> Vec<(String, RsaPublicKey)> {
    jwks.get("keys")
        .and_then(Value::as_array)
        .map(|keys| {
            keys.iter()
                .filter_map(|jwk| {
                    let kid: &str = jwk.get("kid")?.as_str()?;
                    if jwk.get("kty").and_then(Value::as_str) != Some("RSA") {
                        return None;
                    }
                    let modulus: Vec<u8> = padded_urlsafe_b64decode(jwk.get("n")?.as_str()?)?;
                    let exponent: Vec<u8> = padded_urlsafe_b64decode(jwk.get("e")?.as_str()?)?;
                    let key: RsaPublicKey = RsaPublicKey::new_with_size_limits(
                        BoxedUint::from_be_slice_vartime(&modulus),
                        BoxedUint::from_be_slice_vartime(&exponent),
                        RsaPublicKey::MIN_SIZE..=RSA_MAX_BITS,
                    )
                    .ok()?;
                    Some((kid.to_owned(), key))
                })
                .collect()
        })
        .unwrap_or_default()
}

/// The `max-age` of a response's `Cache-Control`, when positive.
fn max_age(response: &HttpResponse) -> Option<u64> {
    let header: &str = response.headers.get(CACHE_CONTROL)?.to_str().ok()?;
    header
        .split(',')
        .filter_map(|directive| directive.trim().strip_prefix("max-age="))
        .find_map(|value| value.trim().parse::<u64>().ok())
        .filter(|seconds| *seconds > 0)
}

/// The project id: the option, the service account's, the environment.
fn resolve_project_id(options: &FirebaseOptions) -> Result<String, FirebaseCredentialError> {
    let account: Option<Map<String, Value>> = if let Some(json) = &options.credentials_json {
        Some(service_account(
            json,
            "FIREBASE_CREDENTIALS_JSON is not valid JSON",
            "FIREBASE_CREDENTIALS_JSON is not a valid service account",
        )?)
    } else if let Some(path) = &options.credentials_path {
        let failure: String = format!("Could not read the service account at {}", path.display());
        let text: String =
            std::fs::read_to_string(path).map_err(|_| FirebaseCredentialError(failure.clone()))?;
        Some(service_account(&text, &failure, &failure)?)
    } else {
        None
    };
    options
        .project_id
        .clone()
        .filter(|project| !project.is_empty())
        .or_else(|| {
            account
                .as_ref()
                .and_then(|account| account.get("project_id"))
                .and_then(Value::as_str)
                .filter(|project| !project.is_empty())
                .map(str::to_owned)
        })
        .or_else(|| {
            ["GOOGLE_CLOUD_PROJECT", "GCLOUD_PROJECT"]
                .iter()
                .find_map(|name| std::env::var(name).ok().filter(|value| !value.is_empty()))
        })
        .ok_or_else(|| {
            FirebaseCredentialError(
                "Failed to ascertain the Firebase project ID: pass project_id, a service account \
                 that carries one, or set GOOGLE_CLOUD_PROJECT"
                    .to_owned(),
            )
        })
}

fn service_account(
    text: &str,
    not_json: &str,
    not_account: &str,
) -> Result<Map<String, Value>, FirebaseCredentialError> {
    match serde_json::from_str::<Value>(text) {
        Ok(Value::Object(account))
            if account.get("type").and_then(Value::as_str) == Some("service_account") =>
        {
            Ok(account)
        }
        Ok(_) => Err(FirebaseCredentialError(not_account.to_owned())),
        Err(_) => Err(FirebaseCredentialError(not_json.to_owned())),
    }
}

fn configured(parts: &Parts) -> Result<FirebaseAuth, AppError> {
    parts
        .extensions
        .get::<FirebaseAuth>()
        .cloned()
        .ok_or_else(|| missing_extension("FirebaseAuth"))
}

impl<S: Send + Sync> FromRequestParts<S> for FirebaseIdentity {
    type Rejection = AppError;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Self::Rejection> {
        configured(parts)?.identity(parts).await
    }
}

impl<S: Send + Sync> OptionalFromRequestParts<S> for FirebaseIdentity {
    type Rejection = AppError;

    async fn from_request_parts(
        parts: &mut Parts,
        _state: &S,
    ) -> Result<Option<Self>, Self::Rejection> {
        configured(parts)?.optional_identity(parts).await
    }
}

/// The caller's Firebase uid: Python's `Depends(auth.get_uid)`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FirebaseUid(pub String);

impl<S: Send + Sync> FromRequestParts<S> for FirebaseUid {
    type Rejection = AppError;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Self::Rejection> {
        let identity: FirebaseIdentity = configured(parts)?.identity(parts).await?;
        Ok(Self(identity.uid))
    }
}

/// Maps a verified identity to the project's user, `None` when none is
/// linked to it.
pub type FirebaseUserLoader<U> =
    Arc<dyn Fn(FirebaseIdentity) -> BoxFuture<'static, Result<Option<U>, AppError>> + Send + Sync>;

/// Turns a verified identity into the project's user: Python's
/// `FirebaseUserResolver`. Set it with `.layer(Extension(resolver))` and
/// extract [`FirebaseUser<U>`].
pub struct FirebaseUserResolver<U> {
    auth: FirebaseAuth,
    loader: FirebaseUserLoader<U>,
}

impl<U> Clone for FirebaseUserResolver<U> {
    fn clone(&self) -> Self {
        Self {
            auth: self.auth.clone(),
            loader: Arc::clone(&self.loader),
        }
    }
}

impl<U> fmt::Debug for FirebaseUserResolver<U> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("FirebaseUserResolver")
            .field("auth", &self.auth)
            .finish_non_exhaustive()
    }
}

impl<U: Send + 'static> FirebaseUserResolver<U> {
    /// Resolve the identities `auth` verifies with `loader`.
    #[must_use]
    pub fn new<F, Fut>(auth: FirebaseAuth, loader: F) -> Self
    where
        F: Fn(FirebaseIdentity) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<Option<U>, AppError>> + Send + 'static,
    {
        Self {
            auth,
            loader: Arc::new(move |identity: FirebaseIdentity| Box::pin(loader(identity))),
        }
    }

    /// The authenticator.
    #[must_use]
    pub fn auth(&self) -> &FirebaseAuth {
        &self.auth
    }

    /// The user of the request's bearer: Python's `get_user`.
    ///
    /// # Errors
    ///
    /// As [`FirebaseAuth::identity`], plus `401 FIREBASE_TOKEN_INVALID`
    /// with `details.uid` when no user is linked, and the loader's own
    /// error.
    pub async fn user(&self, parts: &Parts) -> Result<U, AppError> {
        let identity: FirebaseIdentity = self.auth.identity(parts).await?;
        let uid: String = identity.uid.clone();
        (self.loader)(identity).await?.ok_or_else(|| {
            let mut error: AppError = FirebaseTokenInvalidError { uid: Some(uid) }.into();
            "No local user is linked to this Firebase account".clone_into(&mut error.message);
            error
        })
    }

    /// The user of the request's bearer, `None` without a usable token or a
    /// linked user: Python's `get_optional_user`.
    ///
    /// # Errors
    ///
    /// As [`FirebaseAuth::optional_identity`], and the loader's own error.
    pub async fn optional_user(&self, parts: &Parts) -> Result<Option<U>, AppError> {
        match self.auth.optional_identity(parts).await? {
            Some(identity) => (self.loader)(identity).await,
            None => Ok(None),
        }
    }
}

fn resolver<U: Clone + Send + Sync + 'static>(
    parts: &Parts,
) -> Result<FirebaseUserResolver<U>, AppError> {
    parts
        .extensions
        .get::<FirebaseUserResolver<U>>()
        .cloned()
        .ok_or_else(|| missing_extension("FirebaseUserResolver"))
}

/// The project's user for the caller: Python's
/// `Depends(resolver.get_user)`. `Option<FirebaseUser<U>>` is
/// `get_optional_user`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FirebaseUser<U>(pub U);

impl<S: Send + Sync, U: Clone + Send + Sync + 'static> FromRequestParts<S> for FirebaseUser<U> {
    type Rejection = AppError;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Self::Rejection> {
        resolver::<U>(parts)?.user(parts).await.map(Self)
    }
}

impl<S: Send + Sync, U: Clone + Send + Sync + 'static> OptionalFromRequestParts<S>
    for FirebaseUser<U>
{
    type Rejection = AppError;

    async fn from_request_parts(
        parts: &mut Parts,
        _state: &S,
    ) -> Result<Option<Self>, Self::Rejection> {
        Ok(resolver::<U>(parts)?.optional_user(parts).await?.map(Self))
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::{FirebaseAuth, FirebaseIdentity, FirebaseOptions};

    #[test]
    fn identity_reads_claims_as_python() {
        let claims = json!({"sub": "u1", "email": "", "email_verified": "yes", "firebase": "x"});
        let identity: FirebaseIdentity =
            FirebaseIdentity::from_claims(claims.as_object().unwrap()).unwrap();
        assert_eq!(identity.uid, "u1");
        assert_eq!(identity.email, None);
        assert!(identity.email_verified);
        assert_eq!(identity.provider, "");
        let empty = json!({"uid": "", "sub": 0});
        let error = FirebaseIdentity::from_claims(empty.as_object().unwrap()).unwrap_err();
        assert_eq!(error.code, "FIREBASE_TOKEN_INVALID");
        assert_eq!(
            error.message,
            "Firebase ID token is missing a subject claim"
        );
    }

    #[test]
    fn construction_refuses_what_python_refuses_per_request() {
        let skew = FirebaseAuth::new(FirebaseOptions {
            project_id: Some("p".to_owned()),
            clock_skew_seconds: 61,
            ..FirebaseOptions::default()
        });
        assert!(
            skew.unwrap_err()
                .0
                .starts_with("Illegal clock_skew_seconds value: 61.")
        );
        let account = FirebaseAuth::new(FirebaseOptions {
            credentials_json: Some(r#"{"type":"authorized_user"}"#.to_owned()),
            ..FirebaseOptions::default()
        });
        assert_eq!(
            account.unwrap_err().0,
            "FIREBASE_CREDENTIALS_JSON is not a valid service account"
        );
        let json = FirebaseAuth::new(FirebaseOptions {
            credentials_json: Some("{".to_owned()),
            ..FirebaseOptions::default()
        });
        assert_eq!(
            json.unwrap_err().0,
            "FIREBASE_CREDENTIALS_JSON is not valid JSON"
        );
        let from_account = FirebaseAuth::new(FirebaseOptions {
            credentials_json: Some(r#"{"type":"service_account","project_id":"acct"}"#.to_owned()),
            ..FirebaseOptions::default()
        })
        .unwrap();
        assert_eq!(from_account.project_id(), "acct");
        let disabled = FirebaseAuth::new(FirebaseOptions {
            enabled: false,
            clock_skew_seconds: 99,
            ..FirebaseOptions::default()
        })
        .unwrap();
        assert!(!disabled.enabled());
    }
}
