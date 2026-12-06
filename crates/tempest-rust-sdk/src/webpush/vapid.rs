//! The VAPID key and its ES256 JWT, as `py_vapid` 1.9.4 (`Vapid02`) reads
//! and signs them.

use std::path::Path;

use p256::SecretKey;
use p256::ecdsa::signature::Signer;
use p256::ecdsa::{Signature, SigningKey};
use p256::pkcs8::DecodePrivateKey;
use serde_json::{Map, Value};

use crate::encoding::{decode_base64_lenient, encode_base64};
use crate::python::dumps_compact;

/// The JWT header `py_vapid` writes, byte for byte.
const JWT_HEADER: &str = r#"{"typ":"JWT","alg":"ES256"}"#;

/// `base64.urlsafe_b64decode` after `py_vapid`'s re-padding: the URL-safe
/// alphabet mapped back to the standard one, then `CPython`'s lenient
/// decoder (characters outside the alphabet skipped).
pub(crate) fn b64url_decode(text: &str) -> Option<Vec<u8>> {
    let standard: String = text.replace('-', "+").replace('_', "/");
    let padded: String = format!("{standard}{}", &"===="[standard.len() % 4..]);
    decode_base64_lenient(padded.as_bytes())
}

/// A P-256 key from DER: PKCS#8 or SEC1 (`load_der_private_key`).
fn from_der(der: &[u8]) -> Option<SecretKey> {
    SecretKey::from_pkcs8_der(der)
        .ok()
        .or_else(|| SecretKey::from_sec1_der(der).ok())
}

/// `Vapid.from_string`: newlines dropped, URL-safe base64 of a raw 32-byte
/// scalar or of a DER key.
fn from_string(text: &str) -> Option<SecretKey> {
    let joined: String = text.replace('\n', "");
    let bytes: Vec<u8> = b64url_decode(&joined)?;
    if bytes.len() == 32 {
        return SecretKey::from_slice(&bytes).ok();
    }
    from_der(&bytes)
}

/// `Vapid.from_file`: a PEM file (the lines between the armor joined) or
/// the URL-safe base64 of a DER key.
fn from_file(text: &str) -> Option<SecretKey> {
    if text.contains("-----BEGIN") {
        let lines: Vec<&str> = text.lines().collect();
        let body: String = lines
            .get(1..lines.len().saturating_sub(1))
            .unwrap_or_default()
            .concat();
        return from_der(&b64url_decode(&body)?);
    }
    from_der(&b64url_decode(text)?)
}

/// Load the VAPID private key as `pywebpush.webpush` does: a path to an
/// existing file is read (PEM or base64 DER), anything else is the key
/// itself (raw scalar or DER, URL-safe base64).
pub(crate) fn load_private_key(key: &str) -> Option<SecretKey> {
    let path: &Path = Path::new(key);
    if !key.is_empty() && path.is_file() {
        return from_file(&std::fs::read_to_string(path).ok()?);
    }
    from_string(key)
}

/// The `Authorization` header of a push: `vapid t=<jwt>,k=<public key>`.
///
/// The claims are serialized as `py_vapid` does (`sort_keys`, compact,
/// ASCII-only); the signature is ES256 in the JOSE `r || s` form. ECDSA
/// here is RFC 6979 (deterministic), where `cryptography` draws a random
/// nonce: both verify with the same key.
pub(crate) fn authorization(key: &SecretKey, claims: &Map<String, Value>) -> String {
    let mut sorted: Vec<(&String, &Value)> = claims.iter().collect();
    sorted.sort_by(|left, right| left.0.cmp(right.0));
    let ordered: Map<String, Value> = sorted
        .into_iter()
        .map(|(name, value)| (name.clone(), value.clone()))
        .collect();
    let payload: String = dumps_compact(&Value::Object(ordered), true);
    let signing_input: String = format!(
        "{}.{}",
        encode_base64(JWT_HEADER.as_bytes()),
        encode_base64(payload.as_bytes())
    );
    let signature: Signature = SigningKey::from(key).sign(signing_input.as_bytes());
    format!(
        "vapid t={signing_input}.{},k={}",
        encode_base64(&signature.to_bytes()),
        encode_base64(&super::ece::public_point(key))
    )
}

#[cfg(test)]
mod tests {
    use super::{b64url_decode, from_file, from_string};

    #[test]
    fn base64_is_decoded_with_or_without_padding() {
        assert_eq!(b64url_decode("AQ"), Some(vec![1]));
        assert_eq!(b64url_decode("AQ=="), Some(vec![1]));
        assert_eq!(b64url_decode("-_8"), Some(vec![0xfb, 0xff]));
        assert_eq!(b64url_decode("A"), None);
    }

    #[test]
    fn keys_that_are_neither_raw_nor_der_are_refused() {
        assert!(from_string("").is_none());
        assert!(from_string("AQID").is_none());
        assert!(from_file("-----BEGIN X-----\n-----END X-----").is_none());
    }
}
