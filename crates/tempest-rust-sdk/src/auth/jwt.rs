//! Signed JWTs (HS256, HS384, HS512) with `PyJWT`'s validation rules.

use std::str::FromStr;

use chrono::{DateTime, TimeDelta, Utc};
use hmac::{KeyInit, Mac};
use serde_json::{Map, Value};

use crate::encoding::{decode_base64url_strict, encode_base64, to_ascii_json};
use crate::exceptions::{AppError, ExpiredTokenException, InvalidTokenException};

/// The HMAC algorithm of a token.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum JwtAlgorithm {
    /// HMAC with SHA-256, the default.
    #[default]
    Hs256,
    /// HMAC with SHA-384.
    Hs384,
    /// HMAC with SHA-512.
    Hs512,
}

impl JwtAlgorithm {
    /// The name in the `alg` header.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Hs256 => "HS256",
            Self::Hs384 => "HS384",
            Self::Hs512 => "HS512",
        }
    }

    fn sign(self, key: &[u8], message: &[u8]) -> Vec<u8> {
        fn mac<M: Mac + KeyInit>(key: &[u8], message: &[u8]) -> Vec<u8> {
            let Ok(mut mac) = <M as KeyInit>::new_from_slice(key) else {
                return Vec::new();
            };
            mac.update(message);
            mac.finalize().into_bytes().to_vec()
        }
        match self {
            Self::Hs256 => mac::<hmac::Hmac<sha2::Sha256>>(key, message),
            Self::Hs384 => mac::<hmac::Hmac<sha2::Sha384>>(key, message),
            Self::Hs512 => mac::<hmac::Hmac<sha2::Sha512>>(key, message),
        }
    }

    fn verify(self, key: &[u8], message: &[u8], signature: &[u8]) -> bool {
        fn mac<M: Mac + KeyInit>(key: &[u8], message: &[u8], signature: &[u8]) -> bool {
            let Ok(mut mac) = <M as KeyInit>::new_from_slice(key) else {
                return false;
            };
            mac.update(message);
            mac.verify_slice(signature).is_ok()
        }
        match self {
            Self::Hs256 => mac::<hmac::Hmac<sha2::Sha256>>(key, message, signature),
            Self::Hs384 => mac::<hmac::Hmac<sha2::Sha384>>(key, message, signature),
            Self::Hs512 => mac::<hmac::Hmac<sha2::Sha512>>(key, message, signature),
        }
    }
}

/// The name is not one of `HS256`, `HS384`, `HS512`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnsupportedAlgorithmError(pub String);

impl std::fmt::Display for UnsupportedAlgorithmError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "unsupported JWT algorithm: {}", self.0)
    }
}

impl std::error::Error for UnsupportedAlgorithmError {}

impl FromStr for JwtAlgorithm {
    type Err = UnsupportedAlgorithmError;

    fn from_str(name: &str) -> Result<Self, Self::Err> {
        match name {
            "HS256" => Ok(Self::Hs256),
            "HS384" => Ok(Self::Hs384),
            "HS512" => Ok(Self::Hs512),
            other => Err(UnsupportedAlgorithmError(other.to_owned())),
        }
    }
}

/// Why a token was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TokenError {
    /// `exp` is in the past, and everything before it checked out.
    Expired,
    /// Anything else: shape, signature, algorithm or another claim.
    Invalid,
}

impl std::fmt::Display for TokenError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::Expired => "Token expired",
            Self::Invalid => "Invalid token",
        })
    }
}

impl std::error::Error for TokenError {}

impl From<TokenError> for AppError {
    fn from(error: TokenError) -> Self {
        match error {
            TokenError::Expired => Self::from(ExpiredTokenException),
            TokenError::Invalid => Self::from(InvalidTokenException),
        }
    }
}

impl axum::response::IntoResponse for TokenError {
    fn into_response(self) -> axum::response::Response {
        AppError::from(self).into_response()
    }
}

/// How [`JwtUtils`] signs and checks tokens.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JwtOptions {
    /// The algorithm of new tokens and the only one accepted.
    pub algorithm: JwtAlgorithm,
    /// The lifetime of a token encoded without its own.
    pub default_ttl: TimeDelta,
    /// Written as `iss` when the payload has none, and then required on
    /// decode.
    pub issuer: Option<String>,
}

impl Default for JwtOptions {
    fn default() -> Self {
        Self {
            algorithm: JwtAlgorithm::default(),
            default_ttl: TimeDelta::hours(1),
            issuer: None,
        }
    }
}

/// Encode and decode signed tokens: Python's `JWTUtils`.
///
/// The bytes of a token are the ones `PyJWT` writes for the same claims and
/// clock, and decoding applies `PyJWT`'s checks in its order: shape,
/// algorithm, signature, then `iat`, `nbf`, `exp`, `iss`, `aud`, `sub` and
/// `jti`. A token is `Expired` only when every check before `exp` passed.
///
/// ```
/// use serde_json::json;
/// use tempest_rust_sdk::auth::{JwtOptions, JwtUtils, TokenError};
///
/// let tokens = JwtUtils::new("s3cret-key-with-at-least-32-bytes!!", JwtOptions::default());
/// let payload = json!({"sub": "42"});
/// let token: String = tokens.encode(payload.as_object().unwrap(), None);
/// let claims = tokens.decode(&token).expect("valid");
/// assert_eq!(claims["sub"], "42");
/// assert_eq!(tokens.decode("not a token"), Err(TokenError::Invalid));
/// ```
pub struct JwtUtils {
    secret: Vec<u8>,
    options: JwtOptions,
}

impl std::fmt::Debug for JwtUtils {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("JwtUtils")
            .field("secret", &"***")
            .field("options", &self.options)
            .finish()
    }
}

/// Python's `int(value)` on a decoded claim: integers, booleans, floats
/// toward zero and decimal strings; `None` where Python raises.
fn python_int(value: &Value) -> Option<f64> {
    match value {
        Value::Bool(flag) => Some(if *flag { 1.0 } else { 0.0 }),
        Value::Number(number) => {
            let float: f64 = number.as_f64()?;
            float.is_finite().then(|| float.trunc())
        }
        Value::String(text) => {
            let text: &str = crate::python::strip(text);
            let (sign, digits): (f64, &str) = match text.as_bytes().first() {
                Some(b'-') => (-1.0, &text[1..]),
                Some(b'+') => (1.0, &text[1..]),
                _ => (1.0, text),
            };
            let valid: bool = !digits.is_empty()
                && !digits.starts_with('_')
                && !digits.ends_with('_')
                && !digits.contains("__")
                && digits
                    .bytes()
                    .all(|byte| byte.is_ascii_digit() || byte == b'_');
            if !valid {
                return None;
            }
            digits
                .replace('_', "")
                .parse::<f64>()
                .ok()
                .map(|parsed| sign * parsed)
        }
        _ => None,
    }
}

/// The instant as Python's `datetime.timestamp()`: seconds with the
/// microseconds as fraction.
#[expect(
    clippy::cast_precision_loss,
    reason = "Unix microseconds stay below 2^53 until the year 2255"
)]
fn unix_seconds(now: DateTime<Utc>) -> f64 {
    now.timestamp_micros() as f64 / 1_000_000.0
}

/// `crit` and `kid` as `PyJWT` checks them: `kid` a string, `crit` a
/// non-empty list naming only `b64`, which must be present.
fn headers_valid(header: &Map<String, Value>) -> bool {
    if header.get("kid").is_some_and(|kid| !kid.is_string()) {
        return false;
    }
    match header.get("crit") {
        None => true,
        Some(Value::Array(extensions)) if !extensions.is_empty() => {
            extensions.iter().all(|extension| {
                extension
                    .as_str()
                    .is_some_and(|name| name == "b64" && header.contains_key(name))
            })
        }
        Some(_) => false,
    }
}

impl JwtUtils {
    /// A signer with this secret and these options.
    #[must_use]
    pub fn new(secret: &str, options: JwtOptions) -> Self {
        Self {
            secret: secret.as_bytes().to_vec(),
            options,
        }
    }

    /// The options in use.
    #[must_use]
    pub const fn options(&self) -> &JwtOptions {
        &self.options
    }

    /// Sign `payload` plus `iat`, `exp` and, with an issuer, `iss`.
    ///
    /// `ttl` `None` uses the default lifetime; `Some(TimeDelta::zero())`
    /// is a token that is already expired.
    #[must_use]
    pub fn encode(&self, payload: &Map<String, Value>, ttl: Option<TimeDelta>) -> String {
        self.encode_at(payload, ttl, Utc::now())
    }

    /// [`encode`](Self::encode) with the clock at `now`.
    #[must_use]
    pub fn encode_at(
        &self,
        payload: &Map<String, Value>,
        ttl: Option<TimeDelta>,
        now: DateTime<Utc>,
    ) -> String {
        let mut claims: Map<String, Value> = payload.clone();
        let expires: DateTime<Utc> = now + ttl.unwrap_or(self.options.default_ttl);
        claims.insert("iat".to_owned(), Value::from(now.timestamp()));
        claims.insert("exp".to_owned(), Value::from(expires.timestamp()));
        if let Some(issuer) = &self.options.issuer {
            claims
                .entry("iss")
                .or_insert_with(|| Value::from(issuer.as_str()));
        }
        let header: String = format!(
            r#"{{"alg":"{}","typ":"JWT"}}"#,
            self.options.algorithm.name()
        );
        let signing_input: String = format!(
            "{}.{}",
            encode_base64(header.as_bytes()),
            encode_base64(to_ascii_json(&claims).as_bytes())
        );
        let signature: Vec<u8> = self
            .options
            .algorithm
            .sign(&self.secret, signing_input.as_bytes());
        format!("{signing_input}.{}", encode_base64(&signature))
    }

    /// Check a token and return its claims.
    ///
    /// # Errors
    ///
    /// [`TokenError::Expired`] or [`TokenError::Invalid`], which become
    /// `401 TOKEN_EXPIRED` and `401 INVALID_TOKEN`.
    pub fn decode(&self, token: &str) -> Result<Map<String, Value>, TokenError> {
        self.decode_at(token, Utc::now())
    }

    /// [`decode`](Self::decode), `None` instead of the error.
    #[must_use]
    pub fn decode_or_none(&self, token: &str) -> Option<Map<String, Value>> {
        self.decode(token).ok()
    }

    /// [`decode`](Self::decode) with the clock at `now`.
    ///
    /// # Errors
    ///
    /// As [`decode`](Self::decode).
    pub fn decode_at(
        &self,
        token: &str,
        now: DateTime<Utc>,
    ) -> Result<Map<String, Value>, TokenError> {
        let claims: Map<String, Value> = self.verified_claims(token).ok_or(TokenError::Invalid)?;
        let now: f64 = unix_seconds(now);
        for name in ["iat", "nbf"] {
            if let Some(value) = claims.get(name) {
                let instant: f64 = python_int(value).ok_or(TokenError::Invalid)?;
                if instant > now {
                    return Err(TokenError::Invalid);
                }
            }
        }
        if let Some(value) = claims.get("exp") {
            let expires: f64 = python_int(value).ok_or(TokenError::Invalid)?;
            if expires <= now {
                return Err(TokenError::Expired);
            }
        }
        if let Some(issuer) = &self.options.issuer
            && claims.get("iss").and_then(Value::as_str) != Some(issuer.as_str())
        {
            return Err(TokenError::Invalid);
        }
        if claims.get("aud").is_some_and(crate::python::is_truthy) {
            return Err(TokenError::Invalid);
        }
        if ["sub", "jti"]
            .iter()
            .any(|name| claims.get(*name).is_some_and(|value| !value.is_string()))
        {
            return Err(TokenError::Invalid);
        }
        Ok(claims)
    }

    /// The claims of a well-formed token signed with this key and
    /// algorithm, before any claim is checked.
    fn verified_claims(&self, token: &str) -> Option<Map<String, Value>> {
        let (signing_input, signature) = token.rsplit_once('.')?;
        let (header_segment, payload_segment) = signing_input.split_once('.')?;
        let header: Map<String, Value> =
            match serde_json::from_slice(&decode_base64url_strict(header_segment)?) {
                Ok(Value::Object(header)) => header,
                _ => return None,
            };
        if header.get("b64") == Some(&Value::Bool(false)) {
            return None;
        }
        let payload: Vec<u8> = decode_base64url_strict(payload_segment)?;
        let signature: Vec<u8> = decode_base64url_strict(signature)?;
        if header.get("alg").and_then(Value::as_str) != Some(self.options.algorithm.name())
            || !headers_valid(&header)
        {
            return None;
        }
        if !self
            .options
            .algorithm
            .verify(&self.secret, signing_input.as_bytes(), &signature)
        {
            return None;
        }
        match serde_json::from_slice(&payload) {
            Ok(Value::Object(claims)) => Some(claims),
            _ => None,
        }
    }
}
