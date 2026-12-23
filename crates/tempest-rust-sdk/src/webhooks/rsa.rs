//! Python's `RSAWebhookSignatureVerifier`: a provider that signs with its
//! private key and publishes the public one.

use std::fmt;

use rsa::PublicKey;
use rsa::pkcs1::DecodeRsaPublicKey;
use rsa::pkcs1v15::{Signature, VerifyingKey};
use rsa::pkcs8::DecodePublicKey;
use rsa::signature::Verifier;
use sha2::{Sha256, Sha384, Sha512};

use super::WebhookConfigError;
use crate::encoding::{decode_base64_lenient, decode_base64_validated};

/// The hash of an RSA signature.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum RsaWebhookAlgorithm {
    /// `"sha256"`.
    #[default]
    Sha256,
    /// `"sha384"`.
    Sha384,
    /// `"sha512"`.
    Sha512,
}

/// The keyword arguments of `RSAWebhookSignatureVerifier`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RsaWebhookSignatureVerifierOptions {
    /// The hash.
    pub algorithm: RsaWebhookAlgorithm,
    /// The header carrying the base64 signature.
    pub header_name: String,
}

impl Default for RsaWebhookSignatureVerifierOptions {
    fn default() -> Self {
        Self {
            algorithm: RsaWebhookAlgorithm::Sha256,
            header_name: "x-webhook-signature".to_owned(),
        }
    }
}

/// Validates `RSASSA-PKCS1-v1_5` signatures over the raw body of a delivery:
/// Python's `RSAWebhookSignatureVerifier`.
///
/// The key is read once, here: Python reads it at every delivery and answers
/// `false` to all of them when it is not an RSA public key.
#[derive(Debug, Clone, PartialEq)]
pub struct RsaWebhookSignatureVerifier {
    key: PublicKey,
    options: RsaWebhookSignatureVerifierOptions,
}

impl RsaWebhookSignatureVerifier {
    /// A verifier for a PEM public key, `PUBLIC KEY` or `RSA PUBLIC KEY`, of
    /// 1024 to 8192 bits.
    ///
    /// # Errors
    ///
    /// [`WebhookConfigError`] when the text is not such a key, so a truncated
    /// one fails at boot and not as a signature that never matches.
    pub fn new(
        public_key_pem: &str,
        options: RsaWebhookSignatureVerifierOptions,
    ) -> Result<Self, WebhookConfigError> {
        let key: PublicKey = read_pem(public_key_pem).ok_or_else(|| {
            WebhookConfigError("public_key_pem must be a PEM-encoded RSA public key".to_owned())
        })?;
        Ok(Self { key, options })
    }

    /// The options in use.
    #[must_use]
    pub fn options(&self) -> &RsaWebhookSignatureVerifierOptions {
        &self.options
    }

    /// The header carrying the signature.
    #[must_use]
    pub fn header_name(&self) -> &str {
        &self.options.header_name
    }

    /// Whether `signature`, in base64, is the provider's over `body`, the raw
    /// request body: re-serializing it breaks the signature.
    ///
    /// The base64 is read as Python reads it, which skips what is outside
    /// the alphabet. That only spells the same signature in another way.
    #[must_use]
    pub fn verify(&self, body: &[u8], signature: &str) -> bool {
        if signature.is_empty() || !signature.is_ascii() {
            return false;
        }
        let Some(signature) = decode_base64_lenient(signature.as_bytes())
            .and_then(|bytes| Signature::try_from(bytes.as_slice()).ok())
        else {
            return false;
        };
        let key: PublicKey = self.key.clone();
        match self.options.algorithm {
            RsaWebhookAlgorithm::Sha256 => {
                VerifyingKey::<Sha256>::new(key).verify(body, &signature)
            }
            RsaWebhookAlgorithm::Sha384 => {
                VerifyingKey::<Sha384>::new(key).verify(body, &signature)
            }
            RsaWebhookAlgorithm::Sha512 => {
                VerifyingKey::<Sha512>::new(key).verify(body, &signature)
            }
        }
        .is_ok()
    }
}

impl fmt::Display for RsaWebhookAlgorithm {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::Sha256 => "sha256",
            Self::Sha384 => "sha384",
            Self::Sha512 => "sha512",
        })
    }
}

/// The key in the first PEM block of `text`, line breaks and text around it
/// aside.
fn read_pem(text: &str) -> Option<PublicKey> {
    let (_, block): (&str, &str) = text.split_once("-----BEGIN ")?;
    let (label, rest): (&str, &str) = block.split_once("-----")?;
    let (body, _): (&str, &str) = rest.split_once(&format!("-----END {label}-----"))?;
    let base64: String = body.split_ascii_whitespace().collect();
    let der: Vec<u8> = decode_base64_validated(&base64)?;
    match label {
        "PUBLIC KEY" => PublicKey::from_public_key_der(&der).ok(),
        "RSA PUBLIC KEY" => PublicKey::from_pkcs1_der(&der).ok(),
        _ => None,
    }
}
