//! The binary and JSON shapes of a ceremony: the port of
//! `AuthenticatorData`, `AttestedCredentialData`, `AttestationObject`,
//! `CollectedClientData`, `RegistrationResponse` and
//! `AuthenticationResponse` of `fido2.webauthn`, reading what they read.
//!
//! Every parse failure is a unit error: the service turns it into the one
//! `401` message Python answers for any exception of that step.

use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

use super::cbor::{self, Cbor};
use super::cose;
use crate::encoding::{decode_base64_lenient, encode_base64};

/// `UP`: the user was present. Ported from `fido2`'s
/// `AuthenticatorData.FLAG.UP`.
pub(crate) const FLAG_USER_PRESENT: u8 = 0x01;

/// `UV`: the user was verified. Ported from `fido2`'s
/// `AuthenticatorData.FLAG.UV`.
pub(crate) const FLAG_USER_VERIFIED: u8 = 0x04;

/// `BS`: the credential is backed up. Ported from Python's
/// `_BACKUP_STATE_FLAG`.
pub(crate) const FLAG_BACKUP_STATE: u8 = 0x10;

/// `AT`: attested credential data follows. Ported from `fido2`'s
/// `AuthenticatorData.FLAG.AT`.
const FLAG_ATTESTED: u8 = 0x40;

/// `ED`: extension data follows. Ported from `fido2`'s
/// `AuthenticatorData.FLAG.ED`.
const FLAG_EXTENSIONS: u8 = 0x80;

/// A step of a ceremony that does not parse or verify.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Invalid;

/// Base64url without padding: `fido2`'s `websafe_encode`.
pub(crate) fn websafe_encode(bytes: &[u8]) -> String {
    encode_base64(bytes)
}

/// `fido2`'s `websafe_decode`: ASCII only, padded to a multiple of four,
/// then the lenient `urlsafe_b64decode`.
pub(crate) fn websafe_decode(text: &str) -> Result<Vec<u8>, Invalid> {
    if !text.is_ascii() {
        return Err(Invalid);
    }
    let mut standard: Vec<u8> = text
        .bytes()
        .map(|byte| match byte {
            b'-' => b'+',
            b'_' => b'/',
            other => other,
        })
        .collect();
    standard.extend(std::iter::repeat_n(b'=', (4 - text.len() % 4) % 4));
    decode_base64_lenient(&standard).ok_or(Invalid)
}

/// SHA-256 of `bytes`.
pub(crate) fn sha256(bytes: &[u8]) -> [u8; 32] {
    Sha256::digest(bytes).into()
}

/// `AttestedCredentialData`: AAGUID, credential id and COSE public key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AttestedCredential {
    pub(crate) aaguid: [u8; 16],
    pub(crate) credential_id: Vec<u8>,
    pub(crate) public_key: Cbor,
}

impl AttestedCredential {
    /// Read one from the start of `data`; the rest comes back too.
    /// `fido2`'s `AttestedCredentialData._parse`.
    fn unpack(data: &[u8]) -> Result<(Self, &[u8]), Invalid> {
        let aaguid: [u8; 16] = data
            .get(..16)
            .and_then(|head| head.try_into().ok())
            .ok_or(Invalid)?;
        let length: [u8; 2] = data
            .get(16..18)
            .and_then(|head| head.try_into().ok())
            .ok_or(Invalid)?;
        let end: usize = 18 + usize::from(u16::from_be_bytes(length));
        let credential_id: Vec<u8> = data.get(18..end).ok_or(Invalid)?.to_vec();
        let (public_key, rest) = cbor::decode_from(&data[end..]).map_err(|_| Invalid)?;
        cose::algorithm(&public_key).map_err(|()| Invalid)?;
        Ok((
            Self {
                aaguid,
                credential_id,
                public_key,
            },
            rest,
        ))
    }

    /// Parse a stored blob, refusing trailing bytes: `fido2`'s
    /// `AttestedCredentialData(blob)`.
    pub(crate) fn parse(data: &[u8]) -> Result<Self, Invalid> {
        match Self::unpack(data)? {
            (credential, []) => Ok(credential),
            _ => Err(Invalid),
        }
    }

    /// The blob `fido2` stores: the key re-encoded in canonical CBOR, as
    /// `AttestedCredentialData.create` writes it.
    pub(crate) fn to_bytes(&self) -> Vec<u8> {
        let mut out: Vec<u8> = self.aaguid.to_vec();
        out.extend_from_slice(
            &u16::try_from(self.credential_id.len())
                .unwrap_or(u16::MAX)
                .to_be_bytes(),
        );
        out.extend_from_slice(&self.credential_id);
        out.extend_from_slice(&cbor::encode(&self.public_key));
        out
    }
}

/// `AuthenticatorData`: what the authenticator signed over.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AuthenticatorData {
    pub(crate) raw: Vec<u8>,
    pub(crate) rp_id_hash: [u8; 32],
    pub(crate) flags: u8,
    pub(crate) counter: u32,
    pub(crate) credential: Option<AttestedCredential>,
}

impl AuthenticatorData {
    /// `fido2`'s `AuthenticatorData(data)`.
    pub(crate) fn parse(data: &[u8]) -> Result<Self, Invalid> {
        let rp_id_hash: [u8; 32] = data
            .get(..32)
            .and_then(|head| head.try_into().ok())
            .ok_or(Invalid)?;
        let flags: u8 = *data.get(32).ok_or(Invalid)?;
        let counter: [u8; 4] = data
            .get(33..37)
            .and_then(|head| head.try_into().ok())
            .ok_or(Invalid)?;
        let mut rest: &[u8] = &data[37..];
        let credential: Option<AttestedCredential> = if flags & FLAG_ATTESTED == 0 {
            None
        } else {
            let (credential, tail) = AttestedCredential::unpack(rest)?;
            rest = tail;
            Some(credential)
        };
        if flags & FLAG_EXTENSIONS != 0 {
            rest = cbor::decode_from(rest).map_err(|_| Invalid)?.1;
        }
        if !rest.is_empty() {
            return Err(Invalid);
        }
        Ok(Self {
            raw: data.to_vec(),
            rp_id_hash,
            flags,
            counter: u32::from_be_bytes(counter),
            credential,
        })
    }
}

/// `CollectedClientData`: the JSON the browser signed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ClientData {
    pub(crate) kind: Value,
    pub(crate) challenge: Vec<u8>,
    pub(crate) origin: Value,
    pub(crate) hash: [u8; 32],
}

impl ClientData {
    /// `fido2`'s `CollectedClientData(raw)`: UTF-8 JSON with `type`,
    /// `challenge` and `origin`.
    fn parse(raw: &[u8]) -> Result<Self, Invalid> {
        let text: &str = std::str::from_utf8(raw).map_err(|_| Invalid)?;
        let Value::Object(data) = serde_json::from_str::<Value>(text).map_err(|_| Invalid)? else {
            return Err(Invalid);
        };
        let kind: Value = data.get("type").cloned().ok_or(Invalid)?;
        let challenge: Vec<u8> = match data.get("challenge") {
            Some(Value::String(challenge)) => websafe_decode(challenge)?,
            _ => return Err(Invalid),
        };
        let origin: Value = data.get("origin").cloned().ok_or(Invalid)?;
        Ok(Self {
            kind,
            challenge,
            origin,
            hash: sha256(raw),
        })
    }
}

/// A `bytes` field of the `WebAuthn` JSON: absent and `null` are `None`.
fn bytes_field(object: &Map<String, Value>, key: &str) -> Result<Option<Vec<u8>>, Invalid> {
    match object.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(text)) => websafe_decode(text).map(Some),
        Some(_) => Err(Invalid),
    }
}

fn required(object: &Map<String, Value>, key: &str) -> Result<Vec<u8>, Invalid> {
    bytes_field(object, key)?.ok_or(Invalid)
}

/// The envelope both responses share: `id` equal to `rawId`, the raw id,
/// the inner `response` and a mapping in `clientExtensionResults`.
fn envelope(credential: &Map<String, Value>) -> Result<(Vec<u8>, &Map<String, Value>), Invalid> {
    if let Some(id) = credential.get("id")
        && Some(id) != credential.get("rawId")
    {
        return Err(Invalid);
    }
    let raw_id: Vec<u8> = required(credential, "rawId")?;
    let Some(Value::Object(response)) = credential.get("response") else {
        return Err(Invalid);
    };
    if !matches!(
        credential.get("clientExtensionResults"),
        None | Some(Value::Null | Value::Object(_))
    ) {
        return Err(Invalid);
    }
    Ok((raw_id, response))
}

/// A parsed `RegistrationResponse`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Registration {
    pub(crate) client_data: ClientData,
    pub(crate) auth_data: AuthenticatorData,
}

impl Registration {
    /// `fido2`'s `RegistrationResponse.from_dict` and the
    /// `AttestationObject` it decodes.
    pub(crate) fn parse(credential: &Map<String, Value>) -> Result<Self, Invalid> {
        let (_, response) = envelope(credential)?;
        let client_data: ClientData = ClientData::parse(&required(response, "clientDataJSON")?)?;
        let attestation: Cbor =
            cbor::decode(&required(response, "attestationObject")?).map_err(|_| Invalid)?;
        let (Some(_), Some(Cbor::Bytes(auth_data)), Some(_)) = (
            attestation.get_text("fmt"),
            attestation.get_text("authData"),
            attestation.get_text("attStmt"),
        ) else {
            return Err(Invalid);
        };
        Ok(Self {
            client_data,
            auth_data: AuthenticatorData::parse(auth_data)?,
        })
    }
}

/// A parsed `AuthenticationResponse`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Assertion {
    pub(crate) raw_id: Vec<u8>,
    pub(crate) client_data: ClientData,
    pub(crate) auth_data: AuthenticatorData,
    pub(crate) signature: Vec<u8>,
}

impl Assertion {
    /// `fido2`'s `AuthenticationResponse.from_dict`.
    pub(crate) fn parse(credential: &Map<String, Value>) -> Result<Self, Invalid> {
        let (raw_id, response) = envelope(credential)?;
        let client_data: ClientData = ClientData::parse(&required(response, "clientDataJSON")?)?;
        let auth_data: AuthenticatorData =
            AuthenticatorData::parse(&required(response, "authenticatorData")?)?;
        let signature: Vec<u8> = required(response, "signature")?;
        bytes_field(response, "userHandle")?;
        Ok(Self {
            raw_id,
            client_data,
            auth_data,
            signature,
        })
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{Map, Value, json};

    use super::{Invalid, bytes_field, websafe_decode};

    #[test]
    fn a_bytes_field_must_be_base64url_text() {
        let object: Map<String, Value> = json!({
            "text": "AQID",
            "null": null,
            "number": 42,
            "list": [1, 2, 3],
        })
        .as_object()
        .cloned()
        .unwrap_or_default();
        assert_eq!(bytes_field(&object, "text"), Ok(Some(vec![1, 2, 3])));
        assert_eq!(bytes_field(&object, "null"), Ok(None));
        assert_eq!(bytes_field(&object, "missing"), Ok(None));
        assert_eq!(bytes_field(&object, "number"), Err(Invalid));
        assert_eq!(bytes_field(&object, "list"), Err(Invalid));
    }

    #[test]
    fn websafe_decode_reads_what_fido2_reads() {
        assert_eq!(websafe_decode("_-8"), Ok(vec![0xff, 0xef]));
        assert_eq!(websafe_decode("AQ=="), Ok(vec![1]));
        assert_eq!(websafe_decode("A"), Err(Invalid));
        assert_eq!(websafe_decode("é"), Err(Invalid));
    }
}
