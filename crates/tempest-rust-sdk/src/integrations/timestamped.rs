//! The `t=<timestamp>,v1=<hex>` webhook signature two providers share: an
//! HMAC-SHA256 over `"{t}.{body}"`, bounded by a replay window.

use crate::core::unix_time;
use crate::python::{compare_digest, strip};
use crate::webhooks::{
    WebhookConfigError, WebhookSignatureVerifier, WebhookSignatureVerifierOptions,
};

/// Accepted distance between `t` and now, in seconds, by default.
pub(super) const TOLERANCE_SECONDS: u64 = 300;

/// Options for `verify_signature`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct VerifySignatureOptions {
    /// Maximum `|now - t|` in seconds. `0` disables the replay window.
    pub tolerance_seconds: u64,
    /// Current epoch seconds; `None` reads the wall clock.
    pub now: Option<f64>,
}

impl Default for VerifySignatureOptions {
    fn default() -> Self {
        Self {
            tolerance_seconds: TOLERANCE_SECONDS,
            now: None,
        }
    }
}

/// Parse a decimal integer as Python's `int(text)` does for a header field.
fn parse_python_i64(value: &str) -> Option<i64> {
    let trimmed: &str = strip(value);
    let (sign, rest): (&str, &str) = match trimmed.as_bytes().first() {
        Some(b'+') => ("", &trimmed[1..]),
        Some(b'-') => ("-", &trimmed[1..]),
        _ => ("", trimmed),
    };
    if rest.is_empty()
        || rest.starts_with('_')
        || rest.ends_with('_')
        || rest.contains("__")
        || !rest
            .bytes()
            .all(|byte| byte.is_ascii_digit() || byte == b'_')
    {
        return None;
    }
    let normalized: String = format!("{sign}{}", rest.replace('_', ""));
    normalized.parse::<i64>().ok()
}

/// Split the header into its timestamp (the last `t`, `None` when it is not
/// an integer) and every `v1` value in order.
pub(super) fn parse_header(header: &str) -> (Option<i64>, Vec<String>) {
    let mut timestamp: Option<i64> = None;
    let mut signatures: Vec<String> = Vec::new();
    for part in header.split(',') {
        let trimmed: &str = strip(part);
        let (key, value): (&str, &str) = trimmed.split_once('=').unwrap_or((trimmed, ""));
        if key == "t" {
            timestamp = parse_python_i64(value);
        } else if key == "v1" {
            signatures.push(value.to_owned());
        }
    }
    (timestamp, signatures)
}

fn signature(body: &[u8], secret: &str, timestamp: i64) -> Result<String, WebhookConfigError> {
    let verifier: WebhookSignatureVerifier =
        WebhookSignatureVerifier::new(secret, WebhookSignatureVerifierOptions::default())?;
    let mut signed: Vec<u8> = format!("{timestamp}.").into_bytes();
    signed.extend_from_slice(body);
    Ok(verifier.expected(&signed))
}

/// The header value for `body` at `timestamp`.
pub(super) fn sign(
    body: &[u8],
    secret: &str,
    timestamp: i64,
) -> Result<String, WebhookConfigError> {
    Ok(format!(
        "t={timestamp},v1={}",
        signature(body, secret, timestamp)?
    ))
}

/// Whether one of `signatures` is the HMAC of `body` under `secret`, in
/// constant time, with `timestamp` inside the window.
pub(super) fn verify(
    body: &[u8],
    (timestamp, signatures): (Option<i64>, Vec<String>),
    secret: &str,
    options: VerifySignatureOptions,
) -> bool {
    let Some(timestamp) = timestamp else {
        return false;
    };
    if options.tolerance_seconds > 0 {
        let current: f64 = options.now.unwrap_or_else(unix_time);
        #[expect(
            clippy::cast_precision_loss,
            reason = "timestamps and tolerance windows fit well within f64 mantissa precision"
        )]
        let (distance, limit): (f64, f64) = (
            (current - timestamp as f64).abs(),
            options.tolerance_seconds as f64,
        );
        if !distance.is_finite() || distance > limit {
            return false;
        }
    }
    signature(body, secret, timestamp).is_ok_and(|expected| {
        signatures
            .iter()
            .any(|candidate| compare_digest(expected.as_bytes(), candidate.as_bytes()))
    })
}
