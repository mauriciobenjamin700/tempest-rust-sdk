//! Single-use opaque tokens, hashed at rest.
//!
//! Port of `tempest_fastapi_sdk.utils.opaque_token`. For a secret mailed
//! to a user and presented back later (password reset, e-mail
//! verification, magic link, invitation, raw API key): the plaintext is
//! shown once, only its SHA-256 digest is persisted, so a database leak
//! exposes no usable token.

use std::fmt::Write;

use sha2::{Digest, Sha256};

use crate::encoding::encode_base64;

/// Entropy, in bytes, of a token from [`generate_opaque_token`] when the
/// caller has no reason to pick another: 32 bytes, 43 characters.
///
/// Ported from `tempest_fastapi_sdk.utils.opaque_token`'s `_DEFAULT_NBYTES`.
pub const DEFAULT_OPAQUE_TOKEN_BYTES: usize = 32;

/// The SHA-256 hex digest (64 lowercase characters) of a token's UTF-8
/// plaintext.
///
/// ```
/// use tempest_rust_sdk::auth::hash_opaque_token;
///
/// assert_eq!(
///     hash_opaque_token("abc"),
///     "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
/// );
/// ```
#[must_use]
pub fn hash_opaque_token(plaintext: &str) -> String {
    let digest = Sha256::digest(plaintext.as_bytes());
    digest
        .iter()
        .fold(String::with_capacity(64), |mut text, byte| {
            let _ = write!(text, "{byte:02x}");
            text
        })
}

/// A random URL-safe token of `nbytes` bytes of entropy and its digest:
/// `(plaintext, token_hash)`, as Python's `secrets.token_urlsafe`.
///
/// Show `plaintext` to the user once; persist only `token_hash`.
///
/// ```
/// use tempest_rust_sdk::auth::{
///     DEFAULT_OPAQUE_TOKEN_BYTES, generate_opaque_token, verify_opaque_token,
/// };
///
/// let (plaintext, token_hash) = generate_opaque_token(DEFAULT_OPAQUE_TOKEN_BYTES);
/// assert_eq!(plaintext.len(), 43);
/// assert!(verify_opaque_token(&plaintext, &token_hash));
/// ```
#[must_use]
pub fn generate_opaque_token(nbytes: usize) -> (String, String) {
    let mut bytes: Vec<u8> = vec![0; nbytes];
    let _ = getrandom::fill(&mut bytes);
    let plaintext: String = encode_base64(&bytes);
    let token_hash: String = hash_opaque_token(&plaintext);
    (plaintext, token_hash)
}

/// Whether `plaintext` hashes to `token_hash`, compared in constant time.
#[must_use]
pub fn verify_opaque_token(plaintext: &str, token_hash: &str) -> bool {
    constant_time_eq(
        hash_opaque_token(plaintext).as_bytes(),
        token_hash.as_bytes(),
    )
}

/// Compare two byte strings in time that depends only on their lengths:
/// `hmac.compare_digest`.
pub(crate) fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
    if left.len() != right.len() {
        return false;
    }
    left.iter()
        .zip(right)
        .fold(0_u8, |difference, (a, b)| difference | (a ^ b))
        == 0
}
