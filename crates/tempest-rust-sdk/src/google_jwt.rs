//! The RS256 assertion of a Google service account, shared by the Firebase
//! credentials (`google-auth`'s) and the Google Drive token provider
//! (`PyJWT`'s): the two differ only in the claims and in the JSON spacing.

use rsa::PrivateKey;
use rsa::pkcs1::DecodeRsaPrivateKey;
use rsa::pkcs1v15::SigningKey;
use rsa::pkcs8::DecodePrivateKey;
use rsa::signature::{SignatureEncoding, Signer};
use serde_json::Value;
use sha2::Sha256;

use crate::encoding::{decode_base64_lenient, encode_base64};
use crate::python::dumps_ascii;

/// The bytes between the armor lines of a PEM document.
pub(crate) fn pem_der(pem: &str) -> Option<Vec<u8>> {
    decode_base64_lenient(
        pem.lines()
            .filter(|line| !line.starts_with("-----"))
            .collect::<String>()
            .as_bytes(),
    )
}

/// The RSA private key of a PKCS#8 or PKCS#1 document.
pub(crate) fn private_key(der: &[u8]) -> Option<PrivateKey> {
    PrivateKey::from_pkcs8_der(der)
        .or_else(|_| PrivateKey::from_pkcs1_der(der))
        .ok()
}

/// The compact JWS of `header` and `claims`, signed with `key`; `compact`
/// picks `PyJWT`'s JSON separators over `json.dumps`'s defaults.
pub(crate) fn sign_rs256(
    header: &Value,
    claims: &Value,
    compact: bool,
    key: &PrivateKey,
) -> String {
    let input: String = format!(
        "{}.{}",
        encode_base64(dumps_ascii(header, compact).as_bytes()),
        encode_base64(dumps_ascii(claims, compact).as_bytes())
    );
    let signature = SigningKey::<Sha256>::new(key.clone()).sign(input.as_bytes());
    format!("{input}.{}", encode_base64(&signature.to_vec()))
}
