//! The upload record and the header codecs of the tus router: Python's
//! `storage/tus/models.py`.
//!
//! Nothing here does I/O: [`TusUpload`] is the state a store persists, and
//! the functions parse and build the `Upload-Metadata` header.

use chrono::{DateTime, Utc};
use indexmap::IndexMap;
use serde_json::{Map, Value, json};
use unicode_normalization::UnicodeNormalization;

use crate::encoding::{decode_base64_validated, encode_base64_standard};
use crate::exceptions::TusInvalidHeaderException;
use crate::python::{dumps, is_python_whitespace, isoformat, strip};
use crate::storage::error::StorageError;

/// The tus protocol version the router speaks, sent as `Tus-Resumable`.
pub const TUS_VERSION: &str = "1.0.0";

/// Shape of an upload id a store accepts, as Python's regex writes it.
///
/// Generated ids are 32 characters of URL-safe base64 (192 random bits).
/// The shape keeps a path parameter from ever naming a file outside the
/// store: no `/`, no `.`, no `\`. Checked by [`valid_upload_id`].
pub const TUS_UPLOAD_ID_PATTERN: &str = "^[A-Za-z0-9_-]{16,128}$";

const UPLOAD_ID_MIN: usize = 16;
const UPLOAD_ID_MAX: usize = 128;

/// Metadata keys read as the file's name, in order: `filename` is what
/// `tempest-react-sdk` sends, `name` what `tus-js-client` and Uppy send.
const FILENAME_KEYS: [&str; 2] = ["filename", "name"];

/// Non-alphanumeric characters [`sanitize_upload_filename`] keeps.
const FILENAME_EXTRA_CHARS: [char; 6] = ['-', '_', '.', ' ', '(', ')'];

/// Longest name [`sanitize_upload_filename`] returns, the common
/// filesystem cap.
const FILENAME_MAX_LENGTH: usize = 255;

pub use crate::storage::http_cache::format_http_date as http_date;

/// Whether `upload_id` has the shape of an id the router generates
/// ([`TUS_UPLOAD_ID_PATTERN`]).
///
/// Python's `$` also matches before a final `\n`, so it accepts
/// `"<16 letters>\n"`; this does not (D11).
#[must_use]
pub fn valid_upload_id(upload_id: &str) -> bool {
    (UPLOAD_ID_MIN..=UPLOAD_ID_MAX).contains(&upload_id.len())
        && upload_id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
}

fn invalid_metadata() -> TusInvalidHeaderException {
    TusInvalidHeaderException {
        header: "Upload-Metadata".to_owned(),
    }
}

/// Decode an `Upload-Metadata` header: comma-separated `key base64(value)`
/// pairs, a key alone meaning an empty value. Values are UTF-8, which is
/// what `tempest-react-sdk` encodes before base64, so accents survive.
/// `None` or a blank header yields no pairs.
///
/// # Errors
///
/// [`TusInvalidHeaderException`] (`header: "Upload-Metadata"`) when a key
/// is repeated or malformed, or a value is not padded base64 of UTF-8 text.
pub fn parse_upload_metadata(
    header: Option<&str>,
) -> Result<IndexMap<String, String>, TusInvalidHeaderException> {
    let mut result: IndexMap<String, String> = IndexMap::new();
    let Some(header) = header.filter(|header| !strip(header).is_empty()) else {
        return Ok(result);
    };
    for raw_pair in header.split(',') {
        let pair: &str = strip(raw_pair);
        let (key, encoded): (&str, &str) = pair.split_once(' ').unwrap_or((pair, ""));
        if key.is_empty()
            || key
                .chars()
                .any(|character| character == ',' || is_python_whitespace(character))
            || result.contains_key(key)
        {
            return Err(invalid_metadata());
        }
        let value: String = decode_base64_validated(strip(encoded))
            .and_then(|bytes| String::from_utf8(bytes).ok())
            .ok_or_else(invalid_metadata)?;
        result.insert(key.to_owned(), value);
    }
    Ok(result)
}

/// Encode metadata back into an `Upload-Metadata` value: `key
/// base64(value)` pairs joined by commas, `""` for no pairs.
#[must_use]
pub fn encode_upload_metadata(metadata: &IndexMap<String, String>) -> String {
    metadata
        .iter()
        .map(|(key, value)| format!("{key} {}", encode_base64_standard(value.as_bytes())))
        .collect::<Vec<String>>()
        .join(",")
}

/// Reduce a client-supplied file name to a safe base name.
///
/// The name comes from `Upload-Metadata`, which the client writes freely:
/// it can carry directory parts (`../../etc/passwd`), control characters
/// that split a header, or nothing at all. Only the last path component is
/// kept, normalized to NFC, with letters, digits and `-_. ()` (accents
/// stay); leading dots are dropped so the name is never hidden or `..`.
/// `None` when nothing usable is left.
#[must_use]
pub fn sanitize_upload_filename(name: Option<&str>) -> Option<String> {
    let name: &str = name.filter(|name| !name.is_empty())?;
    let base: &str = name.rsplit(['/', '\\']).next().unwrap_or(name);
    let cleaned: String = base
        .nfc()
        .filter(|character| character.is_alphanumeric() || FILENAME_EXTRA_CHARS.contains(character))
        .collect();
    let cleaned: &str = strip(strip(&cleaned).trim_start_matches('.'));
    if cleaned.is_empty() {
        return None;
    }
    Some(cleaned.chars().take(FILENAME_MAX_LENGTH).collect())
}

/// One resumable upload, as a tus store keeps it: Python's `TusUpload`.
///
/// The record is the authority on how many bytes are stored: a chunk is
/// written first and the record saved after, so a crash between the two
/// leaves `offset` at the last confirmed byte and the next `PATCH`
/// overwrites whatever was half-written past it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TusUpload {
    /// Unguessable id, the last segment of the upload URL.
    pub id: String,
    /// Total size the client declared in `Upload-Length`.
    pub length: u64,
    /// Bytes stored so far.
    pub offset: u64,
    /// Decoded `Upload-Metadata` pairs, as the client sent them. Read the
    /// name through [`filename`](Self::filename), never from here, before
    /// using it in a path.
    pub metadata: IndexMap<String, String>,
    /// What `current_user_id` resolved when the upload was created; `None`
    /// for an anonymous upload.
    pub owner: Option<String>,
    /// Creation time.
    pub created_at: DateTime<Utc>,
    /// When an incomplete upload stops being resumable. Renewed by every
    /// `PATCH` that stores bytes; `None` when the router has no
    /// `expiration`.
    pub expires_at: Option<DateTime<Utc>>,
    /// SHA-256 of owner and `Idempotency-Key`, when the creation carried
    /// one.
    pub idempotency_digest: Option<String>,
    /// Whether `on_complete` returned without error. A complete upload with
    /// `notified` false is one the service still has to handle.
    pub notified: bool,
}

impl TusUpload {
    /// A new record with no bytes, no metadata, no owner and no expiry.
    #[must_use]
    pub fn new(id: impl Into<String>, length: u64, created_at: DateTime<Utc>) -> Self {
        Self {
            id: id.into(),
            length,
            offset: 0,
            metadata: IndexMap::new(),
            owner: None,
            created_at,
            expires_at: None,
            idempotency_digest: None,
            notified: false,
        }
    }

    /// Whether every declared byte is stored.
    #[must_use]
    pub fn completed(&self) -> bool {
        self.offset >= self.length
    }

    /// The client's file name, sanitized for use in a path or header: the
    /// `filename` metadata key, then `name`, through
    /// [`sanitize_upload_filename`].
    #[must_use]
    pub fn filename(&self) -> Option<String> {
        FILENAME_KEYS
            .iter()
            .find_map(|key| sanitize_upload_filename(self.metadata.get(*key).map(String::as_str)))
    }

    /// Whether this upload is incomplete and past `expires_at` at `now`. A
    /// complete upload never expires: its bytes are the service's now.
    #[must_use]
    pub fn is_expired(&self, now: DateTime<Utc>) -> bool {
        !self.completed() && self.expires_at.is_some_and(|expires_at| now >= expires_at)
    }

    /// Serialize the record for a store: Python's `json.dumps(...,
    /// ensure_ascii=False)` of the same keys, byte for byte.
    #[must_use]
    pub fn to_json(&self) -> String {
        let metadata: Map<String, Value> = self
            .metadata
            .iter()
            .map(|(key, value)| (key.clone(), Value::String(value.clone())))
            .collect();
        dumps(&json!({
            "id": self.id,
            "length": self.length,
            "offset": self.offset,
            "metadata": metadata,
            "owner": self.owner,
            "created_at": isoformat(&self.created_at),
            "expires_at": self.expires_at.as_ref().map(isoformat),
            "idempotency_digest": self.idempotency_digest,
            "notified": self.notified,
        }))
    }

    /// Rebuild a record written by [`to_json`](Self::to_json), or by
    /// Python's: `metadata`, `owner`, `expires_at`, `idempotency_digest` and
    /// `notified` may be absent.
    ///
    /// # Errors
    ///
    /// [`StorageError::Invalid`] when the JSON or a field is malformed.
    pub fn from_json(raw: &str) -> Result<Self, StorageError> {
        let invalid = || StorageError::Invalid("malformed tus upload record".to_owned());
        let data: Map<String, Value> = serde_json::from_str(raw).map_err(|_| invalid())?;
        let text = |name: &str| -> Result<Option<String>, StorageError> {
            match data.get(name) {
                None | Some(Value::Null) => Ok(None),
                Some(Value::String(value)) => Ok(Some(value.clone())),
                Some(_) => Err(invalid()),
            }
        };
        let moment = |name: &str| -> Result<Option<DateTime<Utc>>, StorageError> {
            text(name)?
                .map(|value| {
                    DateTime::parse_from_rfc3339(&value)
                        .map(|parsed| parsed.with_timezone(&Utc))
                        .map_err(|_| invalid())
                })
                .transpose()
        };
        let number = |name: &str| data.get(name).and_then(Value::as_u64).ok_or_else(invalid);
        let metadata: IndexMap<String, String> = match data.get("metadata") {
            None | Some(Value::Null) => IndexMap::new(),
            Some(Value::Object(pairs)) => pairs
                .iter()
                .map(|(key, value)| {
                    value
                        .as_str()
                        .map(|value| (key.clone(), value.to_owned()))
                        .ok_or_else(invalid)
                })
                .collect::<Result<_, _>>()?,
            Some(_) => return Err(invalid()),
        };
        Ok(Self {
            id: text("id")?.ok_or_else(invalid)?,
            length: number("length")?,
            offset: number("offset")?,
            metadata,
            owner: text("owner")?,
            created_at: moment("created_at")?.ok_or_else(invalid)?,
            expires_at: moment("expires_at")?,
            idempotency_digest: text("idempotency_digest")?,
            notified: data
                .get("notified")
                .and_then(Value::as_bool)
                .unwrap_or(false),
        })
    }
}
