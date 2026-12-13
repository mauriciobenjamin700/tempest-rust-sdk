//! One signed request to the store and the reading of its answer:
//! `minio`'s `_build_headers`, `_url_open` and `_execute`.

use std::time::Duration;

use axum::body::Bytes;
use md5::{Digest, Md5};
use reqwest::header::HeaderMap;

use super::sigv4::{S3Credential, amz_date, authorization, sha256_hash};
use super::url::{BaseUrl, SplitUrl};
use super::xml;
use crate::encoding::encode_base64_standard;
use crate::storage::error::{S3Error, StorageError};
use crate::storage::local::WallClock;

/// Retries after the first attempt, as `minio`'s `Retry(total=5)`.
const MAX_RETRIES: u32 = 5;

/// `Retry(backoff_factor=0.2)`.
const BACKOFF_FACTOR_MILLIS: u64 = 200;

/// Statuses retried on an idempotent method: `status_forcelist`.
const RETRY_STATUSES: [u16; 4] = [500, 502, 503, 504];

/// The answers of a request that succeeded: `200`, `204` and `206`.
const SUCCESS_STATUSES: [u16; 3] = [200, 204, 206];

/// One credential on one endpoint: what a `minio.Minio` instance holds.
#[derive(Debug, Clone)]
pub(crate) struct Route {
    pub(crate) base: BaseUrl,
    pub(crate) credential: Option<S3Credential>,
}

/// A request before it is signed.
#[derive(Debug, Default)]
pub(crate) struct S3Request<'a> {
    pub(crate) method: &'a str,
    pub(crate) bucket: Option<&'a str>,
    pub(crate) object: Option<&'a str>,
    pub(crate) query: Vec<(String, String)>,
    pub(crate) headers: Vec<(String, String)>,
    pub(crate) body: Bytes,
    /// Signing region instead of the endpoint's (`make_bucket`).
    pub(crate) region: Option<&'a str>,
}

/// `minio.helpers.md5sum_hash`: the base64 MD5 of `data`.
pub(crate) fn md5sum_hash(data: &[u8]) -> String {
    encode_base64_standard(&Md5::digest(data))
}

fn transport(error: &reqwest::Error) -> StorageError {
    StorageError::transport(error)
}

fn header(headers: &HeaderMap, name: &str) -> Option<String> {
    headers
        .get(name)
        .and_then(|value| value.to_str().ok())
        .map(ToOwned::to_owned)
}

/// `urllib3`'s backoff before retry `attempt` (1-based): none before the
/// first retry, then `0.2 * 2 ** (attempt - 1)` seconds.
fn backoff(attempt: u32) -> Duration {
    if attempt <= 1 {
        return Duration::ZERO;
    }
    Duration::from_millis(BACKOFF_FACTOR_MILLIS << (attempt - 1))
}

impl Route {
    /// Sign and send `request`, retrying a connection failure and, on a
    /// method other than `POST`, a `5xx` of [`RETRY_STATUSES`].
    ///
    /// # Errors
    ///
    /// [`StorageError::Refused`], [`StorageError::Unavailable`] or
    /// [`StorageError::ObjectNotFound`] for an error answer or a transport
    /// failure; [`StorageError::Io`] for an error body that is not
    /// well-formed XML.
    pub(crate) async fn execute(
        &self,
        http: &reqwest::Client,
        clock: &WallClock,
        request: S3Request<'_>,
    ) -> Result<reqwest::Response, StorageError> {
        let url: SplitUrl = self.base.build(
            request.method,
            request.bucket,
            request.object,
            &request.query,
        )?;
        let region: &str = request.region.unwrap_or_else(|| self.base.region());
        let method: reqwest::Method = reqwest::Method::from_bytes(request.method.as_bytes())
            .map_err(|error| StorageError::Invalid(error.to_string()))?;
        let mut attempt: u32 = 0;
        loop {
            let headers: Vec<(String, String)> = self.signed_headers(clock, &url, region, &request);
            let mut builder: reqwest::RequestBuilder = http.request(method.clone(), url.unsplit());
            for (name, value) in &headers {
                if !name.eq_ignore_ascii_case("host")
                    && !name.eq_ignore_ascii_case("content-length")
                {
                    builder = builder.header(name.as_str(), value.as_str());
                }
            }
            if !request.body.is_empty() {
                builder = builder.body(request.body.clone());
            }
            let retryable: bool = attempt < MAX_RETRIES;
            match builder.send().await {
                Err(error) if retryable && (error.is_connect() || error.is_timeout()) => {}
                Err(error) => return Err(transport(&error)),
                Ok(response) => {
                    let status: u16 = response.status().as_u16();
                    if SUCCESS_STATUSES.contains(&status) {
                        return Ok(response);
                    }
                    if !(retryable && request.method != "POST" && RETRY_STATUSES.contains(&status))
                    {
                        return Err(self
                            .error(
                                request.method,
                                request.bucket,
                                request.object,
                                &url,
                                response,
                            )
                            .await);
                    }
                }
            }
            attempt += 1;
            tokio::time::sleep(backoff(attempt)).await;
        }
    }

    /// `_build_headers` plus the `Authorization` of `sign_v4_s3`.
    fn signed_headers(
        &self,
        clock: &WallClock,
        url: &SplitUrl,
        region: &str,
        request: &S3Request<'_>,
    ) -> Vec<(String, String)> {
        let mut headers: Vec<(String, String)> = request.headers.clone();
        let has_md5: bool = headers.iter().any(|(name, _)| name == "Content-MD5");
        headers.push(("Host".to_owned(), url.netloc.clone()));
        if !request.body.is_empty() {
            headers.push(("Content-Length".to_owned(), request.body.len().to_string()));
        }
        let mut content_sha256: Option<String> = None;
        let mut md5sum: Option<String> = None;
        let body: Option<&[u8]> = (!request.body.is_empty()).then_some(&request.body[..]);
        if self.credential.is_some() {
            if self.base.is_https() {
                content_sha256 = Some("UNSIGNED-PAYLOAD".to_owned());
                md5sum = body.filter(|_| !has_md5).map(md5sum_hash);
            } else {
                content_sha256 = Some(sha256_hash(body.unwrap_or_default()));
            }
        } else {
            md5sum = body.filter(|_| !has_md5).map(md5sum_hash);
        }
        if let Some(md5sum) = md5sum {
            headers.push(("Content-MD5".to_owned(), md5sum));
        }
        if let Some(sha256) = &content_sha256 {
            headers.push(("x-amz-content-sha256".to_owned(), sha256.clone()));
        }
        if let Some(token) = self
            .credential
            .as_ref()
            .and_then(|credential| credential.session_token.as_ref())
        {
            headers.push(("X-Amz-Security-Token".to_owned(), token.clone()));
        }
        let date = clock();
        headers.push(("x-amz-date".to_owned(), amz_date(date)));
        if let Some(credential) = &self.credential {
            let value: String = authorization(
                request.method,
                url,
                region,
                &headers,
                credential,
                content_sha256.as_deref().unwrap_or_default(),
                date,
            );
            headers.push(("Authorization".to_owned(), value));
        }
        headers
    }

    /// The error of a failed answer, as `_url_open` builds it.
    async fn error(
        &self,
        method: &str,
        bucket: Option<&str>,
        object: Option<&str>,
        url: &SplitUrl,
        response: reqwest::Response,
    ) -> StorageError {
        let status: u16 = response.status().as_u16();
        let headers: HeaderMap = response.headers().clone();
        let body: Bytes = match response.bytes().await {
            Ok(body) => body,
            Err(error) => return transport(&error),
        };
        let content_type: Option<String> = header(&headers, "content-type");
        let is_xml: bool = content_type
            .as_deref()
            .unwrap_or_default()
            .split(';')
            .any(|part| part == "application/xml");
        if method != "HEAD" && !is_xml {
            if status == 304 && body.is_empty() {
                return StorageError::from_status(
                    status,
                    format!("server failed with HTTP status code {status}"),
                );
            }
            return StorageError::from_status(
                status,
                format!(
                    "non-XML response from server; Response code: {status}, Content-Type: {}, Body: {}",
                    content_type.as_deref().unwrap_or("None"),
                    if body.is_empty() {
                        "None".to_owned()
                    } else {
                        String::from_utf8_lossy(&body).into_owned()
                    }
                ),
            );
        }
        if body.is_empty() && method != "HEAD" {
            return StorageError::from_status(
                status,
                format!(
                    "non-XML response from server; Response code: {status}, Content-Type: {}, Body: None",
                    content_type.as_deref().unwrap_or("None"),
                ),
            );
        }
        if !body.is_empty() {
            return match xml::parse(&String::from_utf8_lossy(&body)) {
                Ok(element) => StorageError::from_s3(S3Error {
                    status,
                    code: element.findtext("Code"),
                    message: element.findtext("Message"),
                    resource: element.findtext("Resource"),
                    request_id: element.findtext("RequestId"),
                    host_id: element.findtext("HostId"),
                    bucket_name: element.findtext("BucketName"),
                    object_name: element.findtext("Key"),
                }),
                Err(error) => error,
            };
        }
        let (code, message): (&str, &str) = match status {
            301 => ("PermanentRedirect", "Moved Permanently"),
            307 => ("Redirect", "Temporary redirect"),
            400 => ("BadRequest", "Bad request"),
            403 => ("AccessDenied", "Access denied"),
            404 if object.is_some() => ("NoSuchKey", "Object does not exist"),
            404 | 409 if bucket.is_some() => ("NoSuchBucket", "Bucket does not exist"),
            404 => ("ResourceNotFound", "Request resource not found"),
            409 => ("ResourceConflict", "Request resource conflicts"),
            405 | 501 => (
                "MethodNotAllowed",
                "The specified method is not allowed against this resource",
            ),
            _ => {
                return StorageError::from_status(
                    status,
                    format!("server failed with HTTP status code {status}"),
                );
            }
        };
        let mut message: String = message.to_owned();
        if matches!(status, 301 | 307 | 400)
            && let Some(region) = header(&headers, "x-amz-bucket-region")
        {
            message = format!("{message}; use region {region}");
        }
        StorageError::from_s3(S3Error {
            status,
            code: Some(code.to_owned()),
            message: Some(message),
            resource: Some(url.path.clone()),
            request_id: header(&headers, "x-amz-request-id"),
            host_id: header(&headers, "x-amz-id-2"),
            bucket_name: bucket.map(ToOwned::to_owned),
            object_name: object.map(ToOwned::to_owned),
        })
    }
}
