//! COSE public keys and the three signature checks: the port of the
//! `ES256`, `EdDSA` and `RS256` classes of `fido2.cose`.
//!
//! The arithmetic is not ours: P-256 ECDSA is the `p256` crate, Ed25519 is
//! `ed25519-dalek` and RSASSA-PKCS1-v1_5 is `rsa` (D41). This module only
//! reads the COSE map as `fido2` does and picks the check.

use ed25519_dalek::Verifier;
use rsa::pkcs1v15::{Signature as RsaSignature, VerifyingKey as RsaVerifyingKey};
use rsa::{BoxedUint, PublicKey as RsaPublicKey};
use sha2::Sha256;

use super::cbor::Cbor;

/// `ES256`: ECDSA on P-256 with SHA-256. Ported from `fido2`'s
/// `ES256.ALGORITHM`.
pub const COSE_ES256: i64 = -7;

/// `EdDSA` (Ed25519). Ported from `fido2`'s `EdDSA.ALGORITHM`.
pub const COSE_EDDSA: i64 = -8;

/// `RS256`: RSASSA-PKCS1-v1_5 with SHA-256. Ported from `fido2`'s
/// `RS256.ALGORITHM`.
pub const COSE_RS256: i64 = -257;

/// `ESP256`, the fully specified name of [`COSE_ES256`]. Ported from
/// `fido2`'s `ESP256.ALGORITHM`.
const COSE_ESP256: i128 = -9;

/// `Ed25519`, the fully specified name of [`COSE_EDDSA`]. Ported from
/// `fido2`'s `Ed25519.ALGORITHM`.
const COSE_ED25519: i128 = -19;

/// The algorithms the registration options offer, in `fido2`'s order:
/// the subset of `CoseKey.supported_algorithms()` this crate verifies.
pub const SUPPORTED_ALGORITHMS: [i64; 3] = [COSE_ES256, COSE_EDDSA, COSE_RS256];

/// Largest RSA modulus accepted, in bits. `cryptography` sets no ceiling;
/// 16384 bits covers every authenticator on the market. The floor is the
/// `rsa` crate's `MIN_SIZE`.
const RSA_MAX_BITS: usize = 16_384;

/// What the key under a COSE map verifies with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CoseAlgorithm {
    Es256,
    EdDsa,
    Rs256,
}

/// The algorithm a COSE map names, `None` for one this crate does not
/// verify. `Err` where `fido2`'s `CoseKey.parse` raises: not a map, or a
/// falsy `alg`.
pub(crate) fn algorithm(key: &Cbor) -> Result<Option<CoseAlgorithm>, ()> {
    if !matches!(key, Cbor::Map(_)) {
        return Err(());
    }
    match key.get(3) {
        None | Some(Cbor::Int(0) | Cbor::Bool(false)) => Err(()),
        Some(Cbor::Text(text)) if text.is_empty() => Err(()),
        Some(Cbor::Bytes(bytes)) if bytes.is_empty() => Err(()),
        Some(Cbor::Array(items)) if items.is_empty() => Err(()),
        Some(Cbor::Map(entries)) if entries.is_empty() => Err(()),
        Some(Cbor::Int(alg)) => Ok(match *alg {
            alg if alg == i128::from(COSE_ES256) || alg == COSE_ESP256 => {
                Some(CoseAlgorithm::Es256)
            }
            alg if alg == i128::from(COSE_EDDSA) || alg == COSE_ED25519 => {
                Some(CoseAlgorithm::EdDsa)
            }
            alg if alg == i128::from(COSE_RS256) => Some(CoseAlgorithm::Rs256),
            _ => None,
        }),
        Some(_) => Ok(None),
    }
}

fn bytes(key: &Cbor, label: i128) -> Option<&[u8]> {
    match key.get(label)? {
        Cbor::Bytes(bytes) => Some(bytes),
        _ => None,
    }
}

/// Python's `bytes2int(...)` as a fixed-width big-endian coordinate.
fn coordinate(value: &[u8]) -> Option<[u8; 32]> {
    let start: usize = value
        .iter()
        .position(|byte| *byte != 0)
        .unwrap_or(value.len());
    let digits: &[u8] = &value[start..];
    let mut out: [u8; 32] = [0; 32];
    out.get_mut(32usize.checked_sub(digits.len())?..)?
        .copy_from_slice(digits);
    Some(out)
}

fn verify_es256(key: &Cbor, message: &[u8], signature: &[u8]) -> bool {
    if key.get(-1) != Some(&Cbor::Int(1)) {
        return false;
    }
    let (Some(x), Some(y)) = (
        bytes(key, -2).and_then(coordinate),
        bytes(key, -3).and_then(coordinate),
    ) else {
        return false;
    };
    let mut point: Vec<u8> = Vec::with_capacity(65);
    point.push(0x04);
    point.extend_from_slice(&x);
    point.extend_from_slice(&y);
    let (Ok(verifying), Ok(signature)) = (
        p256::ecdsa::VerifyingKey::from_sec1_bytes(&point),
        p256::ecdsa::Signature::from_der(signature),
    ) else {
        return false;
    };
    verifying.verify(message, &signature).is_ok()
}

fn verify_eddsa(key: &Cbor, message: &[u8], signature: &[u8]) -> bool {
    if key.get(-1) != Some(&Cbor::Int(6)) {
        return false;
    }
    let Some(public) = bytes(key, -2).and_then(|value| <[u8; 32]>::try_from(value).ok()) else {
        return false;
    };
    let (Ok(verifying), Ok(signature)) = (
        ed25519_dalek::VerifyingKey::from_bytes(&public),
        ed25519_dalek::Signature::from_slice(signature),
    ) else {
        return false;
    };
    verifying.verify(message, &signature).is_ok()
}

/// The RSA public key of a COSE map, `None` outside 1024..=16384 bits.
fn rsa_public_key(key: &Cbor) -> Option<RsaPublicKey> {
    let (Some(modulus), Some(exponent)) = (bytes(key, -1), bytes(key, -2)) else {
        return None;
    };
    RsaPublicKey::new_with_size_limits(
        BoxedUint::from_be_slice_vartime(modulus),
        BoxedUint::from_be_slice_vartime(exponent),
        RsaPublicKey::MIN_SIZE..=RSA_MAX_BITS,
    )
    .ok()
}

fn verify_rs256(key: &Cbor, message: &[u8], signature: &[u8]) -> bool {
    let (Some(public), Ok(signature)) = (rsa_public_key(key), RsaSignature::try_from(signature))
    else {
        return false;
    };
    RsaVerifyingKey::<Sha256>::new(public)
        .verify(message, &signature)
        .is_ok()
}

/// Check `signature` over `message` with the public key of a COSE map:
/// Python's `CoseKey.parse(key).verify(message, signature)`, `false`
/// wherever it raises.
pub(crate) fn verify(key: &Cbor, message: &[u8], signature: &[u8]) -> bool {
    match algorithm(key) {
        Ok(Some(CoseAlgorithm::Es256)) => verify_es256(key, message, signature),
        Ok(Some(CoseAlgorithm::EdDsa)) => verify_eddsa(key, message, signature),
        Ok(Some(CoseAlgorithm::Rs256)) => verify_rs256(key, message, signature),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::{Cbor, CoseAlgorithm, algorithm, rsa_public_key, verify};

    fn rsa_key(bits: usize) -> Cbor {
        let mut modulus: Vec<u8> = vec![0xff; bits / 8];
        if let Some(last) = modulus.last_mut() {
            *last = 0xfd;
        }
        Cbor::Map(vec![
            (Cbor::Int(1), Cbor::Int(3)),
            (Cbor::Int(3), Cbor::Int(-257)),
            (Cbor::Int(-1), Cbor::Bytes(modulus)),
            (Cbor::Int(-2), Cbor::Bytes(vec![1, 0, 1])),
        ])
    }

    #[test]
    fn rsa_moduli_outside_1024_to_16384_bits_are_refused() {
        assert!(rsa_public_key(&rsa_key(512)).is_none());
        assert!(rsa_public_key(&rsa_key(1024)).is_some());
        assert!(rsa_public_key(&rsa_key(2048)).is_some());
        assert!(rsa_public_key(&rsa_key(16_384)).is_some());
        assert!(rsa_public_key(&rsa_key(16_392)).is_none());
        assert!(!verify(&rsa_key(512), b"message", &[0; 64]));
    }

    #[test]
    fn only_three_algorithms_are_verified() {
        let with = |alg: i128| Cbor::Map(vec![(Cbor::Int(3), Cbor::Int(alg))]);
        assert_eq!(algorithm(&with(-7)), Ok(Some(CoseAlgorithm::Es256)));
        assert_eq!(algorithm(&with(-9)), Ok(Some(CoseAlgorithm::Es256)));
        assert_eq!(algorithm(&with(-19)), Ok(Some(CoseAlgorithm::EdDsa)));
        assert_eq!(algorithm(&with(-35)), Ok(None));
        assert_eq!(algorithm(&with(-37)), Ok(None));
        assert_eq!(algorithm(&with(0)), Err(()));
        assert_eq!(algorithm(&Cbor::Int(1)), Err(()));
        assert!(!verify(&with(-35), b"message", b"signature"));
    }
}
