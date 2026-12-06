//! Presigned links of the S3 client and the nginx hand-off: Python's
//! `presigned_get_url`, `presigned_put_url`, `presigned_post_policy`,
//! `accel_redirect_response`, `serve_object` and `presign.download_overrides`.

use axum::body::Body;
use axum::http::{HeaderName, HeaderValue, StatusCode};
use axum::response::Response;
use chrono::{DateTime, TimeDelta, Utc};
use indexmap::IndexMap;
use serde_json::{Value, json};

use super::sigv4::{SIGN_V4_ALGORITHM, amz_date, credential_string, post_presign_v4, presign_v4};
use super::transport::Route;
use super::url::{SplitUrl, check_bucket_name, check_object_name};
use super::{AsyncMinioClient, check_accel_prefix};
use crate::encoding::encode_base64_standard;
use crate::python::{dumps_ascii, repr_str};
use crate::storage::download::{DownloadOptions, build_content_disposition};
use crate::storage::error::StorageError;
use crate::storage::local::is_bare_media_type;
use crate::storage::local::{
    PresignedGetOptions, PresignedPost, PresignedPostOptions, PresignedPutOptions,
    check_post_limits,
};

/// Longest presign lifetime `minio` signs: seven days, in seconds.
const MAX_PRESIGN_SECONDS: i64 = 604_800;

/// Build the S3 `response-*` overrides a download link signs: Python's
/// `download_overrides`.
///
/// Nothing is overridden unless asked. `Content-Disposition` is signed when
/// `filename` or `as_attachment` is given (`inline` only for an
/// inline-safe `media_type`; the name defaults to the key's basename).
///
/// ```
/// use tempest_rust_sdk::storage::download_overrides;
///
/// let overrides = download_overrides("docs/a.pdf", None, Some("application/pdf"), Some(false))?;
/// assert_eq!(
///     overrides["response-content-disposition"],
///     "inline; filename=\"a.pdf\"; filename*=UTF-8''a.pdf",
/// );
/// assert_eq!(overrides["response-content-type"], "application/pdf");
/// assert!(download_overrides("a", None, None, None)?.is_empty());
/// # Ok::<(), tempest_rust_sdk::storage::StorageError>(())
/// ```
///
/// # Errors
///
/// [`StorageError::Invalid`] when `media_type` is not a bare
/// `type/subtype`.
pub fn download_overrides(
    key: &str,
    filename: Option<&str>,
    media_type: Option<&str>,
    as_attachment: Option<bool>,
) -> Result<IndexMap<String, String>, StorageError> {
    if let Some(media_type) = media_type
        && !is_bare_media_type(media_type)
    {
        return Err(StorageError::Invalid(format!(
            "media_type must be type/subtype, got {}",
            repr_str(media_type)
        )));
    }
    let mut overrides: IndexMap<String, String> = IndexMap::new();
    if filename.is_some() || as_attachment.is_some() {
        let name: &str = filename
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| key.rsplit('/').next().unwrap_or(key));
        overrides.insert(
            "response-content-disposition".to_owned(),
            build_content_disposition(name, as_attachment.unwrap_or(true), media_type),
        );
    }
    if let Some(media_type) = media_type {
        overrides.insert("response-content-type".to_owned(), media_type.to_owned());
    }
    Ok(overrides)
}

/// Options of [`AsyncMinioClient::accel_redirect_response`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccelRedirectOptions {
    /// Source bucket; `None` for the default.
    pub bucket: Option<String>,
    /// The nginx `internal` location, starting with `/`; `None` uses the
    /// client's `accel_prefix`.
    pub internal_prefix: Option<String>,
    /// Lifetime of the internal presigned URL. Default five minutes.
    pub expires: TimeDelta,
    /// Name presented to the client; default the key's basename.
    pub filename: Option<String>,
    /// `Content-Type` the store answers with, a bare `type/subtype`;
    /// `None` keeps the stored one.
    pub media_type: Option<String>,
    /// `true` (default) forces a download; `false` asks for `inline`,
    /// granted only for an inline-safe `media_type`.
    pub as_attachment: bool,
    /// `Cache-Control` the store answers with.
    pub cache_control: Option<String>,
    /// Extra headers on the app's response, in order.
    pub headers: Vec<(String, String)>,
}

impl Default for AccelRedirectOptions {
    fn default() -> Self {
        Self {
            bucket: None,
            internal_prefix: None,
            expires: TimeDelta::minutes(5),
            filename: None,
            media_type: None,
            as_attachment: true,
            cache_control: None,
            headers: Vec::new(),
        }
    }
}

impl AsyncMinioClient {
    /// `minio`'s `get_presigned_url` on `route`.
    fn presign(
        &self,
        route: &Route,
        method: &str,
        bucket: &str,
        key: &str,
        expires: TimeDelta,
        mut query: Vec<(String, String)>,
    ) -> Result<String, StorageError> {
        check_bucket_name(bucket, false, route.base.is_aws_host())?;
        check_object_name(key)?;
        if expires < TimeDelta::seconds(1) || expires > TimeDelta::seconds(MAX_PRESIGN_SECONDS) {
            return Err(StorageError::Invalid(
                "expires must be between 1 second to 7 days".to_owned(),
            ));
        }
        if let Some(token) = route
            .credential
            .as_ref()
            .and_then(|credential| credential.session_token.clone())
        {
            query.push(("X-Amz-Security-Token".to_owned(), token));
        }
        let url: SplitUrl = route.base.build(method, Some(bucket), Some(key), &query)?;
        let Some(credential) = &route.credential else {
            return Ok(url.unsplit());
        };
        Ok(presign_v4(
            method,
            &url,
            route.base.region(),
            credential,
            (self.inner.clock)(),
            expires.num_seconds(),
        )
        .unsplit())
    }

    /// A temporary download URL, signed against `public_endpoint` when set.
    /// `filename`, `media_type` and `as_attachment` are signed in as S3
    /// `response-*` overrides; with none of them the store answers with what
    /// it stored.
    ///
    /// # Errors
    ///
    /// [`StorageError::Invalid`] when `media_type` is not a bare
    /// `type/subtype`, the bucket or key is invalid, or `expires` is not
    /// within one second and seven days; [`StorageError::Disabled`].
    pub fn presigned_get_url(
        &self,
        key: &str,
        options: PresignedGetOptions,
    ) -> Result<String, StorageError> {
        let PresignedGetOptions {
            bucket,
            expires,
            filename,
            media_type,
            as_attachment,
        } = options;
        let overrides: IndexMap<String, String> = download_overrides(
            key,
            filename.as_deref(),
            media_type.as_deref(),
            as_attachment,
        )?;
        let target: &str = self.bucket(bucket.as_deref());
        let route: &Route = &self.credentialed_for(target)?.1.presign;
        self.presign(
            route,
            "GET",
            target,
            key,
            expires,
            overrides.into_iter().collect(),
        )
    }

    /// A temporary upload URL the browser `PUT`s the bytes to, signed
    /// against `public_endpoint` when set. Nothing about the body is
    /// signed: [`presigned_post_policy`](Self::presigned_post_policy) caps
    /// the size.
    ///
    /// # Errors
    ///
    /// As [`presigned_get_url`](Self::presigned_get_url).
    pub fn presigned_put_url(
        &self,
        key: &str,
        options: &PresignedPutOptions,
    ) -> Result<String, StorageError> {
        let target: &str = self.bucket(options.bucket.as_deref());
        let route: &Route = &self.credentialed_for(target)?.1.presign;
        self.presign(route, "PUT", target, key, options.expires, Vec::new())
    }

    /// A form upload the store itself caps at `max_bytes`: an S3 `POST`
    /// policy with `content-length-range` and `eq` conditions on the key
    /// (and `Content-Type`, when given). The URL is path-style on the
    /// signing host.
    ///
    /// # Errors
    ///
    /// [`StorageError::Invalid`] when the size range is empty or inverted,
    /// `content_type` is not a bare `type/subtype`, the bucket is invalid,
    /// or the client has no credential; [`StorageError::Disabled`].
    pub fn presigned_post_policy(
        &self,
        key: &str,
        max_bytes: u64,
        options: PresignedPostOptions,
    ) -> Result<PresignedPost, StorageError> {
        let target: &str = self.bucket(options.bucket.as_deref());
        let route: &Route = &self.credentialed_for(target)?.1.presign;
        check_post_limits(options.min_bytes, max_bytes)?;
        if let Some(content_type) = &options.content_type
            && !is_bare_media_type(content_type)
        {
            return Err(StorageError::Invalid(format!(
                "content_type must be type/subtype, got {}",
                repr_str(content_type)
            )));
        }
        check_bucket_name(target, false, false)?;
        let Some(credential) = &route.credential else {
            return Err(StorageError::Invalid(
                "anonymous access does not require presigned post form-data".to_owned(),
            ));
        };
        check_bucket_name(target, false, route.base.is_aws_host())?;
        let now: DateTime<Utc> = (self.inner.clock)();
        let expiration: DateTime<Utc> = now + options.expires;
        let region: &str = route.base.region();
        let credential_text: String = credential_string(&credential.access_key, now, region);
        let date: String = amz_date(now);
        let mut conditions: Vec<Value> =
            vec![json!(["eq", "$bucket", target]), json!(["eq", "$key", key])];
        if let Some(content_type) = &options.content_type {
            conditions.push(json!(["eq", "$Content-Type", content_type]));
        }
        conditions.push(json!([
            "content-length-range",
            options.min_bytes,
            max_bytes
        ]));
        conditions.push(json!(["eq", "$x-amz-algorithm", SIGN_V4_ALGORITHM]));
        conditions.push(json!(["eq", "$x-amz-credential", credential_text]));
        if let Some(token) = &credential.session_token {
            conditions.push(json!(["eq", "$x-amz-security-token", token]));
        }
        conditions.push(json!(["eq", "$x-amz-date", date]));
        let policy: Value = json!({
            "expiration": expiration.format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string(),
            "conditions": conditions,
        });
        let encoded: String = encode_base64_standard(dumps_ascii(&policy, false).as_bytes());
        let signature: String = post_presign_v4(&encoded, &credential.secret_key, now, region);
        let mut fields: IndexMap<String, String> =
            IndexMap::from([("key".to_owned(), key.to_owned())]);
        if let Some(content_type) = options.content_type {
            fields.insert("Content-Type".to_owned(), content_type);
        }
        fields.insert("x-amz-algorithm".to_owned(), SIGN_V4_ALGORITHM.to_owned());
        fields.insert("x-amz-credential".to_owned(), credential_text);
        fields.insert("x-amz-date".to_owned(), date);
        fields.insert("policy".to_owned(), encoded);
        fields.insert("x-amz-signature".to_owned(), signature);
        if let Some(token) = &credential.session_token {
            fields.insert("x-amz-security-token".to_owned(), token.clone());
        }
        let host: &str = self
            .inner
            .public_endpoint
            .as_deref()
            .unwrap_or(&self.inner.endpoint);
        let scheme: &str = if self.inner.public_secure {
            "https"
        } else {
            "http"
        };
        Ok(PresignedPost {
            url: format!("{scheme}://{host}/{target}"),
            max_bytes,
            fields,
        })
    }

    /// Hand the transfer to nginx: an empty `200` carrying
    /// `X-Accel-Redirect: <internal_prefix><bucket>/<key>?X-Amz-...`, a URL
    /// presigned against the **internal** `endpoint`. `Content-Disposition`,
    /// `Content-Type` and `Cache-Control` are signed into it as S3
    /// `response-*` overrides; no `stat` is made.
    ///
    /// # Errors
    ///
    /// [`StorageError::Invalid`] when `internal_prefix` does not start with
    /// `/` or `media_type` is not a bare `type/subtype`, and as
    /// [`presigned_get_url`](Self::presigned_get_url).
    pub fn accel_redirect_response(
        &self,
        key: &str,
        options: AccelRedirectOptions,
    ) -> Result<Response, StorageError> {
        let prefix: &str = match &options.internal_prefix {
            Some(prefix) => check_accel_prefix(prefix)?,
            None => &self.inner.accel_prefix,
        };
        let mut overrides: IndexMap<String, String> = download_overrides(
            key,
            options.filename.as_deref(),
            options.media_type.as_deref(),
            Some(options.as_attachment),
        )?;
        if let Some(cache_control) = options.cache_control {
            overrides.insert("response-cache-control".to_owned(), cache_control);
        }
        let target: &str = self.bucket(options.bucket.as_deref());
        let route: &Route = self.server(target)?;
        let url: String = self.presign(
            route,
            "GET",
            target,
            key,
            options.expires,
            overrides.into_iter().collect(),
        )?;
        let (path_and_query, query): (&str, &str) = {
            let after_scheme: &str = url.split_once("://").map_or(url.as_str(), |(_, rest)| rest);
            let path: &str = after_scheme
                .find('/')
                .map_or("", |index| &after_scheme[index..]);
            path.split_once('?').unwrap_or((path, ""))
        };
        let mut response: Response = Response::new(Body::empty());
        *response.status_mut() = StatusCode::OK;
        for (name, value) in &options.headers {
            if let (Ok(name), Ok(value)) = (
                HeaderName::try_from(name.as_str()),
                HeaderValue::from_str(value),
            ) {
                response.headers_mut().insert(name, value);
            }
        }
        let redirect: String = format!("{}{path_and_query}?{query}", prefix.trim_end_matches('/'));
        if let Ok(value) = HeaderValue::from_str(&redirect) {
            response.headers_mut().insert("x-accel-redirect", value);
        }
        response
            .headers_mut()
            .insert("content-length", HeaderValue::from_static("0"));
        Ok(response)
    }

    /// Serve an object the way the client's `accel_redirect` says:
    /// [`download_response`](Self::download_response) through the app, or
    /// [`accel_redirect_response`](Self::accel_redirect_response) into
    /// `accel_prefix` (where `request` and `chunk_size` are unused).
    ///
    /// # Errors
    ///
    /// As the mode's method.
    pub async fn serve_object(
        &self,
        key: &str,
        options: DownloadOptions,
    ) -> Result<Response, StorageError> {
        if self.inner.accel_redirect {
            return self.accel_redirect_response(
                key,
                AccelRedirectOptions {
                    bucket: options.bucket,
                    filename: options.filename,
                    media_type: options.media_type,
                    as_attachment: options.as_attachment,
                    cache_control: options.cache_control,
                    headers: options.headers,
                    ..AccelRedirectOptions::default()
                },
            );
        }
        self.download_response(key, options).await
    }
}
