//! Uploads, single-request or multipart: `minio`'s `put_object` and the
//! part arithmetic of `minio.helpers.get_part_info`.

use axum::body::Bytes;
use indexmap::IndexMap;
use tokio::io::{AsyncRead, AsyncReadExt};

use super::transport::{Route, S3Request, md5sum_hash};
use super::xml;
use crate::storage::error::StorageError;
use crate::storage::local::WallClock;

/// Smallest part S3 accepts but the last: 5 MiB.
pub(crate) const MIN_PART_SIZE: u64 = 5 * 1024 * 1024;

/// Largest part S3 accepts: 5 GiB. Also the largest single-request copy.
pub(crate) const MAX_PART_SIZE: u64 = 5 * 1024 * 1024 * 1024;

/// Largest object a multipart upload builds: 5 TiB.
const MAX_MULTIPART_OBJECT_SIZE: u64 = 5 * 1024 * 1024 * 1024 * 1024;

/// Most parts in one upload.
const MAX_MULTIPART_COUNT: u64 = 10_000;

/// Headers that `minio`'s `normalize_headers` keeps as headers; any other
/// metadata name is user metadata.
const STANDARD_HEADERS: [&str; 5] = [
    "cache-control",
    "content-encoding",
    "content-type",
    "content-disposition",
    "content-language",
];

fn invalid(message: String) -> StorageError {
    StorageError::Invalid(message)
}

/// `minio.helpers.get_part_info`: the part size and count of an object of
/// `object_size` bytes (`None` when unknown, a count of `None`).
/// `part_size` `0` picks the smallest size within 10 000 parts.
pub(crate) fn get_part_info(
    object_size: Option<u64>,
    part_size: u64,
) -> Result<(u64, Option<u64>), StorageError> {
    if part_size > 0 {
        if part_size < MIN_PART_SIZE {
            return Err(invalid(format!(
                "part size {part_size} is not supported; minimum allowed 5MiB"
            )));
        }
        if part_size > MAX_PART_SIZE {
            return Err(invalid(format!(
                "part size {part_size} is not supported; maximum allowed 5GiB"
            )));
        }
    }
    let Some(object_size) = object_size else {
        if part_size == 0 {
            return Err(invalid(
                "valid part size must be provided when object size is unknown".to_owned(),
            ));
        }
        return Ok((part_size, None));
    };
    if object_size > MAX_MULTIPART_OBJECT_SIZE {
        return Err(invalid(format!(
            "object size {object_size} is not supported; maximum allowed 5TiB"
        )));
    }
    let size: u64 = if part_size > 0 {
        part_size.min(object_size)
    } else {
        object_size
            .div_ceil(MAX_MULTIPART_COUNT)
            .div_ceil(MIN_PART_SIZE)
            * MIN_PART_SIZE
    };
    let count: u64 = if size == 0 {
        1
    } else {
        object_size.div_ceil(size)
    };
    if count > MAX_MULTIPART_COUNT {
        return Err(invalid(format!(
            "object size {object_size} and part size {size} make more than {MAX_MULTIPART_COUNT} parts for upload"
        )));
    }
    Ok((size, Some(count)))
}

/// `minio.helpers.genheaders` for metadata alone, then `Content-Type`:
/// standard and `x-amz-*` names stay headers, the rest become
/// `X-Amz-Meta-<name>` and must be US-ASCII.
pub(crate) fn object_headers(
    metadata: &IndexMap<String, String>,
    content_type: &str,
) -> Result<Vec<(String, String)>, StorageError> {
    let mut headers: Vec<(String, String)> = Vec::new();
    let mut user: Vec<(String, String)> = Vec::new();
    for (name, value) in metadata {
        let lower: String = name.to_lowercase();
        if lower.starts_with("x-amz-") || STANDARD_HEADERS.contains(&lower.as_str()) {
            headers.push((name.clone(), value.clone()));
        } else {
            if !value.is_ascii() {
                return Err(invalid(format!(
                    "unsupported metadata value {value}; only US-ASCII encoded characters are supported"
                )));
            }
            user.push((format!("X-Amz-Meta-{name}"), value.clone()));
        }
    }
    headers.extend(user);
    headers.retain(|(name, _)| !name.eq_ignore_ascii_case("content-type"));
    let content_type: &str = if content_type.is_empty() {
        "application/octet-stream"
    } else {
        content_type
    };
    headers.push(("Content-Type".to_owned(), content_type.to_owned()));
    Ok(headers)
}

/// Read up to `size` bytes, fewer only at the end of `reader`:
/// `minio.helpers.read_part_data`.
async fn read_part<R: AsyncRead + Unpin>(
    reader: &mut R,
    size: u64,
    mut part: Vec<u8>,
) -> Result<Vec<u8>, StorageError> {
    let wanted: usize = usize::try_from(size).unwrap_or(usize::MAX);
    let mut buffer: Vec<u8> = vec![0; 64 * 1024];
    while part.len() < wanted {
        let room: usize = (wanted - part.len()).min(buffer.len());
        let read: usize = reader.read(&mut buffer[..room]).await?;
        if read == 0 {
            break;
        }
        part.extend_from_slice(&buffer[..read]);
    }
    Ok(part)
}

/// Where one upload goes and with which headers.
pub(crate) struct Upload<'a> {
    pub(crate) route: &'a Route,
    pub(crate) http: &'a reqwest::Client,
    pub(crate) clock: &'a WallClock,
    pub(crate) bucket: &'a str,
    pub(crate) key: &'a str,
    pub(crate) headers: Vec<(String, String)>,
}

fn etag_of(response: &reqwest::Response) -> String {
    response
        .headers()
        .get("etag")
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .replace('"', "")
}

impl Upload<'_> {
    async fn put(
        &self,
        data: Vec<u8>,
        headers: Vec<(String, String)>,
        query: Vec<(String, String)>,
    ) -> Result<String, StorageError> {
        let response: reqwest::Response = self
            .route
            .execute(
                self.http,
                self.clock,
                S3Request {
                    method: "PUT",
                    bucket: Some(self.bucket),
                    object: Some(self.key),
                    query,
                    headers,
                    body: Bytes::from(data),
                    region: None,
                },
            )
            .await?;
        Ok(etag_of(&response))
    }

    async fn text(
        &self,
        method: &'static str,
        query: Vec<(String, String)>,
        headers: Vec<(String, String)>,
        body: String,
    ) -> Result<String, StorageError> {
        let response: reqwest::Response = self
            .route
            .execute(
                self.http,
                self.clock,
                S3Request {
                    method,
                    bucket: Some(self.bucket),
                    object: Some(self.key),
                    query,
                    headers,
                    body: Bytes::from(body),
                    region: None,
                },
            )
            .await?;
        response
            .text()
            .await
            .map_err(|error| StorageError::Io(std::io::Error::other(error.to_string())))
    }

    async fn upload_parts<R: AsyncRead + Unpin>(
        &self,
        id: &str,
        reader: &mut R,
        parts: &mut Parts,
        mut data: Vec<u8>,
        mut stop: bool,
    ) -> Result<Vec<(u32, String)>, StorageError> {
        let mut etags: Vec<(u32, String)> = Vec::new();
        loop {
            let number: u32 = u32::try_from(parts.number).unwrap_or(u32::MAX);
            let query: Vec<(String, String)> = vec![
                ("partNumber".to_owned(), number.to_string()),
                ("uploadId".to_owned(), id.to_owned()),
            ];
            etags.push((number, self.put(data, Vec::new(), query).await?));
            if stop {
                return Ok(etags);
            }
            (data, stop) = parts.next(reader).await?;
        }
    }

    async fn complete(&self, id: &str, etags: &[(u32, String)]) -> Result<String, StorageError> {
        let body: String = xml::complete_multipart(etags);
        let headers: Vec<(String, String)> = vec![
            ("Content-Type".to_owned(), "application/xml".to_owned()),
            ("Content-MD5".to_owned(), md5sum_hash(body.as_bytes())),
        ];
        let answer: String = self
            .text(
                "POST",
                vec![("uploadId".to_owned(), id.to_owned())],
                headers,
                body,
            )
            .await?;
        Ok(xml::parse(&answer)?
            .findtext("ETag")
            .unwrap_or_default()
            .replace('"', ""))
    }

    /// Upload `reader` (`length` bytes, or until its end when `None`) and
    /// return the `ETag` without quotes: one `PUT` when it fits a part, a
    /// multipart upload otherwise, aborted if a part fails.
    pub(crate) async fn run<R: AsyncRead + Unpin>(
        &self,
        reader: &mut R,
        length: Option<u64>,
        part_size: u64,
    ) -> Result<String, StorageError> {
        let (size, count): (u64, Option<u64>) = get_part_info(length, part_size)?;
        let mut parts: Parts = Parts {
            size,
            count,
            length: length.unwrap_or_default(),
            uploaded: 0,
            number: 0,
            carry: Vec::new(),
        };
        let (data, stop): (Vec<u8>, bool) = parts.next(reader).await?;
        if stop && parts.number == 1 {
            return self.put(data, self.headers.clone(), Vec::new()).await;
        }
        let answer: String = self
            .text(
                "POST",
                vec![("uploads".to_owned(), String::new())],
                self.headers.clone(),
                String::new(),
            )
            .await?;
        let id: String = xml::parse(&answer)?
            .findtext("UploadId")
            .ok_or_else(|| StorageError::Io(std::io::Error::other("missing UploadId")))?;
        let outcome: Result<String, StorageError> =
            match self.upload_parts(&id, reader, &mut parts, data, stop).await {
                Ok(etags) => self.complete(&id, &etags).await,
                Err(error) => Err(error),
            };
        if outcome.is_err() {
            let _ = self
                .text(
                    "DELETE",
                    vec![("uploadId".to_owned(), id)],
                    Vec::new(),
                    String::new(),
                )
                .await;
        }
        outcome
    }
}

/// The part cursor of one upload: `minio`'s loop state in `put_object`.
struct Parts {
    size: u64,
    count: Option<u64>,
    length: u64,
    uploaded: u64,
    number: u64,
    carry: Vec<u8>,
}

impl Parts {
    /// Read the next part and whether it is the last.
    async fn next<R: AsyncRead + Unpin>(
        &mut self,
        reader: &mut R,
    ) -> Result<(Vec<u8>, bool), StorageError> {
        self.number += 1;
        let mut stop: bool = false;
        let data: Vec<u8> = if let Some(total) = self.count {
            if self.number == total {
                self.size = self.length - self.uploaded;
                stop = true;
            }
            let data: Vec<u8> = read_part(reader, self.size, Vec::new()).await?;
            if data.len() as u64 != self.size {
                return Err(StorageError::Io(std::io::Error::other(format!(
                    "stream having not enough data;expected: {}, got: {} bytes",
                    self.size,
                    data.len()
                ))));
            }
            data
        } else {
            let mut data: Vec<u8> =
                read_part(reader, self.size + 1, std::mem::take(&mut self.carry)).await?;
            if data.len() as u64 <= self.size {
                self.count = Some(self.number);
                stop = true;
            } else {
                self.carry = data.split_off(data.len() - 1);
            }
            data
        };
        self.uploaded += data.len() as u64;
        Ok((data, stop))
    }
}
