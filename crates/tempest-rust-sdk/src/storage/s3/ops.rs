//! The bucket and object calls of the S3 client.

use std::path::{Path, PathBuf};

use axum::body::Bytes;
use indexmap::IndexMap;
use tokio::io::AsyncRead;

use super::multipart::{MAX_PART_SIZE, Upload, object_headers};
use super::transport::{Route, S3Request};
use super::url::{check_bucket_name, check_object_name, queryencode};
use super::{AsyncS3Client, xml};
use crate::api::http_cache::parse_http_date;
use crate::core::BoxFuture;
use crate::python::quote;
use crate::schemas::link_headers::unquote_plus;
use crate::storage::download::{
    DownloadOptions, DownloadableStore, ObjectStat, StreamOptions, object_download_response,
};
use crate::storage::error::StorageError;
use crate::storage::local::{ObjectDeleteError, PutObjectOptions};
use crate::storage::stream::ObjectStream;

/// Keys per `DeleteObjects` request.
const DELETE_BATCH: usize = 1000;

/// Options of [`AsyncS3Client::copy_object`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CopyObjectOptions {
    /// Source bucket; `None` for the default.
    pub source_bucket: Option<String>,
    /// Destination bucket; `None` for the default.
    pub dest_bucket: Option<String>,
}

fn io_error(error: impl std::fmt::Display) -> StorageError {
    StorageError::transport(error)
}

async fn body_text(response: reqwest::Response) -> Result<String, StorageError> {
    response.text().await.map_err(io_error)
}

fn header(response: &reqwest::Response, name: &str) -> Option<String> {
    response
        .headers()
        .get(name)
        .and_then(|value| value.to_str().ok())
        .map(ToOwned::to_owned)
}

impl AsyncS3Client {
    pub(crate) async fn send(
        &self,
        route: &Route,
        request: S3Request<'_>,
    ) -> Result<reqwest::Response, StorageError> {
        route
            .execute(&self.inner.http, &self.inner.clock, request)
            .await
    }

    fn s3_check(route: &Route) -> bool {
        route.base.is_aws_host()
    }

    /// Whether `bucket` exists and is reachable with its credential.
    ///
    /// # Errors
    ///
    /// the translated S3 failure of an answer other than `NoSuchBucket`,
    /// [`StorageError::Invalid`] for an invalid name,
    /// [`StorageError::Disabled`].
    pub async fn bucket_exists(&self, bucket: Option<&str>) -> Result<bool, StorageError> {
        let target: &str = self.bucket(bucket);
        let route: &Route = self.server(target)?;
        check_bucket_name(target, false, Self::s3_check(route))?;
        match self
            .send(
                route,
                S3Request {
                    method: "HEAD",
                    bucket: Some(target),
                    ..S3Request::default()
                },
            )
            .await
        {
            Ok(_) => Ok(true),
            Err(error) if error.s3_code() == Some("NoSuchBucket") => Ok(false),
            Err(error) => Err(error),
        }
    }

    /// Create `bucket` unless it exists: `true` when it was created.
    ///
    /// # Errors
    ///
    /// As [`bucket_exists`](Self::bucket_exists); the strict name check of
    /// `make_bucket`.
    pub async fn ensure_bucket(&self, bucket: Option<&str>) -> Result<bool, StorageError> {
        if self.bucket_exists(bucket).await? {
            return Ok(false);
        }
        let target: &str = self.bucket(bucket);
        let route: &Route = self.server(target)?;
        check_bucket_name(target, true, Self::s3_check(route))?;
        let location: &str = route.base.region();
        let body: String = if location == "us-east-1" {
            String::new()
        } else {
            format!(
                "<CreateBucketConfiguration xmlns=\"http://s3.amazonaws.com/doc/2006-03-01/\"><LocationConstraint>{}</LocationConstraint></CreateBucketConfiguration>",
                quick_xml::escape::escape(location)
            )
        };
        self.send(
            route,
            S3Request {
                method: "PUT",
                bucket: Some(target),
                body: Bytes::from(body),
                region: Some(location),
                ..S3Request::default()
            },
        )
        .await?;
        Ok(true)
    }

    /// Every bucket the primary credential reaches, in the store's order.
    ///
    /// # Errors
    ///
    /// a translated S3 failure ([`StorageError::Refused`], [`StorageError::Unavailable`]), [`StorageError::Io`],
    /// [`StorageError::Disabled`].
    pub async fn list_buckets(&self) -> Result<Vec<String>, StorageError> {
        let route: &Route = self.primary_server()?;
        let response: reqwest::Response = self
            .send(
                route,
                S3Request {
                    method: "GET",
                    ..S3Request::default()
                },
            )
            .await?;
        let root: xml::Element = xml::parse(&body_text(response).await?)?;
        Ok(root
            .find("Buckets")
            .map(|buckets| {
                buckets
                    .findall("Bucket")
                    .filter_map(|bucket| bucket.findtext("Name"))
                    .collect()
            })
            .unwrap_or_default())
    }

    /// Delete an empty bucket.
    ///
    /// # Errors
    ///
    /// a translated S3 failure ([`StorageError::Refused`], [`StorageError::Unavailable`]) when it is missing or not empty,
    /// [`StorageError::Disabled`].
    pub async fn remove_bucket(&self, bucket: Option<&str>) -> Result<(), StorageError> {
        let target: &str = self.bucket(bucket);
        let route: &Route = self.server(target)?;
        check_bucket_name(target, false, Self::s3_check(route))?;
        self.send(
            route,
            S3Request {
                method: "DELETE",
                bucket: Some(target),
                ..S3Request::default()
            },
        )
        .await?;
        Ok(())
    }

    /// Upload `data` and return its `ETag` (quotes stripped). Larger than
    /// `part_size`, it goes up in parts and the `ETag` is the multipart
    /// one (`<md5 of the part md5s>-<parts>`).
    ///
    /// # Errors
    ///
    /// [`StorageError::Invalid`] for an invalid name, part size or
    /// metadata value, a translated S3 failure ([`StorageError::Refused`], [`StorageError::Unavailable`]), [`StorageError::Io`],
    /// [`StorageError::Disabled`].
    pub async fn put_object(
        &self,
        key: &str,
        data: impl Into<Bytes>,
        options: PutObjectOptions,
    ) -> Result<String, StorageError> {
        let data: Bytes = data.into();
        let length: u64 = data.len() as u64;
        self.put_object_stream(key, &mut &data[..], Some(length), options)
            .await
    }

    /// Upload what `reader` yields: `length` bytes, or until its end when
    /// `None` (then always in `part_size` parts). Python's `put_object`
    /// with a file-like `data` (`length=-1` for unknown).
    ///
    /// # Errors
    ///
    /// As [`put_object`](Self::put_object); [`StorageError::Io`] when the
    /// reader ends before `length`.
    pub async fn put_object_stream<R>(
        &self,
        key: &str,
        reader: &mut R,
        length: Option<u64>,
        options: PutObjectOptions,
    ) -> Result<String, StorageError>
    where
        R: AsyncRead + Unpin + Send,
    {
        let target: &str = self.bucket(options.bucket.as_deref());
        let route: &Route = self.server(target)?;
        check_bucket_name(target, false, Self::s3_check(route))?;
        check_object_name(key)?;
        let upload: Upload<'_> = Upload {
            route,
            http: &self.inner.http,
            clock: &self.inner.clock,
            bucket: target,
            key,
            headers: object_headers(&options.metadata, &options.content_type)?,
        };
        upload.run(reader, length, options.part_size).await
    }

    /// Upload a file from disk.
    ///
    /// # Errors
    ///
    /// [`StorageError::Io`] when the file cannot be read, and as
    /// [`put_object`](Self::put_object).
    pub async fn fput_object(
        &self,
        key: &str,
        file_path: impl AsRef<Path>,
        options: PutObjectOptions,
    ) -> Result<String, StorageError> {
        let mut file: tokio::fs::File = tokio::fs::File::open(file_path.as_ref()).await?;
        let length: u64 = file.metadata().await?.len();
        let options: PutObjectOptions = PutObjectOptions {
            part_size: 0,
            ..options
        };
        self.put_object_stream(key, &mut file, Some(length), options)
            .await
    }

    async fn get(
        &self,
        key: &str,
        bucket: Option<&str>,
        range: Option<String>,
    ) -> Result<reqwest::Response, StorageError> {
        let target: &str = self.bucket(bucket);
        let route: &Route = self.server(target)?;
        check_bucket_name(target, false, Self::s3_check(route))?;
        check_object_name(key)?;
        self.send(
            route,
            S3Request {
                method: "GET",
                bucket: Some(target),
                object: Some(key),
                headers: range
                    .map(|range| vec![("Range".to_owned(), range)])
                    .unwrap_or_default(),
                ..S3Request::default()
            },
        )
        .await
    }

    /// Download a whole object into memory.
    ///
    /// # Errors
    ///
    /// [`StorageError::ObjectNotFound`], [`StorageError::Io`],
    /// [`StorageError::Disabled`].
    pub async fn get_object_bytes(
        &self,
        key: &str,
        bucket: Option<&str>,
    ) -> Result<Vec<u8>, StorageError> {
        let response: reqwest::Response = self.get(key, bucket, None).await?;
        Ok(response.bytes().await.map_err(io_error)?.to_vec())
    }

    /// Download an object to `file_path`, creating its parent directories.
    /// The bytes land in `<file_path>.<etag>.part.minio` and are renamed
    /// over `file_path` at the end.
    ///
    /// # Errors
    ///
    /// [`StorageError::Invalid`] when `file_path` is a directory, and as
    /// [`get_object_bytes`](Self::get_object_bytes).
    pub async fn fget_object(
        &self,
        key: &str,
        file_path: impl AsRef<Path>,
        bucket: Option<&str>,
    ) -> Result<PathBuf, StorageError> {
        let path: PathBuf = file_path.as_ref().to_path_buf();
        if let Some(parent) = path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
        {
            tokio::fs::create_dir_all(parent).await?;
        }
        if path.is_dir() {
            return Err(StorageError::Invalid(format!(
                "file {} is a directory",
                path.display()
            )));
        }
        let stat: ObjectStat = self.stat_object(key, bucket).await?;
        let temporary: PathBuf = PathBuf::from(format!(
            "{}.{}.part.minio",
            path.display(),
            queryencode(stat.etag.as_deref().unwrap_or_default())
        ));
        let mut response: reqwest::Response = self.get(key, bucket, None).await?;
        let mut out: tokio::fs::File = tokio::fs::File::create(&temporary).await?;
        while let Some(chunk) = response.chunk().await.map_err(io_error)? {
            tokio::io::AsyncWriteExt::write_all(&mut out, &chunk).await?;
        }
        tokio::io::AsyncWriteExt::flush(&mut out).await?;
        drop(out);
        if path.exists() {
            tokio::fs::remove_file(&path).await?;
        }
        tokio::fs::rename(&temporary, &path).await?;
        Ok(path)
    }

    /// Open an object, or one byte range of it, as a stream of
    /// `chunk_size` chunks. Only the range crosses the network (a `Range`
    /// header on the `GET`).
    ///
    /// # Errors
    ///
    /// [`StorageError::Invalid`] when `length` or `chunk_size` is zero,
    /// and as [`get_object_bytes`](Self::get_object_bytes); a failure
    /// mid-stream ends the stream with [`StorageError::Io`].
    pub async fn stream_object(
        &self,
        key: &str,
        options: StreamOptions,
    ) -> Result<ObjectStream, StorageError> {
        if options.length == Some(0) {
            return Err(StorageError::Invalid(
                "length must be at least 1; pass None to read to the end".to_owned(),
            ));
        }
        if options.chunk_size < 1 {
            return Err(StorageError::Invalid(
                "chunk_size must be at least 1".to_owned(),
            ));
        }
        let range: Option<String> = match (options.offset, options.length) {
            (0, None) => None,
            (offset, None) => Some(format!("bytes={offset}-")),
            (offset, Some(length)) => Some(format!("bytes={offset}-{}", offset + length - 1)),
        };
        let mut response: reqwest::Response =
            self.get(key, options.bucket.as_deref(), range).await?;
        let (sender, stream) = ObjectStream::channel();
        let chunk_size: usize = options.chunk_size;
        tokio::spawn(async move {
            let mut pending: Vec<u8> = Vec::new();
            loop {
                match response.chunk().await {
                    Ok(Some(chunk)) => {
                        pending.extend_from_slice(&chunk);
                        while pending.len() >= chunk_size {
                            let rest: Vec<u8> = pending.split_off(chunk_size);
                            let full: Vec<u8> = std::mem::replace(&mut pending, rest);
                            if sender.send(Ok(Bytes::from(full))).await.is_err() {
                                return;
                            }
                        }
                    }
                    Ok(None) => {
                        if !pending.is_empty() {
                            let _ = sender.send(Ok(Bytes::from(pending))).await;
                        }
                        return;
                    }
                    Err(error) => {
                        let _ = sender.send(Err(io_error(error))).await;
                        return;
                    }
                }
            }
        });
        Ok(stream)
    }

    /// Stream an object as a download response, `Range` and validators
    /// included: [`object_download_response`] on this store.
    ///
    /// # Errors
    ///
    /// As [`object_download_response`].
    pub async fn download_response(
        &self,
        key: &str,
        options: DownloadOptions,
    ) -> Result<axum::response::Response, StorageError> {
        object_download_response(self, key, options).await
    }

    /// Describe an object without reading it (a `HEAD`). `metadata` holds
    /// the user metadata, named without the `x-amz-meta-` prefix.
    ///
    /// # Errors
    ///
    /// [`StorageError::ObjectNotFound`], [`StorageError::Invalid`],
    /// [`StorageError::Disabled`].
    pub async fn stat_object(
        &self,
        key: &str,
        bucket: Option<&str>,
    ) -> Result<ObjectStat, StorageError> {
        let target: &str = self.bucket(bucket);
        let route: &Route = self.server(target)?;
        check_bucket_name(target, false, Self::s3_check(route))?;
        check_object_name(key)?;
        let response: reqwest::Response = self
            .send(
                route,
                S3Request {
                    method: "HEAD",
                    bucket: Some(target),
                    object: Some(key),
                    ..S3Request::default()
                },
            )
            .await?;
        let mut metadata: IndexMap<String, String> = IndexMap::new();
        for (name, value) in response.headers() {
            if let Some(user) = name.as_str().strip_prefix("x-amz-meta-") {
                let value: String = String::from_utf8_lossy(value.as_bytes()).into_owned();
                metadata
                    .entry(user.to_owned())
                    .and_modify(|joined| {
                        joined.push_str(", ");
                        joined.push_str(&value);
                    })
                    .or_insert(value);
            }
        }
        Ok(ObjectStat {
            bucket: target.to_owned(),
            key: key.to_owned(),
            size: header(&response, "content-length")
                .and_then(|size| size.parse().ok())
                .unwrap_or_default(),
            etag: header(&response, "etag")
                .map(|etag| etag.replace('"', ""))
                .filter(|etag| !etag.is_empty()),
            content_type: header(&response, "content-type"),
            last_modified: header(&response, "last-modified")
                .as_deref()
                .and_then(parse_http_date),
            metadata,
        })
    }

    /// List the keys under `prefix`: every key when `recursive`, else one
    /// level, each "subdirectory" as a key ending in `/` after the
    /// objects of its page. Empty when nothing matches.
    ///
    /// # Errors
    ///
    /// [`StorageError::Refused`] (`NoSuchBucket`), [`StorageError::Invalid`],
    /// [`StorageError::Disabled`].
    pub async fn list_objects(
        &self,
        prefix: &str,
        bucket: Option<&str>,
        recursive: bool,
    ) -> Result<Vec<String>, StorageError> {
        let target: &str = self.bucket(bucket);
        let route: &Route = self.server(target)?;
        check_bucket_name(target, false, Self::s3_check(route))?;
        let mut keys: Vec<String> = Vec::new();
        let mut token: Option<String> = None;
        loop {
            let mut query: Vec<(String, String)> = vec![("list-type".to_owned(), "2".to_owned())];
            if let Some(token) = &token {
                query.push(("continuation-token".to_owned(), token.clone()));
            }
            query.extend([
                (
                    "delimiter".to_owned(),
                    if recursive { "" } else { "/" }.to_owned(),
                ),
                ("encoding-type".to_owned(), "url".to_owned()),
                ("max-keys".to_owned(), "1000".to_owned()),
                ("prefix".to_owned(), prefix.to_owned()),
            ]);
            if let Some(token) = &token {
                query.push(("start-after".to_owned(), token.clone()));
            }
            let response: reqwest::Response = self
                .send(
                    route,
                    S3Request {
                        method: "GET",
                        bucket: Some(target),
                        query,
                        ..S3Request::default()
                    },
                )
                .await?;
            let root: xml::Element = xml::parse(&body_text(response).await?)?;
            let url_encoded: bool = root.findtext("EncodingType").as_deref() == Some("url");
            let decode = |text: String| {
                if url_encoded {
                    unquote_plus(&text)
                } else {
                    text
                }
            };
            for contents in root.findall("Contents") {
                keys.push(contents.findtext("Key").map(decode).unwrap_or_default());
            }
            for prefixes in root.findall("CommonPrefixes") {
                keys.push(prefixes.findtext("Prefix").map(decode).unwrap_or_default());
            }
            let truncated: bool = root
                .findtext("IsTruncated")
                .is_some_and(|value| value.eq_ignore_ascii_case("true"));
            token = root
                .findtext("NextKeyMarker")
                .map(decode)
                .or_else(|| root.findtext("NextContinuationToken"))
                .or_else(|| root.findtext("NextMarker"));
            if !truncated {
                return Ok(keys);
            }
        }
    }

    async fn delete_object(
        &self,
        key: &str,
        bucket: Option<&str>,
        version_id: Option<&str>,
    ) -> Result<(), StorageError> {
        let target: &str = self.bucket(bucket);
        let route: &Route = self.server(target)?;
        check_bucket_name(target, false, Self::s3_check(route))?;
        check_object_name(key)?;
        self.send(
            route,
            S3Request {
                method: "DELETE",
                bucket: Some(target),
                object: Some(key),
                query: version_id
                    .map(|version| vec![("versionId".to_owned(), version.to_owned())])
                    .unwrap_or_default(),
                ..S3Request::default()
            },
        )
        .await?;
        Ok(())
    }

    /// Delete one object; a missing key is not an error on S3.
    ///
    /// # Errors
    ///
    /// a translated S3 failure ([`StorageError::Refused`], [`StorageError::Unavailable`]), [`StorageError::Invalid`],
    /// [`StorageError::Disabled`].
    pub async fn remove_object(&self, key: &str, bucket: Option<&str>) -> Result<(), StorageError> {
        self.delete_object(key, bucket, None).await
    }

    /// Delete one version of an object in a versioned bucket: Python's
    /// `remove_object(key, version_id=...)`.
    ///
    /// # Errors
    ///
    /// As [`remove_object`](Self::remove_object).
    pub async fn remove_object_version(
        &self,
        key: &str,
        version_id: &str,
        bucket: Option<&str>,
    ) -> Result<(), StorageError> {
        self.delete_object(key, bucket, Some(version_id)).await
    }

    /// Delete many objects with `DeleteObjects`, 1000 keys per request
    /// (duplicates collapse), and return the keys the store refused.
    /// Missing keys count as deleted.
    ///
    /// # Errors
    ///
    /// a translated S3 failure ([`StorageError::Refused`], [`StorageError::Unavailable`]) when a whole batch fails,
    /// [`StorageError::Disabled`].
    pub async fn remove_objects<I, K>(
        &self,
        keys: I,
        bucket: Option<&str>,
    ) -> Result<Vec<ObjectDeleteError>, StorageError>
    where
        I: IntoIterator<Item = K>,
        K: Into<String>,
    {
        let target: &str = self.bucket(bucket);
        let mut unique: Vec<String> = Vec::new();
        for key in keys {
            let key: String = key.into();
            if !unique.contains(&key) {
                unique.push(key);
            }
        }
        if unique.is_empty() {
            return Ok(Vec::new());
        }
        let route: &Route = self.server(target)?;
        check_bucket_name(target, false, Self::s3_check(route))?;
        let mut failures: Vec<ObjectDeleteError> = Vec::new();
        for batch in unique.chunks(DELETE_BATCH) {
            let body: String = xml::delete_request(batch);
            let response: reqwest::Response = self
                .send(
                    route,
                    S3Request {
                        method: "POST",
                        bucket: Some(target),
                        query: vec![("delete".to_owned(), String::new())],
                        headers: vec![(
                            "Content-MD5".to_owned(),
                            super::transport::md5sum_hash(body.as_bytes()),
                        )],
                        body: Bytes::from(body),
                        ..S3Request::default()
                    },
                )
                .await?;
            let root: xml::Element = xml::parse(&body_text(response).await?)?;
            let errors: Vec<&xml::Element> = if root.name.ends_with("Error") {
                vec![&root]
            } else {
                root.findall("Error").collect()
            };
            for error in errors {
                let code: String = error.findtext("Code").unwrap_or_default();
                if code == "NoSuchVersion" {
                    continue;
                }
                failures.push(ObjectDeleteError {
                    key: error.findtext("Key").unwrap_or_default(),
                    code,
                    message: error.findtext("Message").unwrap_or_default(),
                });
            }
        }
        Ok(failures)
    }

    /// Copy an object and return the copy's `ETag`. Both buckets on one
    /// credential: the store's server-side copy. On two credentials (a
    /// routed client), the object is downloaded with the source key into a
    /// temporary file and uploaded with the destination key, carrying its
    /// `Content-Type` and user metadata.
    ///
    /// # Errors
    ///
    /// a translated S3 failure ([`StorageError::Refused`], [`StorageError::Unavailable`]) when the source is missing or a side refuses,
    /// [`StorageError::Invalid`] for a source over 5 GiB on one credential
    /// (the multipart copy is not ported), [`StorageError::Disabled`].
    pub async fn copy_object(
        &self,
        source_key: &str,
        dest_key: &str,
        options: CopyObjectOptions,
    ) -> Result<String, StorageError> {
        let source: &str = self.bucket(options.source_bucket.as_deref());
        let dest: &str = self.bucket(options.dest_bucket.as_deref());
        let (source_route, _) = self.credentialed_for(source)?;
        let (dest_route, credentialed) = self.credentialed_for(dest)?;
        if source_route != dest_route {
            return self.copy_across(source_key, dest_key, source, dest).await;
        }
        let route: &Route = &credentialed.server;
        check_bucket_name(dest, false, Self::s3_check(route))?;
        check_object_name(dest_key)?;
        let stat: ObjectStat = self.stat_object(source_key, Some(source)).await?;
        if stat.size > MAX_PART_SIZE {
            return Err(StorageError::Invalid(
                "copying an object larger than 5 GiB is not supported".to_owned(),
            ));
        }
        let response: reqwest::Response = self
            .send(
                route,
                S3Request {
                    method: "PUT",
                    bucket: Some(dest),
                    object: Some(dest_key),
                    headers: vec![(
                        "x-amz-copy-source".to_owned(),
                        quote(&format!("/{source}/{source_key}"), b"/"),
                    )],
                    ..S3Request::default()
                },
            )
            .await?;
        Ok(xml::parse(&body_text(response).await?)?
            .findtext("ETag")
            .unwrap_or_default()
            .replace('"', ""))
    }

    async fn copy_across(
        &self,
        source_key: &str,
        dest_key: &str,
        source: &str,
        dest: &str,
    ) -> Result<String, StorageError> {
        let stat: ObjectStat = self.stat_object(source_key, Some(source)).await?;
        let workdir: PathBuf =
            std::env::temp_dir().join(format!("tempest-copy-{}", uuid::Uuid::new_v4().simple()));
        tokio::fs::create_dir_all(&workdir).await?;
        let path: PathBuf = workdir.join("object");
        let outcome: Result<String, StorageError> = async {
            self.fget_object(source_key, &path, Some(source)).await?;
            self.fput_object(
                dest_key,
                &path,
                PutObjectOptions {
                    bucket: Some(dest.to_owned()),
                    content_type: stat
                        .content_type
                        .clone()
                        .filter(|content_type| !content_type.is_empty())
                        .unwrap_or_else(|| "application/octet-stream".to_owned()),
                    metadata: stat.metadata.clone(),
                    ..PutObjectOptions::default()
                },
            )
            .await
        }
        .await;
        let _ = tokio::fs::remove_dir_all(&workdir).await;
        outcome
    }
}

impl DownloadableStore for AsyncS3Client {
    fn stat_object<'a>(
        &'a self,
        key: &'a str,
        bucket: Option<&'a str>,
    ) -> BoxFuture<'a, Result<ObjectStat, StorageError>> {
        Box::pin(Self::stat_object(self, key, bucket))
    }

    fn stream_object<'a>(
        &'a self,
        key: &'a str,
        options: StreamOptions,
    ) -> BoxFuture<'a, Result<ObjectStream, StorageError>> {
        Box::pin(Self::stream_object(self, key, options))
    }
}
