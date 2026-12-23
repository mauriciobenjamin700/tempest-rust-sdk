//! Webhook signatures: inbound verification and outbound signed delivery.
//!
//! Port of `tempest_fastapi_sdk.api.webhooks`. [`WebhookSignatureVerifier`]
//! computes and checks the HMAC a provider sends in a header (hex or
//! base64, with an optional prefix such as GitHub's `sha256=`). With the
//! `api` feature, [`VerifiedWebhook`] is the extractor of Python's
//! `verifier.dependency(...)`; with the `http` feature, [`WebhookSender`]
//! signs a JSON event with the same verifier and delivers it with retries.
//! With the `openpix` feature, `RsaWebhookSignatureVerifier` checks the RSA
//! signature of a provider that publishes a public key.
//! Signatures, headers and bodies are compared byte for byte with the
//! Python SDK in `tests/webhooks_contract.rs`.
//!
//! ```
//! use tempest_rust_sdk::webhooks::{
//!     SignatureEncoding, WebhookSignatureVerifier, WebhookSignatureVerifierOptions,
//! };
//!
//! let verifier = WebhookSignatureVerifier::new(
//!     "whsec_test_secret",
//!     WebhookSignatureVerifierOptions {
//!         header_name: "X-Hub-Signature-256".to_owned(),
//!         prefix: "sha256=".to_owned(),
//!         ..WebhookSignatureVerifierOptions::default()
//!     },
//! )
//! .unwrap();
//! let body: &[u8] = br#"{"event":"order.paid"}"#;
//! let header: String = format!("sha256={}", verifier.expected(body));
//! assert!(verifier.verify(body, &header));
//! assert_eq!(verifier.options().encoding, SignatureEncoding::Hex);
//! ```

#[cfg(feature = "api")]
mod extract;
#[cfg(feature = "openpix")]
mod rsa;
#[cfg(feature = "http")]
mod sender;

use std::fmt;
use std::str::FromStr;

use hmac::{Hmac, KeyInit, Mac};
use sha1::Sha1;
use sha2::{Sha224, Sha256, Sha384, Sha512};

#[cfg(feature = "api")]
pub use extract::{
    DEFAULT_MAX_AGE_SECONDS, INVALID_SIGNATURE_MESSAGE, VerifiedWebhook, WebhookVerification,
    WebhookVerificationOptions,
};
#[cfg(feature = "openpix")]
pub use rsa::{
    RsaWebhookAlgorithm, RsaWebhookSignatureVerifier, RsaWebhookSignatureVerifierOptions,
};
#[cfg(feature = "http")]
pub use sender::{WebhookDelivery, WebhookSendOptions, WebhookSender, WebhookSenderOptions};

use crate::encoding::encode_base64_standard;
use crate::python::compare_digest;

/// The HMAC hash of a signature.
///
/// Python accepts any name of `hashlib.algorithms_guaranteed`; the Rust
/// type closes it to SHA-1 and SHA-2, what webhook providers use. MD5,
/// SHA-3 and BLAKE2 do not parse.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum WebhookAlgorithm {
    /// `sha1` (GitHub's legacy `X-Hub-Signature`).
    Sha1,
    /// `sha224`.
    Sha224,
    /// `sha256`, the default.
    #[default]
    Sha256,
    /// `sha384`.
    Sha384,
    /// `sha512`.
    Sha512,
}

impl WebhookAlgorithm {
    /// The `hashlib` name.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Sha1 => "sha1",
            Self::Sha224 => "sha224",
            Self::Sha256 => "sha256",
            Self::Sha384 => "sha384",
            Self::Sha512 => "sha512",
        }
    }
}

impl FromStr for WebhookAlgorithm {
    type Err = WebhookConfigError;

    /// Parse a `hashlib` name, as case-sensitive as Python.
    fn from_str(name: &str) -> Result<Self, Self::Err> {
        match name {
            "sha1" => Ok(Self::Sha1),
            "sha224" => Ok(Self::Sha224),
            "sha256" => Ok(Self::Sha256),
            "sha384" => Ok(Self::Sha384),
            "sha512" => Ok(Self::Sha512),
            other => Err(WebhookConfigError(format!(
                "unsupported hashlib algorithm: {other}"
            ))),
        }
    }
}

/// How the signature is written in the header.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum SignatureEncoding {
    /// Lower-case hex, the default.
    #[default]
    Hex,
    /// Standard base64 with padding.
    Base64,
}

impl FromStr for SignatureEncoding {
    type Err = WebhookConfigError;

    /// Parse `"hex"` or `"base64"`, as case-sensitive as Python.
    fn from_str(name: &str) -> Result<Self, Self::Err> {
        match name {
            "hex" => Ok(Self::Hex),
            "base64" => Ok(Self::Base64),
            _ => Err(WebhookConfigError(
                "encoding must be 'hex' or 'base64'".to_owned(),
            )),
        }
    }
}

/// A webhook configuration Python refuses with `ValueError`; the message
/// is Python's.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WebhookConfigError(pub String);

impl fmt::Display for WebhookConfigError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for WebhookConfigError {}

/// The keyword arguments of `WebhookSignatureVerifier`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WebhookSignatureVerifierOptions {
    /// The HMAC hash.
    pub algorithm: WebhookAlgorithm,
    /// The header carrying the signature.
    pub header_name: String,
    /// How the signature is encoded.
    pub encoding: SignatureEncoding,
    /// A fixed prefix of the header value (`"sha256="`), stripped before
    /// the comparison when present.
    pub prefix: String,
}

impl Default for WebhookSignatureVerifierOptions {
    fn default() -> Self {
        Self {
            algorithm: WebhookAlgorithm::Sha256,
            header_name: "X-Signature".to_owned(),
            encoding: SignatureEncoding::Hex,
            prefix: String::new(),
        }
    }
}

/// Python's `bytes.strip()` whitespace: space, `\t`, `\n`, `\r`, `\x0b`,
/// `\x0c`.
fn is_bytes_whitespace(byte: u8) -> bool {
    matches!(byte, b' ' | b'\t' | b'\n' | b'\r' | 0x0b | 0x0c)
}

/// Validates HMAC-signed webhook payloads (Stripe/GitHub style):
/// Python's `WebhookSignatureVerifier`.
#[derive(Clone, PartialEq, Eq)]
pub struct WebhookSignatureVerifier {
    secret: Vec<u8>,
    options: WebhookSignatureVerifierOptions,
}

impl fmt::Debug for WebhookSignatureVerifier {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("WebhookSignatureVerifier")
            .field("secret", &"***")
            .field("options", &self.options)
            .finish()
    }
}

impl WebhookSignatureVerifier {
    /// A verifier for `secret` (a `&str` is its UTF-8 bytes).
    ///
    /// # Errors
    ///
    /// [`WebhookConfigError`] when the secret is empty or only whitespace:
    /// an HMAC under an empty key is a digest anyone can compute, so a
    /// verifier built from an unset setting would accept every forged
    /// delivery.
    pub fn new(
        secret: impl AsRef<[u8]>,
        options: WebhookSignatureVerifierOptions,
    ) -> Result<Self, WebhookConfigError> {
        let secret: &[u8] = secret.as_ref();
        if secret.iter().all(|byte| is_bytes_whitespace(*byte)) {
            return Err(WebhookConfigError(
                "webhook signing secret must not be empty".to_owned(),
            ));
        }
        Ok(Self {
            secret: secret.to_vec(),
            options,
        })
    }

    /// The options in use.
    #[must_use]
    pub fn options(&self) -> &WebhookSignatureVerifierOptions {
        &self.options
    }

    /// The header carrying the signature.
    #[must_use]
    pub fn header_name(&self) -> &str {
        &self.options.header_name
    }

    /// The prefix of the header value.
    #[must_use]
    pub fn prefix(&self) -> &str {
        &self.options.prefix
    }

    /// The raw HMAC of `body`.
    fn digest(&self, body: &[u8]) -> Vec<u8> {
        fn mac<M: Mac + KeyInit>(secret: &[u8], body: &[u8]) -> Vec<u8> {
            let Ok(mut mac) = <M as KeyInit>::new_from_slice(secret) else {
                return Vec::new();
            };
            mac.update(body);
            mac.finalize().into_bytes().to_vec()
        }
        match self.options.algorithm {
            WebhookAlgorithm::Sha1 => mac::<Hmac<Sha1>>(&self.secret, body),
            WebhookAlgorithm::Sha224 => mac::<Hmac<Sha224>>(&self.secret, body),
            WebhookAlgorithm::Sha256 => mac::<Hmac<Sha256>>(&self.secret, body),
            WebhookAlgorithm::Sha384 => mac::<Hmac<Sha384>>(&self.secret, body),
            WebhookAlgorithm::Sha512 => mac::<Hmac<Sha512>>(&self.secret, body),
        }
    }

    /// The signature `body` should carry, without the prefix.
    #[must_use]
    pub fn expected(&self, body: &[u8]) -> String {
        let digest: Vec<u8> = self.digest(body);
        match self.options.encoding {
            SignatureEncoding::Hex => digest.iter().fold(String::new(), |mut hex, byte| {
                use std::fmt::Write;
                let _ = write!(hex, "{byte:02x}");
                hex
            }),
            SignatureEncoding::Base64 => encode_base64_standard(&digest),
        }
    }

    /// Whether `signature` (with or without the prefix) matches `body`,
    /// compared in constant time.
    ///
    /// The bytes are compared: where Python's `hmac.compare_digest` raises
    /// `TypeError` on a non-ASCII signature (a `500`), this is `false`.
    #[must_use]
    pub fn verify(&self, body: &[u8], signature: &str) -> bool {
        let prefix: &str = &self.options.prefix;
        let bare: &str = if prefix.is_empty() {
            signature
        } else {
            signature.strip_prefix(prefix).unwrap_or(signature)
        };
        compare_digest(self.expected(body).as_bytes(), bare.as_bytes())
    }
}
