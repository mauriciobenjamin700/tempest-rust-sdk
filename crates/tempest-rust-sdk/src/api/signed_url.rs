//! Short-lived URLs that point at the app's own routes, the Python
//! `utils/signed_url.py` and `make_signed_path_dependency`.
//!
//! `<img src>`, `<video src>` and a plain download link send no
//! `Authorization` header. The mapper that already authorized the caller
//! returns `/files/<key>?expires=<ts>&signature=<mac>`, and the route checks
//! the signature before streaming.
//!
//! The construction is the Python one, so a URL signed by either SDK
//! verifies in the other:
//!
//! - the MAC key is `HMAC-SHA256(secret, "tempest-fastapi-sdk.signed-url.v1" NUL purpose)`,
//!   so reusing the JWT secret is safe and a URL signed for one purpose
//!   never verifies for another;
//! - the MAC is `HMAC-SHA256(key, expires LF path)`, over the **decoded**
//!   path and the expiry; the rest of the query string is not covered;
//! - the signature is URL-safe base64 without padding, compared in constant
//!   time.

use std::fmt::Write;

use axum::extract::{FromRequestParts, OriginalUri};
use axum::http::request::Parts;
use chrono::{DateTime, Datelike, TimeDelta, Utc};
use hmac::{Hmac, KeyInit, Mac};
use sha2::Sha256;

use crate::encoding::encode_base64;
use crate::exceptions::{AppError, ExpiredSignedUrlException, InvalidSignedUrlException};
use crate::python::repr_str;
use crate::schemas::input::query_pairs;
use crate::schemas::link_headers::unquote;

/// Query parameter carrying the expiry, in unix seconds.
pub const SIGNED_URL_EXPIRES_PARAM: &str = "expires";

/// Query parameter carrying the URL-safe base64 HMAC-SHA256.
pub const SIGNED_URL_SIGNATURE_PARAM: &str = "signature";

/// Prefix of the purpose-bound key derivation: versioned, and NUL-terminated
/// so no purpose can extend the label.
const KEY_DERIVATION_LABEL: &[u8] = b"tempest-fastapi-sdk.signed-url.v1\x00";

/// Longest decimal string Python's `int()` converts, its default
/// `sys.get_int_max_str_digits()`. A longer `expires` is a `ValueError`
/// there, so it is invalid here too.
const PYTHON_MAX_STR_DIGITS: usize = 4300;

/// A programming error in signing or verifying input, Python's
/// `ValueError` (and the `OverflowError` of a date past year 9999).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SignedUrlError {
    /// The secret is empty, which would make every signature forgeable.
    EmptySecret,
    /// The purpose is empty, which would defeat domain separation.
    EmptyPurpose,
    /// The path does not start with `/`.
    RelativePath(String),
    /// `expires_in` is zero or negative.
    NonPositiveExpiry,
    /// The expiry falls outside Python's `datetime` (years 1 to 9999).
    OutOfRange,
}

impl std::fmt::Display for SignedUrlError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::EmptySecret => formatter.write_str("secret must be a non-empty string"),
            Self::EmptyPurpose => formatter.write_str("purpose must be a non-empty string"),
            Self::RelativePath(path) => {
                write!(
                    formatter,
                    "path must start with '/', got {}",
                    repr_str(path)
                )
            }
            Self::NonPositiveExpiry => formatter.write_str("expires_in must be positive"),
            Self::OutOfRange => formatter.write_str("date value out of range"),
        }
    }
}

impl std::error::Error for SignedUrlError {}

/// Why [`verify_path`] refused a URL.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VerifyPathError {
    /// The secret or purpose is empty: a programming error, not a request
    /// failure.
    Material(SignedUrlError),
    /// The signature does not match the path, `expires`, purpose and secret.
    Invalid,
    /// The signature is authentic but `expires` is not in the future.
    Expired,
}

impl std::fmt::Display for VerifyPathError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Material(error) => error.fmt(formatter),
            Self::Invalid => formatter.write_str("Invalid signed URL"),
            Self::Expired => formatter.write_str("Signed URL has expired"),
        }
    }
}

impl std::error::Error for VerifyPathError {}

impl From<VerifyPathError> for AppError {
    /// [`InvalidSignedUrlException`] or [`ExpiredSignedUrlException`]
    /// (`403`); empty key material is a `500`, logged.
    fn from(error: VerifyPathError) -> Self {
        match error {
            VerifyPathError::Invalid => InvalidSignedUrlException.into(),
            VerifyPathError::Expired => ExpiredSignedUrlException.into(),
            VerifyPathError::Material(error) => {
                tracing::error!(%error, "signed URL verified with unusable key material");
                Self::default()
            }
        }
    }
}

fn require_material(secret: &str, purpose: &str) -> Result<(), SignedUrlError> {
    if secret.is_empty() {
        return Err(SignedUrlError::EmptySecret);
    }
    if purpose.is_empty() {
        return Err(SignedUrlError::EmptyPurpose);
    }
    Ok(())
}

fn hmac_sha256(key: &[u8], message: &[u8]) -> Vec<u8> {
    let Ok(mut mac) = <Hmac<Sha256> as KeyInit>::new_from_slice(key) else {
        return Vec::new();
    };
    mac.update(message);
    mac.finalize().into_bytes().to_vec()
}

fn signature(path: &str, expires: i64, secret: &str, purpose: &str) -> String {
    let mut label: Vec<u8> = KEY_DERIVATION_LABEL.to_vec();
    label.extend_from_slice(purpose.as_bytes());
    let key: Vec<u8> = hmac_sha256(secret.as_bytes(), &label);
    encode_base64(&hmac_sha256(&key, format!("{expires}\n{path}").as_bytes()))
}

/// `datetime.timestamp()`: the microseconds since the epoch divided by a
/// million, rounded once, as `CPython` does.
#[expect(
    clippy::cast_precision_loss,
    reason = "Python converts the microseconds to a float the same way"
)]
fn python_timestamp(instant: DateTime<Utc>) -> f64 {
    instant.timestamp_micros() as f64 / 1_000_000.0
}

/// Whether the float timestamp `now` is at or past the integer `expires`,
/// compared exactly as Python compares a float with an int.
#[expect(
    clippy::cast_possible_truncation,
    reason = "a floored timestamp of a chrono instant fits in i128"
)]
fn reached(now: f64, expires: i64) -> bool {
    (now.floor() as i128) >= i128::from(expires)
}

fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
    left.len() == right.len()
        && left
            .iter()
            .zip(right)
            .fold(0_u8, |difference, (a, b)| difference | (a ^ b))
            == 0
}

/// Python's `urllib.parse.quote(path, safe="/")`.
fn quote_path(path: &str) -> String {
    let mut quoted: String = String::with_capacity(path.len());
    for byte in path.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'_' | b'.' | b'-' | b'~' | b'/' => {
                quoted.push(char::from(byte));
            }
            other => {
                let _ = write!(quoted, "%{other:02X}");
            }
        }
    }
    quoted
}

/// [`sign_path`] at a given instant; tests pass a fixed one.
///
/// # Errors
///
/// [`SignedUrlError`], as [`sign_path`].
#[expect(
    clippy::cast_possible_truncation,
    reason = "a timestamp inside years 1..=9999 fits in i64"
)]
pub fn sign_path_at(
    path: &str,
    secret: &str,
    expires_in: TimeDelta,
    purpose: &str,
    now: DateTime<Utc>,
) -> Result<String, SignedUrlError> {
    require_material(secret, purpose)?;
    if !path.starts_with('/') {
        return Err(SignedUrlError::RelativePath(path.to_owned()));
    }
    if expires_in <= TimeDelta::zero() {
        return Err(SignedUrlError::NonPositiveExpiry);
    }
    let expiry: DateTime<Utc> = now
        .checked_add_signed(expires_in)
        .filter(|expiry| (1..=9999).contains(&expiry.year()))
        .ok_or(SignedUrlError::OutOfRange)?;
    let expires: i64 = python_timestamp(expiry).trunc() as i64;
    Ok(format!(
        "{}?{SIGNED_URL_EXPIRES_PARAM}={expires}&{SIGNED_URL_SIGNATURE_PARAM}={}",
        quote_path(path),
        signature(path, expires, secret, purpose)
    ))
}

/// Return `path` signed for `purpose` and valid for `expires_in`.
///
/// Call it where the caller has already been authorized, typically in the
/// mapper that turns a stored key into the response schema. `path` is the
/// route path **decoded**, exactly as the route will see it (for example
/// `"/api/files/report 2026.pdf"`); the returned URL percent-encodes it.
/// The URL is the one the Python `sign_path` returns, byte for byte.
///
/// ```
/// use chrono::TimeDelta;
/// use tempest_rust_sdk::api::sign_path;
///
/// let url: String = sign_path("/files/report 2026.pdf", "s3cret", TimeDelta::minutes(5), "files").unwrap();
/// assert!(url.starts_with("/files/report%202026.pdf?expires="));
/// ```
///
/// # Errors
///
/// [`SignedUrlError`] when `path` does not start with `/`, `expires_in` is
/// not positive, `secret` or `purpose` is empty, or the expiry is past year
/// 9999.
pub fn sign_path(
    path: &str,
    secret: &str,
    expires_in: TimeDelta,
    purpose: &str,
) -> Result<String, SignedUrlError> {
    sign_path_at(path, secret, expires_in, purpose, Utc::now())
}

/// [`verify_path`] at a given instant; tests pass a fixed one.
///
/// # Errors
///
/// [`VerifyPathError`], as [`verify_path`].
pub fn verify_path_at(
    path: &str,
    expires: i64,
    signature_param: &str,
    secret: &str,
    purpose: &str,
    now: DateTime<Utc>,
) -> Result<(), VerifyPathError> {
    require_material(secret, purpose).map_err(VerifyPathError::Material)?;
    let expected: String = signature(path, expires, secret, purpose);
    if !constant_time_eq(expected.as_bytes(), signature_param.as_bytes()) {
        return Err(VerifyPathError::Invalid);
    }
    if reached(python_timestamp(now), expires) {
        return Err(VerifyPathError::Expired);
    }
    Ok(())
}

/// Check that `signature` authorizes `path` until `expires`.
///
/// The signature is checked first and the expiry second, so a forged
/// `expires` is invalid, not expired. A URL stops being valid at the
/// `expires` second itself. `path` is the decoded request path.
///
/// # Errors
///
/// [`VerifyPathError::Invalid`] when the signature does not match,
/// [`VerifyPathError::Expired`] when it is authentic but past `expires`,
/// [`VerifyPathError::Material`] when `secret` or `purpose` is empty.
pub fn verify_path(
    path: &str,
    expires: i64,
    signature: &str,
    secret: &str,
    purpose: &str,
) -> Result<(), VerifyPathError> {
    verify_path_at(path, expires, signature, secret, purpose, Utc::now())
}

/// The secret and purpose [`SignedPath`] verifies against, read from the
/// request extensions: Python's `make_signed_path_dependency(secret=,
/// purpose=)`.
///
/// ```
/// use axum::{Extension, Router, routing::get};
/// use tempest_rust_sdk::api::{SignedPath, SignedPathAuth};
///
/// async fn download(_: SignedPath) -> &'static str {
///     "file bytes"
/// }
///
/// let files: SignedPathAuth = SignedPathAuth::new("s3cret", "files").unwrap();
/// let app: Router = Router::new()
///     .route("/files/{*key}", get(download))
///     .layer(Extension(files));
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignedPathAuth {
    secret: String,
    purpose: String,
}

impl SignedPathAuth {
    /// Accept URLs signed with `secret` for `purpose`.
    ///
    /// # Errors
    ///
    /// [`SignedUrlError`] when `secret` or `purpose` is empty, at build time,
    /// so a missing setting fails the boot instead of every request.
    pub fn new(
        secret: impl Into<String>,
        purpose: impl Into<String>,
    ) -> Result<Self, SignedUrlError> {
        let (secret, purpose): (String, String) = (secret.into(), purpose.into());
        require_material(&secret, &purpose)?;
        Ok(Self { secret, purpose })
    }

    /// The purpose URLs must be signed for.
    #[must_use]
    pub fn purpose(&self) -> &str {
        &self.purpose
    }

    /// Verify the request: the last `expires` and `signature` of the query
    /// string against the decoded path, as the route matched it before any
    /// `nest` stripped a prefix.
    ///
    /// A missing, empty or non-decimal `expires` (Python's `str.isdigit` on
    /// ASCII), one longer than Python's `int()` accepts, or an empty
    /// `signature` is [`VerifyPathError::Invalid`], the same `403` as a
    /// forged one.
    ///
    /// # Errors
    ///
    /// [`VerifyPathError::Invalid`] or [`VerifyPathError::Expired`].
    pub fn verify(&self, parts: &Parts) -> Result<(), VerifyPathError> {
        let uri = parts
            .extensions
            .get::<OriginalUri>()
            .map_or(&parts.uri, |original| &original.0);
        let pairs: Vec<(String, String)> = uri.query().map(query_pairs).unwrap_or_default();
        let last = |name: &str| -> String {
            pairs
                .iter()
                .rev()
                .find_map(|(key, value)| (key == name).then(|| value.clone()))
                .unwrap_or_default()
        };
        let (expires, signature): (String, String) = (
            last(SIGNED_URL_EXPIRES_PARAM),
            last(SIGNED_URL_SIGNATURE_PARAM),
        );
        if expires.is_empty()
            || !expires.bytes().all(|byte| byte.is_ascii_digit())
            || expires.len() > PYTHON_MAX_STR_DIGITS
            || signature.is_empty()
        {
            return Err(VerifyPathError::Invalid);
        }
        let significant: &str = expires.trim_start_matches('0');
        let expires_at: i64 = if significant.is_empty() {
            0
        } else {
            significant.parse().map_err(|_| VerifyPathError::Invalid)?
        };
        verify_path(
            &unquote(uri.path()),
            expires_at,
            &signature,
            &self.secret,
            &self.purpose,
        )
    }
}

/// Gate a route behind a URL signed by [`sign_path`]: Python's
/// `dependencies=[Depends(make_signed_path_dependency(...))]`.
///
/// Reads the [`SignedPathAuth`] extension; a group of routes signed for
/// another purpose takes its own with `.route_layer(Extension(...))`. Rejects
/// with [`InvalidSignedUrlException`] or [`ExpiredSignedUrlException`]
/// (`403`); without the extension the request fails with `500`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SignedPath;

impl<S: Send + Sync> FromRequestParts<S> for SignedPath {
    type Rejection = AppError;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Self::Rejection> {
        let Some(auth) = parts.extensions.get::<SignedPathAuth>() else {
            tracing::error!(
                extension = "SignedPathAuth",
                "the extractor needs the extension; add .layer(Extension(...))"
            );
            return Err(AppError::default());
        };
        auth.verify(parts).map(|()| Self).map_err(AppError::from)
    }
}
