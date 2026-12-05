//! TOTP (RFC 6238): secrets, the `otpauth://` provisioning URI and code
//! verification with a clock-drift window.
//!
//! Port of `tempest_fastapi_sdk.utils.totp.TOTPHelper`, which wraps
//! `pyotp`. The codes are `pyotp`'s: HMAC-SHA1, six digits, 30-second
//! steps, the secret decoded as `base64.b32decode(casefold=True)` after
//! `pyotp` pads it.

use std::fmt;
use std::sync::Arc;

use hmac::{KeyInit, Mac};

use crate::auth::opaque_token::constant_time_eq;
use crate::python::strip;

/// Seconds per TOTP step: `pyotp.TOTP`'s default `interval`.
pub const TOTP_INTERVAL: i64 = 30;

/// Digits of a TOTP code: `pyotp.TOTP`'s default `digits`.
pub const TOTP_DIGITS: usize = 6;

/// Characters of a secret from [`TotpHelper::generate_secret`].
///
/// Ported from `pyotp`'s `random_base32` default `length`: 160 bits, the
/// floor `pyotp` enforces and the key size RFC 4226 recommends for
/// HMAC-SHA1.
pub const TOTP_SECRET_LENGTH: usize = 32;

/// The RFC 4648 base32 alphabet.
const BASE32_ALPHABET: &[u8; 32] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";

/// Why a TOTP code could not be checked. The messages are Python's.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TotpError {
    /// The secret is not base32: `binascii.Error` (`"Non-base32 digit
    /// found"`, `"Incorrect padding"`) or the `ValueError` of a non-ASCII
    /// secret.
    InvalidSecret(&'static str),
    /// A step of the window is before 1970: `pyotp`'s `ValueError`. Only a
    /// clock near the epoch reaches it.
    NegativeStep,
}

impl fmt::Display for TotpError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidSecret(message) => formatter.write_str(message),
            Self::NegativeStep => formatter.write_str("input must be positive integer"),
        }
    }
}

impl std::error::Error for TotpError {}

/// Options of [`TotpHelper::verify`] and [`TotpHelper::matching_step`]: the
/// Python `window` keyword.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TotpVerifyOptions {
    /// Tolerance in 30-second steps to absorb clock drift between client
    /// and server. `1` (default) accepts the previous, current and next
    /// step (90 seconds in all); `0` is strict; above `2` weakens security
    /// noticeably. A negative window accepts nothing.
    pub window: i64,
}

impl Default for TotpVerifyOptions {
    fn default() -> Self {
        Self { window: 1 }
    }
}

/// The clock: Unix seconds, floored.
type Clock = Arc<dyn Fn() -> i64 + Send + Sync>;

/// Stateless TOTP issuer and verifier: the Python `TOTPHelper`.
///
/// Build one per app. It holds only the `issuer` shown in authenticator
/// apps next to the account name, and the clock, injectable for tests.
/// Secrets and codes are passed in by the caller, typically from the user
/// row.
///
/// ```
/// use tempest_rust_sdk::auth::{TotpHelper, TotpVerifyOptions};
///
/// let totp = TotpHelper::new("My App").with_clock(|| 59);
/// let secret = "GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ";
/// assert_eq!(
///     totp.provisioning_uri(secret, "ana@example.com"),
///     "otpauth://totp/My%20App:ana%40example.com?secret=GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ&issuer=My%20App",
/// );
/// assert_eq!(totp.matching_step(secret, "287 082", TotpVerifyOptions::default()), Ok(Some(1)));
/// assert_eq!(totp.verify(secret, "000000", TotpVerifyOptions::default()), Ok(false));
/// ```
#[derive(Clone)]
pub struct TotpHelper {
    /// Label the authenticator app renders next to the account name: the
    /// human-readable product name, percent-encoded in the URI.
    pub issuer: String,
    clock: Clock,
}

impl fmt::Debug for TotpHelper {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("TotpHelper")
            .field("issuer", &self.issuer)
            .finish_non_exhaustive()
    }
}

impl TotpHelper {
    /// A helper for `issuer`, on the system clock.
    #[must_use]
    pub fn new(issuer: impl Into<String>) -> Self {
        Self {
            issuer: issuer.into(),
            clock: Arc::new(|| chrono::Utc::now().timestamp()),
        }
    }

    /// Replace the clock: a function returning Unix seconds. Python reads
    /// `time.time()`; tests here pin it.
    #[must_use]
    pub fn with_clock(mut self, clock: impl Fn() -> i64 + Send + Sync + 'static) -> Self {
        self.clock = Arc::new(clock);
        self
    }

    /// A fresh base32 secret of [`TOTP_SECRET_LENGTH`] characters (160
    /// bits), from the operating system's random source, as
    /// `pyotp.random_base32()`.
    ///
    /// Persist it on the user row, encrypted at rest if possible.
    #[must_use]
    pub fn generate_secret(&self) -> String {
        let mut bytes: [u8; TOTP_SECRET_LENGTH] = [0; TOTP_SECRET_LENGTH];
        let _ = getrandom::fill(&mut bytes);
        bytes
            .iter()
            .map(|byte| char::from(BASE32_ALPHABET[usize::from(byte & 0x1f)]))
            .collect()
    }

    /// The `otpauth://totp/<issuer>:<account>?secret=…&issuer=…` URI the
    /// authenticator app scans, byte for byte `pyotp`'s `provisioning_uri`.
    ///
    /// As in `pyotp`, an empty `account_name` becomes `Secret` and an empty
    /// issuer is left out of the label and the query.
    ///
    /// The URI **is** the secret: show its QR code once, never log it.
    #[must_use]
    pub fn provisioning_uri(&self, secret: &str, account_name: &str) -> String {
        let name: &str = if account_name.is_empty() {
            "Secret"
        } else {
            account_name
        };
        if self.issuer.is_empty() {
            return format!(
                "otpauth://totp/{}?secret={}",
                quote(name, b"/"),
                quote(secret, b""),
            );
        }
        format!(
            "otpauth://totp/{}:{}?secret={}&issuer={}",
            quote(&self.issuer, b"/"),
            quote(name, b"/"),
            quote(secret, b""),
            quote(&self.issuer, b""),
        )
    }

    /// Whether `code` matches `secret` now, within the window.
    ///
    /// Says nothing about whether the code was **already** used: a step
    /// stays valid for the whole window. For single-use semantics compare
    /// [`matching_step`](Self::matching_step) with the last accepted step.
    ///
    /// # Errors
    ///
    /// As [`matching_step`](Self::matching_step).
    pub fn verify(
        &self,
        secret: &str,
        code: &str,
        options: TotpVerifyOptions,
    ) -> Result<bool, TotpError> {
        Ok(self.matching_step(secret, code, options)?.is_some())
    }

    /// The 30-second step `code` was generated from, or `None`.
    ///
    /// Surrounding whitespace, spaces and dashes are removed first; what is
    /// left must be six ASCII digits, or the answer is `None` without
    /// looking at the secret. Steps are scanned oldest first, as `pyotp`
    /// does, and compared in constant time, so two steps that render the
    /// same digits resolve to the older one. Persisting the last accepted
    /// step is what makes a code single-use.
    ///
    /// # Errors
    ///
    /// [`TotpError::InvalidSecret`] when a well-formed code meets a secret
    /// that is not base32; [`TotpError::NegativeStep`] when the window
    /// reaches before the epoch.
    pub fn matching_step(
        &self,
        secret: &str,
        code: &str,
        options: TotpVerifyOptions,
    ) -> Result<Option<i64>, TotpError> {
        let cleaned: String = strip(code)
            .chars()
            .filter(|character| *character != ' ' && *character != '-')
            .collect();
        if cleaned.len() != TOTP_DIGITS || !cleaned.bytes().all(|byte| byte.is_ascii_digit()) {
            return Ok(None);
        }
        let current: i64 = (self.clock)().div_euclid(TOTP_INTERVAL);
        let mut key: Option<Vec<u8>> = None;
        for step in current.saturating_sub(options.window)..=current.saturating_add(options.window)
        {
            let key: &[u8] = match &key {
                Some(key) => key,
                None => key.insert(byte_secret(secret)?),
            };
            let Ok(counter) = u64::try_from(step) else {
                return Err(TotpError::NegativeStep);
            };
            if constant_time_eq(cleaned.as_bytes(), hotp(key, counter).as_bytes()) {
                return Ok(Some(step));
            }
        }
        Ok(None)
    }
}

/// `pyotp`'s `generate_otp`: HMAC-SHA1 of the big-endian counter,
/// dynamically truncated to [`TOTP_DIGITS`] digits.
fn hotp(key: &[u8], counter: u64) -> String {
    let Ok(mut mac) = <hmac::Hmac<sha1::Sha1> as KeyInit>::new_from_slice(key) else {
        return String::new();
    };
    mac.update(&counter.to_be_bytes());
    let digest = mac.finalize().into_bytes();
    let offset: usize = usize::from(digest[digest.len() - 1] & 0x0f);
    let value: u32 = u32::from_be_bytes([
        digest[offset] & 0x7f,
        digest[offset + 1],
        digest[offset + 2],
        digest[offset + 3],
    ]);
    format!("{:06}", value % 1_000_000)
}

/// `pyotp`'s `byte_secret`: pad to a multiple of eight with `=`, then
/// `base64.b32decode(casefold=True)`, with `CPython`'s checks and messages.
fn byte_secret(secret: &str) -> Result<Vec<u8>, TotpError> {
    if !secret.is_ascii() {
        return Err(TotpError::InvalidSecret(
            "string argument should contain only ASCII characters",
        ));
    }
    let padded_length: usize = secret.len().div_ceil(8) * 8;
    let upper: Vec<u8> = secret.to_ascii_uppercase().into_bytes();
    let data: &[u8] =
        &upper[..upper.len() - upper.iter().rev().take_while(|b| **b == b'=').count()];
    let padchars: usize = padded_length - data.len();
    let mut decoded: Vec<u8> = Vec::with_capacity(data.len() * 5 / 8 + 5);
    let mut accumulator: u64 = 0;
    for quantum in data.chunks(8) {
        accumulator = 0;
        for symbol in quantum {
            let Some(value) = BASE32_ALPHABET.iter().position(|letter| letter == symbol) else {
                return Err(TotpError::InvalidSecret("Non-base32 digit found"));
            };
            accumulator = (accumulator << 5) | u64::try_from(value).unwrap_or(0);
        }
        decoded.extend_from_slice(&accumulator.to_be_bytes()[3..]);
    }
    if !matches!(padchars, 0 | 1 | 3 | 4 | 6) {
        return Err(TotpError::InvalidSecret("Incorrect padding"));
    }
    if padchars > 0 && !decoded.is_empty() {
        let last: [u8; 8] = (accumulator << (5 * padchars)).to_be_bytes();
        let leftover: usize = (43 - 5 * padchars) / 8;
        let start: usize = decoded.len() - 5;
        decoded.truncate(start);
        decoded.extend_from_slice(&last[3..3 + leftover]);
    }
    Ok(decoded)
}

/// Python's `urllib.parse.quote(value, safe=safe)`: `%XX` for every UTF-8
/// byte outside letters, digits, `_.-~` and `safe`.
fn quote(value: &str, safe: &[u8]) -> String {
    use std::fmt::Write;
    let mut quoted: String = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || b"_.-~".contains(&byte) || safe.contains(&byte) {
            quoted.push(char::from(byte));
        } else {
            let _ = write!(quoted, "%{byte:02X}");
        }
    }
    quoted
}
