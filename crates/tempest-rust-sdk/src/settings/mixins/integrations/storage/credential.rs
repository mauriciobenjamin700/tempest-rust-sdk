//! `StorageBucketCredential` and the keys of the encrypted local store.

use indexmap::IndexMap;
use serde::Serialize;
use serde_json::{Map, Value};

use crate::encoding::decode_base64_validated;
use crate::python::repr_str;
use crate::schemas::Loc;
use crate::schemas::input::{FromInput, InputErrors, field_loc, value_error};
use crate::settings::{SecretStr, SettingsField};

/// Size of an AES-256 key of `STORAGE_LOCAL_ENCRYPTION_KEYS`, in bytes.
pub const LOCAL_ENCRYPTION_KEY_BYTES: usize = 32;

/// Longest key id of `STORAGE_LOCAL_ENCRYPTION_KEYS`, in UTF-8 bytes.
pub const LOCAL_ENCRYPTION_MAX_KEY_ID_BYTES: usize = 255;

/// The fields of a [`StorageBucketCredential`].
const CREDENTIAL_FIELDS: [&str; 2] = ["access_key", "secret_key"];

/// The access key and secret key one bucket is reached with: an entry of
/// `STORAGE_BUCKET_CREDENTIALS`, the Python `StorageBucketCredential`.
///
/// The secret is a [`SecretStr`], so `Debug` and serialization print
/// `**********`. Unknown keys are refused, which turns `{"access_key": ..,
/// "secret": ..}` into an error instead of a credential without a secret.
/// Unlike the settings strings, the values are not stripped.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct StorageBucketCredential {
    /// The S3 access key. Not empty.
    pub access_key: String,
    /// The S3 secret key. Not empty.
    pub secret_key: SecretStr,
}

/// A string field of the credential, unstripped, or `string_type`.
fn raw_string(input: &Value, loc: &[Loc], errors: &mut InputErrors) -> Option<String> {
    if let Value::String(text) = input {
        return Some(text.clone());
    }
    errors.push(
        loc,
        "string_type",
        "Input should be a valid string",
        input,
        None,
    );
    None
}

impl StorageBucketCredential {
    /// Parse the fields of one credential object, every error recorded.
    fn from_object(
        object: &Map<String, Value>,
        input: &Value,
        loc: &[Loc],
        errors: &mut InputErrors,
    ) -> Option<Self> {
        let access_loc: Vec<Loc> = field_loc(loc, "access_key");
        let access_key: Option<String> = match object.get("access_key") {
            None => {
                errors.missing(&access_loc, input);
                None
            }
            Some(raw) => raw_string(raw, &access_loc, errors).filter(|text| {
                if !text.is_empty() {
                    return true;
                }
                errors.push(
                    &access_loc,
                    "string_too_short",
                    "String should have at least 1 character",
                    raw,
                    Some(Map::from_iter([("min_length".to_owned(), Value::from(1))])),
                );
                false
            }),
        };
        let secret_loc: Vec<Loc> = field_loc(loc, "secret_key");
        let secret_key: Option<String> = match object.get("secret_key") {
            None => {
                errors.missing(&secret_loc, input);
                None
            }
            Some(raw) => raw_string(raw, &secret_loc, errors).filter(|text| {
                if !text.is_empty() {
                    return true;
                }
                value_error(&secret_loc, raw, "secret_key must not be empty", errors);
                false
            }),
        };
        for (key, value) in object {
            if !CREDENTIAL_FIELDS.contains(&key.as_str()) {
                errors.push(
                    &field_loc(loc, key),
                    "extra_forbidden",
                    "Extra inputs are not permitted",
                    value,
                    None,
                );
            }
        }
        Some(Self {
            access_key: access_key?,
            secret_key: SecretStr::from(secret_key?),
        })
    }
}

impl FromInput for StorageBucketCredential {
    fn from_input(input: &Value, loc: &[Loc], errors: &mut InputErrors) -> Option<Self> {
        if let Value::Object(object) = input {
            return Self::from_object(object, input, loc, errors);
        }
        errors.push(
            loc,
            "model_type",
            "Input should be a valid dictionary or instance of StorageBucketCredential",
            input,
            Some(Map::from_iter([(
                "class_name".to_owned(),
                Value::from("StorageBucketCredential"),
            )])),
        );
        None
    }
}

impl SettingsField for StorageBucketCredential {}

/// Decode the base64 keys of `STORAGE_LOCAL_ENCRYPTION_KEYS`, in order.
pub(super) fn decode_local_encryption_keys(
    value: &IndexMap<String, SecretStr>,
) -> Result<IndexMap<String, Vec<u8>>, String> {
    value
        .iter()
        .map(|(key_id, encoded)| {
            decode_base64_validated(encoded.get_secret_value())
                .map(|key| (key_id.clone(), key))
                .ok_or_else(|| {
                    format!(
                        "STORAGE_LOCAL_ENCRYPTION_KEYS[{}] is not valid base64",
                        repr_str(key_id)
                    )
                })
        })
        .collect()
}

/// Refuse a key ring the local store cannot use: an empty or too long key
/// id, or a key that is not [`LOCAL_ENCRYPTION_KEY_BYTES`] long.
pub(super) fn check_encryption_keys(keys: &IndexMap<String, Vec<u8>>) -> Result<(), String> {
    for (key_id, key) in keys {
        if key_id.is_empty() || key_id.len() > LOCAL_ENCRYPTION_MAX_KEY_ID_BYTES {
            return Err(format!(
                "encryption key ids must be 1 to {LOCAL_ENCRYPTION_MAX_KEY_ID_BYTES} UTF-8 bytes"
            ));
        }
        if key.len() != LOCAL_ENCRYPTION_KEY_BYTES {
            return Err(format!(
                "encryption key {} must be exactly {LOCAL_ENCRYPTION_KEY_BYTES} bytes",
                repr_str(key_id)
            ));
        }
    }
    Ok(())
}
