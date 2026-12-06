//! The signed links of the local store: presigned `GET`, `PUT` and form
//! `POST`, and their verification.

use axum::http::Uri;
use chrono::TimeDelta;
use indexmap::IndexMap;

use super::{
    LOCAL_PRESIGN_MAX_EXPIRES, LOCAL_STORAGE_GET_PURPOSE, LOCAL_STORAGE_POST_PURPOSE,
    LOCAL_STORAGE_PUT_PURPOSE, LocalObjectStorageClient,
};
use crate::api::{
    SIGNED_URL_EXPIRES_PARAM, SIGNED_URL_SIGNATURE_PARAM, SignedPathAuth, SignedUrlError,
    VerifyPathError, sign_path_at, verify_path_at,
};
use crate::python::repr_str;
use crate::schemas::input::query_pairs;
use crate::schemas::link_headers::{quote_plus, unquote};
use crate::storage::error::StorageError;

/// Query parameters a download link may carry, bound into its signature.
pub const LOCAL_GET_LINK_PARAMS: [&str; 3] = ["filename", "media_type", "disposition"];

/// Query parameters a form-upload link carries, bound into its signature.
pub const LOCAL_POST_LINK_PARAMS: [&str; 3] = ["max_bytes", "min_bytes", "content_type"];

/// Form field the browser sends the bytes in, last in the form.
pub const POST_FILE_FIELD: &str = "file";

/// Longest decimal `expires` Python's `int()` converts.
const PYTHON_MAX_STR_DIGITS: usize = 4300;

/// A form upload the store accepts only within the signed limits: Python's
/// `PresignedPost`. The browser posts `multipart/form-data` to `url` with
/// every pair of `fields` and then the file in [`POST_FILE_FIELD`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PresignedPost {
    /// Where the form is posted.
    pub url: String,
    /// The largest file the store accepts.
    pub max_bytes: u64,
    /// Form fields to send, unchanged, before the file.
    pub fields: IndexMap<String, String>,
}

/// Options of [`LocalObjectStorageClient::presigned_get_url`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PresignedGetOptions {
    /// Source bucket; `None` for the default.
    pub bucket: Option<String>,
    /// Link lifetime; at most seven days. Default one hour.
    pub expires: TimeDelta,
    /// Name presented to the client.
    pub filename: Option<String>,
    /// `Content-Type` the route answers with, a bare `type/subtype`.
    pub media_type: Option<String>,
    /// `Some(true)` forces a download, `Some(false)` asks for `inline`;
    /// `None` keeps the router's default.
    pub as_attachment: Option<bool>,
}

impl Default for PresignedGetOptions {
    fn default() -> Self {
        Self {
            bucket: None,
            expires: TimeDelta::hours(1),
            filename: None,
            media_type: None,
            as_attachment: None,
        }
    }
}

/// Options of [`LocalObjectStorageClient::presigned_put_url`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PresignedPutOptions {
    /// Target bucket; `None` for the default.
    pub bucket: Option<String>,
    /// Link lifetime; at most seven days. Default 15 minutes.
    pub expires: TimeDelta,
}

impl Default for PresignedPutOptions {
    fn default() -> Self {
        Self {
            bucket: None,
            expires: TimeDelta::minutes(15),
        }
    }
}

/// Options of [`LocalObjectStorageClient::presigned_post_policy`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PresignedPostOptions {
    /// The only `Content-Type` accepted; `None` leaves it free.
    pub content_type: Option<String>,
    /// Smallest accepted file. Default `0`.
    pub min_bytes: u64,
    /// Target bucket; `None` for the default.
    pub bucket: Option<String>,
    /// Link lifetime; at most seven days. Default 15 minutes.
    pub expires: TimeDelta,
}

impl Default for PresignedPostOptions {
    fn default() -> Self {
        Self {
            content_type: None,
            min_bytes: 0,
            bucket: None,
            expires: TimeDelta::minutes(15),
        }
    }
}

/// Python's `urlencode` over pairs: `quote_plus` on both sides.
fn urlencode(params: &[(String, String)]) -> String {
    params
        .iter()
        .map(|(name, value)| format!("{}={}", quote_plus(name), quote_plus(value)))
        .collect::<Vec<String>>()
        .join("&")
}

/// Bind a link's extra query parameters into its signing purpose:
/// Python's `bound_purpose`.
///
/// The signature covers the path and the expiry only, so the overrides and
/// limits riding in the query are folded into the purpose: the route
/// rebuilds it from what it received, and an edited parameter verifies as
/// another purpose. Without parameters the purpose is unchanged.
#[must_use]
pub fn bound_purpose(purpose: &str, params: &IndexMap<String, String>) -> String {
    if params.is_empty() {
        return purpose.to_owned();
    }
    let mut sorted: Vec<(String, String)> = params
        .iter()
        .map(|(name, value)| (name.clone(), value.clone()))
        .collect();
    sorted.sort();
    format!("{purpose}\0{}", urlencode(&sorted))
}

/// Refuse an empty or inverted size range: Python's `check_post_limits`.
///
/// # Errors
///
/// [`StorageError::Invalid`] when `max_bytes` is zero or `min_bytes`
/// exceeds it.
pub fn check_post_limits(min_bytes: u64, max_bytes: u64) -> Result<(), StorageError> {
    if max_bytes < 1 {
        return Err(StorageError::Invalid(
            "max_bytes must be positive".to_owned(),
        ));
    }
    if min_bytes > max_bytes {
        return Err(StorageError::Invalid(
            "min_bytes must not exceed max_bytes".to_owned(),
        ));
    }
    Ok(())
}

/// Python's `MEDIA_TYPE_PATTERN.fullmatch`: a bare `type/subtype`, `\w`
/// being Unicode.
pub(crate) fn is_bare_media_type(value: &str) -> bool {
    fn part(text: &str) -> bool {
        let mut characters = text.chars();
        characters
            .next()
            .is_some_and(|first| first.is_ascii_alphanumeric())
            && characters.all(|character| character.is_alphanumeric() || "_.+-".contains(character))
    }
    value
        .split_once('/')
        .is_some_and(|(kind, subtype)| part(kind) && part(subtype))
}

impl LocalObjectStorageClient {
    fn signed_url(
        &self,
        key: &str,
        bucket: Option<&str>,
        expires: TimeDelta,
        purpose: &str,
        params: &IndexMap<String, String>,
    ) -> Result<String, StorageError> {
        if expires > LOCAL_PRESIGN_MAX_EXPIRES {
            return Err(StorageError::Invalid(
                "expires must be at most 7 days".to_owned(),
            ));
        }
        self.inner.object_path(key, bucket)?;
        let path: String = format!(
            "{}/{}/{key}",
            self.inner.route_prefix,
            self.inner.bucket(bucket)?
        );
        let mut signed: String = sign_path_at(
            &path,
            &self.inner.secret,
            expires,
            &bound_purpose(purpose, params),
            (self.inner.clock)(),
        )
        .map_err(|error: SignedUrlError| StorageError::Invalid(error.to_string()))?;
        if !params.is_empty() {
            let pairs: Vec<(String, String)> = params
                .iter()
                .map(|(name, value)| (name.clone(), value.clone()))
                .collect();
            signed = format!("{signed}&{}", urlencode(&pairs));
        }
        Ok(format!("{}{signed}", self.inner.public_url))
    }

    /// A temporary download link served by the app:
    /// `<public_url><route_prefix>/<bucket>/<key>?expires=...&signature=...`.
    ///
    /// The object does not need to exist yet. `filename`, `media_type` and
    /// `as_attachment` travel in the query and are bound into the signature,
    /// the way S3 signs its `response-*` overrides.
    ///
    /// # Errors
    ///
    /// [`StorageError::Invalid`] when the key or `media_type` is invalid or
    /// `expires` is out of range; [`StorageError::Disabled`].
    pub fn presigned_get_url(
        &self,
        key: &str,
        options: PresignedGetOptions,
    ) -> Result<String, StorageError> {
        self.check_enabled()?;
        let mut params: IndexMap<String, String> = IndexMap::new();
        if let Some(filename) = options.filename {
            params.insert("filename".to_owned(), filename);
        }
        if let Some(media_type) = options.media_type {
            if !is_bare_media_type(&media_type) {
                return Err(StorageError::Invalid(format!(
                    "media_type must be type/subtype, got {}",
                    repr_str(&media_type)
                )));
            }
            params.insert("media_type".to_owned(), media_type);
        }
        if let Some(as_attachment) = options.as_attachment {
            let disposition: &str = if as_attachment {
                "attachment"
            } else {
                "inline"
            };
            params.insert("disposition".to_owned(), disposition.to_owned());
        }
        self.signed_url(
            key,
            options.bucket.as_deref(),
            options.expires,
            LOCAL_STORAGE_GET_PURPOSE,
            &params,
        )
    }

    /// A temporary upload link served by the app. The client `PUT`s the raw
    /// bytes with a `Content-Type`; nothing about the payload is signed.
    ///
    /// # Errors
    ///
    /// As [`presigned_get_url`](Self::presigned_get_url).
    pub fn presigned_put_url(
        &self,
        key: &str,
        options: &PresignedPutOptions,
    ) -> Result<String, StorageError> {
        self.check_enabled()?;
        self.signed_url(
            key,
            options.bucket.as_deref(),
            options.expires,
            LOCAL_STORAGE_PUT_PURPOSE,
            &IndexMap::new(),
        )
    }

    /// A form upload the route caps at `max_bytes`: the same
    /// [`PresignedPost`] an S3 store answers. The limits ride in the URL,
    /// bound into the signature.
    ///
    /// # Errors
    ///
    /// [`StorageError::Invalid`] when the size range is empty, inverted or
    /// above `max_upload_bytes`, the key is invalid, or `content_type` is
    /// not a bare `type/subtype`; [`StorageError::Disabled`].
    pub fn presigned_post_policy(
        &self,
        key: &str,
        max_bytes: u64,
        options: PresignedPostOptions,
    ) -> Result<PresignedPost, StorageError> {
        self.check_enabled()?;
        check_post_limits(options.min_bytes, max_bytes)?;
        if max_bytes > self.inner.max_upload_bytes {
            return Err(StorageError::Invalid(format!(
                "max_bytes must be at most max_upload_bytes ({})",
                self.inner.max_upload_bytes
            )));
        }
        if let Some(content_type) = &options.content_type
            && !is_bare_media_type(content_type)
        {
            return Err(StorageError::Invalid(format!(
                "content_type must be type/subtype, got {}",
                repr_str(content_type)
            )));
        }
        let mut params: IndexMap<String, String> = IndexMap::from([
            ("max_bytes".to_owned(), max_bytes.to_string()),
            ("min_bytes".to_owned(), options.min_bytes.to_string()),
        ]);
        let mut fields: IndexMap<String, String> =
            IndexMap::from([("key".to_owned(), key.to_owned())]);
        if let Some(content_type) = options.content_type {
            params.insert("content_type".to_owned(), content_type.clone());
            fields.insert("Content-Type".to_owned(), content_type);
        }
        let url: String = self.signed_url(
            key,
            options.bucket.as_deref(),
            options.expires,
            LOCAL_STORAGE_POST_PURPOSE,
            &params,
        )?;
        Ok(PresignedPost {
            url,
            max_bytes,
            fields,
        })
    }

    /// Verify a link whose extra query parameters are bound to it, and
    /// return the bound parameters it carried: Python's `verify_link`.
    ///
    /// `uri` is the request's full URI, before any `nest` stripped a
    /// prefix; `names` the parameters the route binds
    /// ([`LOCAL_GET_LINK_PARAMS`] or [`LOCAL_POST_LINK_PARAMS`]).
    ///
    /// # Errors
    ///
    /// [`VerifyPathError::Invalid`] when the signature is missing,
    /// malformed or does not match, [`VerifyPathError::Expired`] when the
    /// link expired.
    pub fn verify_link(
        &self,
        uri: &Uri,
        purpose: &str,
        names: &[&str],
    ) -> Result<IndexMap<String, String>, VerifyPathError> {
        let pairs: Vec<(String, String)> = uri.query().map(query_pairs).unwrap_or_default();
        let last = |name: &str| -> Option<String> {
            pairs
                .iter()
                .rev()
                .find_map(|(key, value)| (key == name).then(|| value.clone()))
        };
        let expires: String = last(SIGNED_URL_EXPIRES_PARAM).unwrap_or_default();
        let signature: String = last(SIGNED_URL_SIGNATURE_PARAM).unwrap_or_default();
        if expires.is_empty()
            || !expires.bytes().all(|byte| byte.is_ascii_digit())
            || expires.len() > PYTHON_MAX_STR_DIGITS
            || signature.is_empty()
        {
            return Err(VerifyPathError::Invalid);
        }
        let significant: &str = expires.trim_start_matches('0');
        let expires_at: i64 = if significant.is_empty() {
            0
        } else {
            significant.parse().map_err(|_| VerifyPathError::Invalid)?
        };
        let mut params: IndexMap<String, String> = IndexMap::new();
        for name in names {
            if let Some(value) = last(name) {
                params.insert((*name).to_owned(), value);
            }
        }
        verify_path_at(
            &unquote(uri.path()),
            expires_at,
            &signature,
            &self.inner.secret,
            &bound_purpose(purpose, &params),
            (self.inner.clock)(),
        )?;
        Ok(params)
    }

    /// The [`SignedPathAuth`] that verifies this store's plain links for
    /// `purpose`: Python's `signature_dependency`, to serve them from a
    /// route of your own.
    ///
    /// # Errors
    ///
    /// [`SignedUrlError`] when the store was built with an empty secret.
    pub fn signature_auth(&self, purpose: &str) -> Result<SignedPathAuth, SignedUrlError> {
        SignedPathAuth::new(self.inner.secret.clone(), purpose)
    }
}
