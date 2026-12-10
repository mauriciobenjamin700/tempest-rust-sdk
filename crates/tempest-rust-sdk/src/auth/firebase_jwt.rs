//! The token and key parsing of `FirebaseAuth`: `google.auth.jwt`'s
//! unverified decode and the JWKS of Google's signing keys.

use axum::http::header::CACHE_CONTROL;
use rsa::{BoxedUint, PublicKey as RsaPublicKey};
use serde_json::{Map, Value};

use crate::encoding::decode_base64_lenient;
use crate::http_client::HttpResponse;

const RSA_MAX_BITS: usize = 16_384;

/// A token split and decoded, nothing verified.
pub(super) struct Decoded {
    pub(super) header: Map<String, Value>,
    pub(super) payload: Map<String, Value>,
    pub(super) signed_section: String,
    pub(super) signature: Vec<u8>,
}

/// `google.auth.jwt._unverified_decode`: three segments, each read with
/// [`padded_urlsafe_b64decode`], header and payload JSON objects.
pub(super) fn decode_unverified(token: &str) -> Option<Decoded> {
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

/// The RSA keys of a JWKS, by `kid`; an entry that is no RSA key is
/// skipped.
pub(super) fn parse_jwks(jwks: &Value) -> Vec<(String, RsaPublicKey)> {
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
pub(super) fn max_age(response: &HttpResponse) -> Option<u64> {
    let header: &str = response.headers.get(CACHE_CONTROL)?.to_str().ok()?;
    header
        .split(',')
        .filter_map(|directive| directive.trim().strip_prefix("max-age="))
        .find_map(|value| value.trim().parse::<u64>().ok())
        .filter(|seconds| *seconds > 0)
}
