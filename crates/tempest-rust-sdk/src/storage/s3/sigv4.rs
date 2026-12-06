//! AWS Signature Version 4 as `minio` 7.2.20 writes it (`minio.signer`):
//! request headers, presigned query strings and `POST` policies.
//!
//! The canonical query sorts the `name=value` pairs split at `=`, as
//! `minio`'s `_get_canonical_query_string` does, so a presigned URL comes
//! out byte for byte equal to the Python one.

use std::fmt::Write as _;

use chrono::{DateTime, Utc};
use hmac::{Hmac, KeyInit, Mac};
use sha2::{Digest, Sha256};

use super::url::{SplitUrl, queryencode};

/// The algorithm name every signature carries.
pub(crate) const SIGN_V4_ALGORITHM: &str = "AWS4-HMAC-SHA256";

/// One access key with its secret, and the STS session token of a
/// temporary credential.
#[derive(Clone, PartialEq, Eq)]
pub struct S3Credential {
    /// The S3 access key.
    pub access_key: String,
    /// The S3 secret key.
    pub secret_key: String,
    /// The STS session token, for temporary credentials.
    pub session_token: Option<String>,
}

impl S3Credential {
    /// A long-lived credential, without session token.
    #[must_use]
    pub fn new(access_key: impl Into<String>, secret_key: impl Into<String>) -> Self {
        Self {
            access_key: access_key.into(),
            secret_key: secret_key.into(),
            session_token: None,
        }
    }
}

impl std::fmt::Debug for S3Credential {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("S3Credential")
            .field("access_key", &self.access_key)
            .field("secret_key", &"**********")
            .field(
                "session_token",
                &self.session_token.as_ref().map(|_| "**********"),
            )
            .finish()
    }
}

/// `minio.time.to_amz_date`: `%Y%m%dT%H%M%SZ`.
pub(crate) fn amz_date(date: DateTime<Utc>) -> String {
    date.format("%Y%m%dT%H%M%SZ").to_string()
}

/// `minio.time.to_signer_date`: `%Y%m%d`.
fn signer_date(date: DateTime<Utc>) -> String {
    date.format("%Y%m%d").to_string()
}

fn hmac_sha256(key: &[u8], data: &[u8]) -> Vec<u8> {
    let Ok(mut mac) = <Hmac<Sha256> as KeyInit>::new_from_slice(key) else {
        return Vec::new();
    };
    mac.update(data);
    mac.finalize().into_bytes().to_vec()
}

fn hex(bytes: &[u8]) -> String {
    let mut text: String = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(text, "{byte:02x}");
    }
    text
}

/// `minio.helpers.sha256_hash`: the hex SHA-256 of `data`.
pub(crate) fn sha256_hash(data: &[u8]) -> String {
    hex(&Sha256::digest(data))
}

fn scope(date: DateTime<Utc>, region: &str) -> String {
    format!("{}/{region}/s3/aws4_request", signer_date(date))
}

fn signing_key(secret_key: &str, date: DateTime<Utc>, region: &str) -> Vec<u8> {
    let date_key: Vec<u8> = hmac_sha256(
        format!("AWS4{secret_key}").as_bytes(),
        signer_date(date).as_bytes(),
    );
    let region_key: Vec<u8> = hmac_sha256(&date_key, region.as_bytes());
    let service_key: Vec<u8> = hmac_sha256(&region_key, b"s3");
    hmac_sha256(&service_key, b"aws4_request")
}

fn string_to_sign(date: DateTime<Utc>, scope: &str, canonical_request: &str) -> String {
    format!(
        "{SIGN_V4_ALGORITHM}\n{}\n{scope}\n{}",
        amz_date(date),
        sha256_hash(canonical_request.as_bytes())
    )
}

/// `minio`'s `_get_canonical_query_string`: the `&`-separated pairs, each
/// split at `=` and sorted as lists.
fn canonical_query(query: &str) -> String {
    let mut pairs: Vec<Vec<&str>> = query
        .split('&')
        .map(|pair| pair.split('=').collect())
        .collect();
    pairs.sort();
    pairs
        .iter()
        .map(|parts| parts.join("="))
        .collect::<Vec<String>>()
        .join("&")
}

/// `minio`'s `_get_canonical_headers`: lowercase names, sorted, runs of
/// spaces collapsed, without `authorization` and `user-agent`.
fn canonical_headers(headers: &[(String, String)]) -> (String, String) {
    let mut ordered: Vec<(String, String)> = Vec::new();
    for (name, value) in headers {
        let name: String = name.to_lowercase();
        if name == "authorization" || name == "user-agent" {
            continue;
        }
        let mut collapsed: String = String::with_capacity(value.len());
        let mut previous_space: bool = false;
        for character in value.chars() {
            if character == ' ' {
                if !previous_space {
                    collapsed.push(' ');
                }
                previous_space = true;
            } else {
                collapsed.push(character);
                previous_space = false;
            }
        }
        let value: String = crate::python::strip(&collapsed).to_owned();
        if let Some(existing) = ordered.iter_mut().find(|(known, _)| *known == name) {
            existing.1 = value;
        } else {
            ordered.push((name, value));
        }
    }
    ordered.sort();
    let signed: String = ordered
        .iter()
        .map(|(name, _)| name.as_str())
        .collect::<Vec<&str>>()
        .join(";");
    let canonical: String = ordered
        .iter()
        .map(|(name, value)| format!("{name}:{value}"))
        .collect::<Vec<String>>()
        .join("\n");
    (canonical, signed)
}

/// `minio.signer.sign_v4_s3`: the `Authorization` header of a request
/// whose headers (`Host` and `x-amz-date` included) are `headers`.
pub(crate) fn authorization(
    method: &str,
    url: &SplitUrl,
    region: &str,
    headers: &[(String, String)],
    credential: &S3Credential,
    content_sha256: &str,
    date: DateTime<Utc>,
) -> String {
    let scope: String = scope(date, region);
    let (canonical, signed): (String, String) = canonical_headers(headers);
    let path: &str = if url.path.is_empty() { "/" } else { &url.path };
    let request: String = format!(
        "{method}\n{path}\n{}\n{canonical}\n\n{signed}\n{content_sha256}",
        canonical_query(&url.query)
    );
    let signature: String = hex(&hmac_sha256(
        &signing_key(&credential.secret_key, date, region),
        string_to_sign(date, &scope, &request).as_bytes(),
    ));
    format!(
        "{SIGN_V4_ALGORITHM} Credential={}/{scope}, SignedHeaders={signed}, Signature={signature}",
        credential.access_key
    )
}

/// `minio.signer.presign_v4`: `url` with the `X-Amz-*` query parameters
/// and the signature appended.
pub(crate) fn presign_v4(
    method: &str,
    url: &SplitUrl,
    region: &str,
    credential: &S3Credential,
    date: DateTime<Utc>,
    expires: i64,
) -> SplitUrl {
    let scope: String = scope(date, region);
    let mut query: String = if url.query.is_empty() {
        String::new()
    } else {
        format!("{}&", url.query)
    };
    let _ = write!(
        query,
        "X-Amz-Algorithm={SIGN_V4_ALGORITHM}&X-Amz-Credential={}&X-Amz-Date={}&X-Amz-Expires={expires}&X-Amz-SignedHeaders=host",
        queryencode(&format!("{}/{scope}", credential.access_key)),
        amz_date(date),
    );
    let path: &str = if url.path.is_empty() { "/" } else { &url.path };
    let request: String = format!(
        "{method}\n{path}\n{}\nhost:{}\n\nhost\nUNSIGNED-PAYLOAD",
        canonical_query(&query),
        url.netloc
    );
    let signature: String = hex(&hmac_sha256(
        &signing_key(&credential.secret_key, date, region),
        string_to_sign(date, &scope, &request).as_bytes(),
    ));
    SplitUrl {
        query: format!("{query}&X-Amz-Signature={}", queryencode(&signature)),
        ..url.clone()
    }
}

/// `minio.signer.get_credential_string`.
pub(crate) fn credential_string(access_key: &str, date: DateTime<Utc>, region: &str) -> String {
    format!("{access_key}/{}", scope(date, region))
}

/// `minio.signer.post_presign_v4`: the signature of a base64 `POST`
/// policy.
pub(crate) fn post_presign_v4(
    policy: &str,
    secret_key: &str,
    date: DateTime<Utc>,
    region: &str,
) -> String {
    hex(&hmac_sha256(
        &signing_key(secret_key, date, region),
        policy.as_bytes(),
    ))
}
