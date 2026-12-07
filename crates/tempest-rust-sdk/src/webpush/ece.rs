//! `aes128gcm` content encoding for Web Push: RFC 8188 records with the
//! RFC 8291 key derivation, as `http_ece.encrypt` writes them.
//!
//! The sender draws an ephemeral P-256 key and a 16-byte salt, agrees a
//! secret with the browser's `p256dh` key (ECDH), mixes in the browser's
//! `auth` secret, and derives the content key and nonce with HKDF-SHA256.
//! The body is the RFC 8188 header (salt, record size, the ephemeral public
//! key as key id) followed by the records.

use aes_gcm::aead::{Aead, Payload};
use aes_gcm::{Aes128Gcm, KeyInit, Nonce};
use hmac::{Hmac, Mac};
use p256::elliptic_curve::sec1::ToSec1Point;
use p256::{PublicKey, SecretKey};
use sha2::Sha256;

/// Record size `http_ece` and `pywebpush` use: 4096 bytes per record.
pub(crate) const RECORD_SIZE: usize = 4096;

/// Bytes a record adds to its plaintext: the delimiter and the GCM tag.
const RECORD_OVERHEAD: usize = 17;

/// Why the body could not be encrypted for this subscription.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum EceError {
    /// The browser key is not a point on P-256.
    InvalidReceiverKey,
}

/// HKDF-SHA256 (RFC 5869) for an output of at most 32 bytes: one
/// expansion block.
fn hkdf(salt: &[u8], ikm: &[u8], info: &[u8], length: usize) -> Vec<u8> {
    let mut extract =
        <Hmac<Sha256> as hmac::KeyInit>::new_from_slice(salt).expect("HMAC takes any key");
    extract.update(ikm);
    let prk = extract.finalize().into_bytes();
    let mut expand =
        <Hmac<Sha256> as hmac::KeyInit>::new_from_slice(&prk).expect("HMAC takes any key");
    expand.update(info);
    expand.update(&[1]);
    expand.finalize().into_bytes()[..length].to_vec()
}

/// The uncompressed SEC1 encoding of `key`'s public point.
pub(crate) fn public_point(key: &SecretKey) -> Vec<u8> {
    key.public_key().to_sec1_point(false).as_bytes().to_vec()
}

/// The nonce of record `counter`: the base nonce with the counter `XOR`ed
/// into its last eight bytes, as `http_ece.iv`.
fn record_nonce(base: &[u8], counter: u64) -> [u8; 12] {
    let mut nonce: [u8; 12] = [0; 12];
    nonce.copy_from_slice(base);
    let mut tail: [u8; 8] = [0; 8];
    tail.copy_from_slice(&base[4..]);
    let mixed: u64 = u64::from_be_bytes(tail) ^ counter;
    nonce[4..].copy_from_slice(&mixed.to_be_bytes());
    nonce
}

/// Encrypt `content` for the browser key `receiver` (uncompressed point)
/// and auth secret `auth`, with the ephemeral key and salt given.
///
/// The plaintext is cut into records of `RECORD_SIZE - 17` bytes, each
/// followed by `0x01`, the last by `0x02`, exactly as `http_ece` does: no
/// padding, and no record at all for an empty `content`.
pub(crate) fn encrypt(
    content: &[u8],
    receiver: &[u8],
    auth: &[u8],
    ephemeral: &SecretKey,
    salt: &[u8; 16],
) -> Result<Vec<u8>, EceError> {
    let receiver_key: PublicKey =
        PublicKey::from_sec1_bytes(receiver).map_err(|_| EceError::InvalidReceiverKey)?;
    let shared =
        p256::ecdh::diffie_hellman(ephemeral.to_nonzero_scalar(), receiver_key.as_affine());
    let sender: Vec<u8> = public_point(ephemeral);
    let mut key_info: Vec<u8> = b"WebPush: info\x00".to_vec();
    key_info.extend_from_slice(receiver);
    key_info.extend_from_slice(&sender);
    let secret: Vec<u8> = hkdf(auth, shared.raw_secret_bytes(), &key_info, 32);
    let key: Vec<u8> = hkdf(salt, &secret, b"Content-Encoding: aes128gcm\x00", 16);
    let nonce: Vec<u8> = hkdf(salt, &secret, b"Content-Encoding: nonce\x00", 12);
    let cipher: Aes128Gcm = Aes128Gcm::new_from_slice(&key).expect("a 16-byte key");
    let chunk: usize = RECORD_SIZE - RECORD_OVERHEAD;
    let mut body: Vec<u8> = Vec::with_capacity(content.len() + 86 + content.len() / chunk * 17);
    body.extend_from_slice(salt);
    body.extend_from_slice(&u32::try_from(RECORD_SIZE).unwrap_or(u32::MAX).to_be_bytes());
    body.push(u8::try_from(sender.len()).unwrap_or(u8::MAX));
    body.extend_from_slice(&sender);
    for (counter, start) in (0..content.len()).step_by(chunk).enumerate() {
        let end: usize = (start + chunk).min(content.len());
        let mut record: Vec<u8> = content[start..end].to_vec();
        record.push(if start + chunk >= content.len() { 2 } else { 1 });
        let record_nonce: [u8; 12] = record_nonce(&nonce, counter as u64);
        let sealed: Vec<u8> = cipher
            .encrypt(
                &Nonce::from(record_nonce),
                Payload {
                    msg: &record,
                    aad: b"",
                },
            )
            .expect("AES-GCM seals any record");
        body.extend_from_slice(&sealed);
    }
    Ok(body)
}

#[cfg(test)]
mod tests {
    use p256::SecretKey;

    use super::{encrypt, hkdf, public_point};

    fn unhex(text: &str) -> Vec<u8> {
        (0..text.len())
            .step_by(2)
            .map(|index| u8::from_str_radix(&text[index..index + 2], 16).expect("hex"))
            .collect()
    }

    fn unb64(text: &str) -> Vec<u8> {
        crate::webpush::vapid::b64url_decode(text).expect("base64")
    }

    #[test]
    fn hkdf_matches_rfc_5869_case_1() {
        let okm: Vec<u8> = hkdf(
            &unhex("000102030405060708090a0b0c"),
            &unhex("0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b"),
            &unhex("f0f1f2f3f4f5f6f7f8f9"),
            32,
        );
        assert_eq!(
            okm,
            unhex("3cb25f25faacd57a90434f64d0362f2a2d2d0a90cf1a5a4c5db02d56ecc4c5bf")
        );
    }

    #[test]
    fn encrypt_matches_the_rfc_8291_example() {
        let ephemeral: SecretKey =
            SecretKey::from_slice(&unb64("yfWPiYE-n46HLnH0KqZOF1fJJU3MYrct3AELtAQ-oRw"))
                .expect("key");
        assert_eq!(
            public_point(&ephemeral),
            unb64(
                "BP4z9KsN6nGRTbVYI_c7VJSPQTBtkgcy27mlmlMoZIIgDll6e3vCYLocInmYWAmS6TlzAC8wEqKK6PBru3jl7A8"
            )
        );
        let salt: [u8; 16] = unb64("DGv6ra1nlYgDCS1FRnbzlw")
            .try_into()
            .expect("16 bytes");
        let body: Vec<u8> = encrypt(
            b"When I grow up, I want to be a watermelon",
            &unb64(
                "BCVxsr7N_eNgVRqvHtD0zTZsEc6-VV-JvLexhqUzORcxaOzi6-AYWXvTBHm4bjyPjs7Vd8pZGH6SRpkNtoIAiw4",
            ),
            &unb64("BTBZMqHH6r4Tts7J_aSIgg"),
            &ephemeral,
            &salt,
        )
        .expect("encrypts");
        assert_eq!(
            body,
            unb64(
                "DGv6ra1nlYgDCS1FRnbzlwAAEABBBP4z9KsN6nGRTbVYI_c7VJSPQTBtkgcy27mlmlMoZIIgDll6e3vCYLocInmYWAmS6TlzAC8wEqKK6PBru3jl7A_yl95bQpu6cVPTpK4Mqgkf1CXztLVBSt2Ks3oZwbuwXPXLWyouBWLVWGNWQexSgSxsj_Qulcy4a-fN"
            )
        );
    }
}
