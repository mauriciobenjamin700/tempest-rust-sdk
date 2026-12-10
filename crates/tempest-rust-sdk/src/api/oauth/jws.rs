//! JWK Sets and compact JWS as `PyJWT` reads them: the parts of `PyJWK`,
//! `PyJWKSet` and `PyJWS` that `OIDCTokenVerifier` relies on.
//!
//! The arithmetic is not ours: RSA is the `rsa` crate, P-256 ECDSA is
//! `p256`, Ed25519 is `ed25519-dalek`. What is ported is which key `PyJWT`
//! keeps, which segment it refuses, and the name of the error it raises.

use rsa::signature::Verifier;
use rsa::{BoxedUint, PublicKey as RsaPublicKey};
use serde_json::{Map, Value};
use sha2::{Sha256, Sha384, Sha512};

use crate::encoding::decode_base64_lenient;
use crate::python::is_truthy;

/// The largest RSA modulus accepted, in bits.
const RSA_MAX_BITS: usize = 16_384;

/// The algorithm names `PyJWT`'s `get_default_algorithms` knows.
///
/// Ported from `PyJWT`'s `jwt.algorithms.get_default_algorithms`.
const PYJWT_ALGORITHMS: [&str; 16] = [
    "none", "HS256", "HS384", "HS512", "RS256", "RS384", "RS512", "ES256", "ES256K", "ES384",
    "ES521", "ES512", "PS256", "PS384", "PS512", "EdDSA",
];

/// The algorithms this crate verifies.
pub(crate) const SUPPORTED_ALGORITHMS: [&str; 8] = [
    "RS256", "RS384", "RS512", "PS256", "PS384", "PS512", "ES256", "EdDSA",
];

/// The `PyJWT` exception a refused token maps to: its class name is the
/// `reason` the verifier reports.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum JwtError {
    /// `DecodeError`.
    Decode,
    /// `InvalidTokenError`.
    InvalidToken,
    /// `InvalidAlgorithmError`.
    InvalidAlgorithm,
    /// `InvalidKeyError`.
    InvalidKey,
    /// `InvalidSignatureError`.
    InvalidSignature,
    /// `MissingRequiredClaimError`.
    MissingRequiredClaim,
    /// `InvalidIssuedAtError`.
    InvalidIssuedAt,
    /// `ImmatureSignatureError`.
    ImmatureSignature,
    /// `ExpiredSignatureError`.
    ExpiredSignature,
    /// `InvalidIssuerError`.
    InvalidIssuer,
    /// `InvalidSubjectError`.
    InvalidSubject,
    /// `InvalidJTIError`.
    InvalidJti,
}

impl JwtError {
    /// The `PyJWT` class name.
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Decode => "DecodeError",
            Self::InvalidToken => "InvalidTokenError",
            Self::InvalidAlgorithm => "InvalidAlgorithmError",
            Self::InvalidKey => "InvalidKeyError",
            Self::InvalidSignature => "InvalidSignatureError",
            Self::MissingRequiredClaim => "MissingRequiredClaimError",
            Self::InvalidIssuedAt => "InvalidIssuedAtError",
            Self::ImmatureSignature => "ImmatureSignatureError",
            Self::ExpiredSignature => "ExpiredSignatureError",
            Self::InvalidIssuer => "InvalidIssuerError",
            Self::InvalidSubject => "InvalidSubjectError",
            Self::InvalidJti => "InvalidJTIError",
        }
    }
}

/// What a JWK verifies with.
#[derive(Debug)]
enum KeyMaterial {
    /// An RSA public key (`RS*`, `PS*`).
    Rsa(RsaPublicKey),
    /// A P-256 public key (`ES256`).
    P256(p256::ecdsa::VerifyingKey),
    /// An Ed25519 public key; `None` for 32 bytes that are no curve point,
    /// which `cryptography` loads and then never verifies.
    Ed25519(Option<ed25519_dalek::VerifyingKey>),
    /// A key `PyJWT` loads and this crate cannot verify with (an `HS*`
    /// secret, a P-384 point, an Ed448 key).
    Other,
}

/// One usable key of a JWK Set: `PyJWK`.
#[derive(Debug)]
pub(crate) struct Jwk {
    /// `kid`, as the set gave it.
    pub(crate) kid: Value,
    /// `use`, as the set gave it.
    pub(crate) public_key_use: Value,
    algorithm: String,
    material: KeyMaterial,
}

/// `PyJWT`'s `base64url_decode`: pad, then `urlsafe_b64decode` (lenient).
fn base64url_decode(text: &str) -> Option<Vec<u8>> {
    let padding: usize = (4 - text.len() % 4) % 4;
    let standard: Vec<u8> = text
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

/// A string member decoded with [`base64url_decode`].
fn member(jwk: &Map<String, Value>, name: &str) -> Option<Vec<u8>> {
    base64url_decode(jwk.get(name)?.as_str()?)
}

/// `PyJWK`'s algorithm: `alg` when truthy, else inferred from `kty`/`crv`.
fn algorithm_of(jwk: &Map<String, Value>, kty: &Value) -> Option<String> {
    if let Some(alg) = jwk.get("alg").filter(|alg| is_truthy(alg)) {
        return alg.as_str().map(str::to_owned);
    }
    let crv: Option<&Value> = jwk.get("crv");
    let crv_text: Option<&str> = crv.and_then(Value::as_str);
    let inferred: &str = match kty.as_str()? {
        "EC" if !crv.is_some_and(is_truthy) || crv_text == Some("P-256") => "ES256",
        "EC" => match crv_text? {
            "P-384" => "ES384",
            "P-521" => "ES512",
            "secp256k1" => "ES256K",
            _ => return None,
        },
        "RSA" => "RS256",
        "oct" => "HS256",
        "OKP" if crv_text == Some("Ed25519") => "EdDSA",
        _ => return None,
    };
    Some(inferred.to_owned())
}

/// `RSAAlgorithm.from_jwk` (the public half of a private key included).
fn rsa_material(jwk: &Map<String, Value>) -> Option<KeyMaterial> {
    if jwk.get("kty").and_then(Value::as_str) != Some("RSA") {
        return None;
    }
    let modulus: Vec<u8> = member(jwk, "n")?;
    let exponent: Vec<u8> = member(jwk, "e")?;
    RsaPublicKey::new_with_size_limits(
        BoxedUint::from_be_slice_vartime(&modulus),
        BoxedUint::from_be_slice_vartime(&exponent),
        RsaPublicKey::MIN_SIZE..=RSA_MAX_BITS,
    )
    .ok()
    .map(KeyMaterial::Rsa)
}

/// `ECAlgorithm.from_jwk`: the coordinate length of the curve, and the
/// point itself for P-256.
fn ec_material(jwk: &Map<String, Value>) -> Option<KeyMaterial> {
    if jwk.get("kty").and_then(Value::as_str) != Some("EC") {
        return None;
    }
    let x: Vec<u8> = member(jwk, "x")?;
    let y: Vec<u8> = member(jwk, "y")?;
    let size: usize = match jwk.get("crv").and_then(Value::as_str)? {
        "P-256" | "secp256k1" => 32,
        "P-384" => 48,
        "P-521" => 66,
        _ => return None,
    };
    if x.len() != size || y.len() != size {
        return None;
    }
    if let Some(private) = jwk.get("d")
        && base64url_decode(private.as_str()?)?.len() != size
    {
        return None;
    }
    if jwk.get("crv").and_then(Value::as_str) != Some("P-256") {
        return Some(KeyMaterial::Other);
    }
    let point: Vec<u8> = [&[0x04_u8][..], &x, &y].concat();
    p256::ecdsa::VerifyingKey::from_sec1_bytes(&point)
        .ok()
        .map(KeyMaterial::P256)
}

/// `OKPAlgorithm.from_jwk`.
fn okp_material(jwk: &Map<String, Value>) -> Option<KeyMaterial> {
    if jwk.get("kty").and_then(Value::as_str) != Some("OKP") {
        return None;
    }
    let curve: &str = jwk.get("crv").and_then(Value::as_str)?;
    let x: Vec<u8> = member(jwk, "x")?;
    match curve {
        "Ed25519" => {
            let bytes: [u8; 32] = x.try_into().ok()?;
            Some(KeyMaterial::Ed25519(
                ed25519_dalek::VerifyingKey::from_bytes(&bytes).ok(),
            ))
        }
        "Ed448" if x.len() == 57 => Some(KeyMaterial::Other),
        _ => None,
    }
}

/// `PyJWK(entry)`: `None` where `PyJWKSet` skips the entry.
pub(crate) fn parse_jwk(jwk: &Map<String, Value>) -> Option<Jwk> {
    let kty: &Value = jwk.get("kty").filter(|kty| is_truthy(kty))?;
    let algorithm: String = algorithm_of(jwk, kty)?;
    if !PYJWT_ALGORITHMS.contains(&algorithm.as_str()) {
        return None;
    }
    let material: KeyMaterial = match algorithm.as_str() {
        "none" => return None,
        "HS256" | "HS384" | "HS512" => {
            if jwk.get("kty").and_then(Value::as_str) != Some("oct") {
                return None;
            }
            member(jwk, "k")?;
            KeyMaterial::Other
        }
        "RS256" | "RS384" | "RS512" | "PS256" | "PS384" | "PS512" => rsa_material(jwk)?,
        "EdDSA" => okp_material(jwk)?,
        _ => ec_material(jwk)?,
    };
    Some(Jwk {
        kid: jwk.get("kid").cloned().unwrap_or(Value::Null),
        public_key_use: jwk.get("use").cloned().unwrap_or(Value::Null),
        algorithm,
        material,
    })
}

fn verify_pkcs1<D>(key: &RsaPublicKey, message: &[u8], signature: &[u8]) -> bool
where
    D: sha2::Digest + sha2::digest::const_oid::AssociatedOid,
{
    rsa::pkcs1v15::Signature::try_from(signature).is_ok_and(|signature| {
        rsa::pkcs1v15::VerifyingKey::<D>::new(key.clone())
            .verify(message, &signature)
            .is_ok()
    })
}

fn verify_pss<D>(key: &RsaPublicKey, message: &[u8], signature: &[u8]) -> bool
where
    D: sha2::Digest + sha2::digest::FixedOutputReset,
{
    rsa::pss::Signature::try_from(signature).is_ok_and(|signature| {
        rsa::pss::VerifyingKey::<D>::new(key.clone())
            .verify(message, &signature)
            .is_ok()
    })
}

impl Jwk {
    /// `PyJWS._verify_signature` with this key: the token's `alg` must be
    /// the key's, then the signature must hold.
    pub(crate) fn verify(
        &self,
        alg: &str,
        message: &[u8],
        signature: &[u8],
    ) -> Result<(), JwtError> {
        if alg != self.algorithm {
            return Err(JwtError::InvalidAlgorithm);
        }
        let valid: bool = match (&self.material, alg) {
            (KeyMaterial::Rsa(key), "RS256") => verify_pkcs1::<Sha256>(key, message, signature),
            (KeyMaterial::Rsa(key), "RS384") => verify_pkcs1::<Sha384>(key, message, signature),
            (KeyMaterial::Rsa(key), "RS512") => verify_pkcs1::<Sha512>(key, message, signature),
            (KeyMaterial::Rsa(key), "PS256") => verify_pss::<Sha256>(key, message, signature),
            (KeyMaterial::Rsa(key), "PS384") => verify_pss::<Sha384>(key, message, signature),
            (KeyMaterial::Rsa(key), "PS512") => verify_pss::<Sha512>(key, message, signature),
            (KeyMaterial::P256(key), "ES256") => p256::ecdsa::Signature::from_slice(signature)
                .is_ok_and(|signature| key.verify(message, &signature).is_ok()),
            (KeyMaterial::Ed25519(key), "EdDSA") => key.as_ref().is_some_and(|key| {
                ed25519_dalek::Signature::from_slice(signature)
                    .is_ok_and(|signature| key.verify(message, &signature).is_ok())
            }),
            _ => return Err(JwtError::InvalidKey),
        };
        if valid {
            Ok(())
        } else {
            Err(JwtError::InvalidSignature)
        }
    }
}

/// The URL-safe alphabet `PyJWS` checks a segment against.
fn is_base64url(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_'
}

/// `PyJWS._decode_base64url_segment`: at most two `=`, only on a padded
/// length, only alphabet characters, and the canonical encoding.
fn decode_segment(segment: &str) -> Result<Vec<u8>, JwtError> {
    let stripped: &str = segment.trim_end_matches('=');
    let padding: usize = segment.len() - stripped.len();
    if padding > 2 || (padding > 0 && !segment.len().is_multiple_of(4)) {
        return Err(JwtError::Decode);
    }
    if stripped.len() % 4 == 1 || !stripped.bytes().all(is_base64url) {
        return Err(JwtError::Decode);
    }
    let decoded: Vec<u8> = base64url_decode(stripped).ok_or(JwtError::Decode)?;
    if crate::encoding::encode_base64_standard(&decoded)
        .trim_end_matches('=')
        .replace('+', "-")
        .replace('/', "_")
        != stripped
    {
        return Err(JwtError::Decode);
    }
    Ok(decoded)
}

/// A compact JWS split and decoded: `PyJWS._load`.
#[derive(Debug)]
pub(crate) struct Jws {
    /// The protected header.
    pub(crate) header: Map<String, Value>,
    /// The payload bytes (empty with `b64: false`).
    pub(crate) payload: Vec<u8>,
    /// `<header>.<payload>`, the signed bytes.
    pub(crate) signing_input: String,
    /// The signature bytes.
    pub(crate) signature: Vec<u8>,
}

impl Jws {
    /// `PyJWS._load` then `_validate_headers`.
    pub(crate) fn load(token: &str) -> Result<Self, JwtError> {
        let (signing_input, crypto) = token.rsplit_once('.').ok_or(JwtError::Decode)?;
        let (header_segment, payload_segment) =
            signing_input.split_once('.').ok_or(JwtError::Decode)?;
        let header_bytes: Vec<u8> = decode_segment(header_segment)?;
        let Ok(Value::Object(header)) = serde_json::from_slice::<Value>(&header_bytes) else {
            return Err(JwtError::Decode);
        };
        let payload: Vec<u8> = if header.get("b64") == Some(&Value::Bool(false)) {
            if !payload_segment.is_empty() {
                return Err(JwtError::Decode);
            }
            Vec::new()
        } else {
            decode_segment(payload_segment)?
        };
        let signature: Vec<u8> = decode_segment(crypto)?;
        validate_headers(&header)?;
        Ok(Self {
            header,
            payload,
            signing_input: signing_input.to_owned(),
            signature,
        })
    }
}

/// `PyJWS._validate_headers`: a string `kid`, and a `crit` naming only
/// `b64`, which must be present.
fn validate_headers(header: &Map<String, Value>) -> Result<(), JwtError> {
    if header.get("kid").is_some_and(|kid| !kid.is_string()) {
        return Err(JwtError::InvalidToken);
    }
    let Some(crit) = header.get("crit") else {
        return Ok(());
    };
    let extensions: &Vec<Value> = crit
        .as_array()
        .filter(|items| !items.is_empty())
        .ok_or(JwtError::InvalidToken)?;
    for extension in extensions {
        let name: &str = extension.as_str().ok_or(JwtError::InvalidToken)?;
        if name != "b64" || !header.contains_key(name) {
            return Err(JwtError::InvalidToken);
        }
    }
    Ok(())
}

/// Python's `int(value)` on a claim, as a float: a number truncated, a
/// `bool` as `0`/`1`, a string of decimal digits; `None` where `int`
/// raises.
fn python_int(value: &Value) -> Option<f64> {
    match value {
        Value::Bool(flag) => Some(f64::from(u8::from(*flag))),
        Value::Number(number) => number
            .as_f64()
            .filter(|float| float.is_finite())
            .map(f64::trunc),
        Value::String(text) => {
            let trimmed: &str = text.trim();
            let digits: &str = trimmed.strip_prefix(['+', '-']).unwrap_or(trimmed);
            let well_formed: bool = !digits.is_empty()
                && digits.split('_').all(|group| {
                    !group.is_empty() && group.bytes().all(|byte| byte.is_ascii_digit())
                });
            if !well_formed {
                return None;
            }
            trimmed.replace('_', "").parse::<f64>().ok()
        }
        _ => None,
    }
}

/// The claim checks of `PyJWT.decode` with `verify_aud` off.
pub(crate) struct ClaimRules<'a> {
    /// Claims that must be present and not `null`, in order.
    pub(crate) required: &'a [String],
    /// The `iss` the token must carry.
    pub(crate) issuer: &'a str,
    /// Seconds of tolerance on `iat`, `nbf` and `exp`.
    pub(crate) leeway: f64,
    /// The wall clock, in seconds since the epoch.
    pub(crate) now: f64,
}

impl ClaimRules<'_> {
    /// `PyJWT._decode_payload` then `_validate_claims`.
    pub(crate) fn validate(&self, payload: &[u8]) -> Result<Map<String, Value>, JwtError> {
        let Ok(Value::Object(claims)) = serde_json::from_slice::<Value>(payload) else {
            return Err(JwtError::Decode);
        };
        for claim in self.required {
            if claims.get(claim).is_none_or(Value::is_null) {
                return Err(JwtError::MissingRequiredClaim);
            }
        }
        if let Some(iat) = claims.get("iat")
            && python_int(iat).ok_or(JwtError::InvalidIssuedAt)? > self.now + self.leeway
        {
            return Err(JwtError::ImmatureSignature);
        }
        if let Some(nbf) = claims.get("nbf")
            && python_int(nbf).ok_or(JwtError::Decode)? > self.now + self.leeway
        {
            return Err(JwtError::ImmatureSignature);
        }
        if let Some(exp) = claims.get("exp")
            && python_int(exp).ok_or(JwtError::Decode)? <= self.now - self.leeway
        {
            return Err(JwtError::ExpiredSignature);
        }
        match claims.get("iss") {
            None => return Err(JwtError::MissingRequiredClaim),
            Some(Value::String(iss)) if iss == self.issuer => {}
            Some(_) => return Err(JwtError::InvalidIssuer),
        }
        if claims.get("sub").is_some_and(|sub| !sub.is_string()) {
            return Err(JwtError::InvalidSubject);
        }
        if claims.get("jti").is_some_and(|jti| !jti.is_string()) {
            return Err(JwtError::InvalidJti);
        }
        Ok(claims)
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::{decode_segment, python_int};

    #[test]
    fn claims_convert_like_python_int() {
        assert_eq!(python_int(&json!(" -1_000 ")), Some(-1000.0));
        assert_eq!(python_int(&json!("1__0")), None);
        assert_eq!(python_int(&json!("1.5")), None);
        assert_eq!(python_int(&json!(2.9)), Some(2.0));
        assert_eq!(python_int(&json!(-2.9)), Some(-2.0));
        assert_eq!(python_int(&json!(true)), Some(1.0));
        assert_eq!(python_int(&json!(null)), None);
        assert_eq!(python_int(&json!([1])), None);
    }

    #[test]
    fn segments_decode_only_canonically() {
        assert_eq!(decode_segment("YQ").unwrap(), b"a");
        assert_eq!(decode_segment("YQ==").unwrap(), b"a");
        assert!(decode_segment("YR").is_err());
        assert!(decode_segment("YQ=").is_err());
        assert!(decode_segment("Y").is_err());
        assert!(decode_segment("Y+Q").is_err());
    }
}
