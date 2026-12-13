# S3 and MinIO storage

The `s3` feature talks to any S3-compatible store (MinIO, AWS S3, Aliyun
OSS…) behind the same interface as [local storage](storage.md):
`put_object`, `stat_object`, `stream_object`, `list_objects`,
`download_response`, plus what only a remote bucket has: SigV4 presigned
links, `POST` policies, an nginx hand-off (`X-Accel-Redirect`) and
per-bucket credentials. It is the port of `tempest_fastapi_sdk`'s
`AsyncMinIOClient` and `BucketRoutedMinIOClient`.

```toml
[dependencies]
tempest-rust-sdk = { version = "0.0.0", features = ["s3"] }
```

The name is the Python extra's (`pip install "tempest-fastapi-sdk[minio]"`).
The feature turns `storage` on too: the option types and the download are
shared.

!!! tip "One link, two SDKs"
    With the same clock, the Rust presigned URL is the Python one **byte for
    byte**: same parameter order, same signature. The contract test signs 10
    client configurations (MinIO, public endpoint, AWS virtual-host and
    dual-stack, Aliyun, STS token, anonymous, nginx, routed buckets) in both
    SDKs and compares the strings.

## The client

`AsyncS3Client::new` takes the endpoint (`host:port`, no scheme), the
access key and the secret:

```rust
use tempest_rust_sdk::storage::{AsyncS3Client, S3Options};

let storage: AsyncS3Client = AsyncS3Client::new(
    "minio:9000",
    "my-key",
    "my-secret",
    S3Options::default(),
)
.unwrap();

assert_eq!(storage.default_bucket(), "uploads");
assert_eq!(storage.region(), "us-east-1");
assert!(!storage.secure());
```

`S3Options` holds the rest, with Python's defaults:

| Field | Default | What for |
| --- | --- | --- |
| `default_bucket` | `"uploads"` | the bucket of callers passing `None` |
| `secure` | `false` | `https` to the store |
| `region` | `"us-east-1"` | the signing region |
| `session_token` | `None` | temporary credential (STS) |
| `public_endpoint` | `None` | host of the links the browser opens |
| `public_secure` | `None` (= `secure`) | scheme of those links |
| `accel_redirect` | `false` | `serve_object` hands off to nginx |
| `accel_prefix` | `"/_bucket/"` | nginx's `location internal` |
| `enabled` | `true` | `false` answers `503` to every operation |
| `bucket_credentials` | empty | a bucket's own credential (see below) |

With the `settings` feature, `AsyncS3Client::from_kwargs(settings.storage_kwargs())`
builds the client from the `STORAGE_*` variables, like Python's
`AsyncMinIOClient(**settings.storage_kwargs())`.

## Write, read and list

```rust
use tempest_rust_sdk::storage::{
    AsyncS3Client, S3Options, ObjectStat, PutObjectOptions, StreamOptions,
};

# async fn run() -> Result<(), Box<dyn std::error::Error>> {
let storage: AsyncS3Client =
    AsyncS3Client::new("minio:9000", "key", "secret", S3Options::default())?;
storage.ensure_bucket(None).await?;

let etag: String = storage
    .put_object(
        "invoices/1.pdf",
        b"%PDF-1.7".to_vec(),
        PutObjectOptions {
            content_type: "application/pdf".to_owned(),
            ..PutObjectOptions::default()
        },
    )
    .await?;

let stat: ObjectStat = storage.stat_object("invoices/1.pdf", None).await?;
assert_eq!(stat.etag.as_deref(), Some(etag.as_str()));

let bytes: Vec<u8> = storage.get_object_bytes("invoices/1.pdf", None).await?;
let keys = storage.list_objects("invoices/", None, true).await?;

let mut stream = storage
    .stream_object("invoices/1.pdf", StreamOptions { offset: 4, ..StreamOptions::default() })
    .await?;
while let Some(chunk) = stream.next_chunk().await {
    let _part = chunk?;
}
# let _ = (bytes, keys);
# Ok(())
# }
```

Above `part_size` (10 MiB by default, 5 MiB at least) the upload goes
multipart, split as `minio-py` splits it: the final `ETag` (`<md5>-N`) is
the one Python would get. `put_object_stream` takes an `AsyncRead` of
unknown length; `fput_object`/`fget_object` go to and from disk.

There are also `copy_object` (across buckets, even across credentials),
`remove_object`, `remove_objects` (batches of 1000, returns the per-key
errors), `remove_bucket` and `list_buckets`. The batch calls
`put_objects`, `get_objects_bytes` and `presigned_get_urls` cap
concurrency at `max_concurrency` (16).

## Presigned links

The browser downloads from and uploads to the bucket directly, without going
through the service:

```rust
use chrono::TimeDelta;
use tempest_rust_sdk::storage::{
    AsyncS3Client, S3Options, PresignedGetOptions, PresignedPost, PresignedPostOptions,
    PresignedPutOptions,
};

let storage: AsyncS3Client = AsyncS3Client::new(
    "minio:9000",
    "key",
    "secret",
    S3Options {
        public_endpoint: Some("files.example.com".to_owned()),
        public_secure: Some(true),
        ..S3Options::default()
    },
)
.unwrap();

let download: String = storage
    .presigned_get_url(
        "invoices/1.pdf",
        PresignedGetOptions {
            filename: Some("invoice.pdf".to_owned()),
            expires: TimeDelta::minutes(10),
            ..PresignedGetOptions::default()
        },
    )
    .unwrap();
assert!(download.starts_with("https://files.example.com/uploads/invoices/1.pdf?"));
assert!(download.contains("response-content-disposition="));

let upload: String = storage
    .presigned_put_url("avatar.png", &PresignedPutOptions::default())
    .unwrap();
assert!(upload.contains("X-Amz-Signature="));

let form: PresignedPost = storage
    .presigned_post_policy(
        "avatar.png",
        2 * 1024 * 1024,
        PresignedPostOptions {
            content_type: Some("image/png".to_owned()),
            ..PresignedPostOptions::default()
        },
    )
    .unwrap();
assert_eq!(form.url, "https://files.example.com/uploads");
assert!(form.fields.contains_key("policy"));
```

- `filename`, `media_type` and `as_attachment` become the `response-*`
  parameters the store answers as `Content-Disposition` and `Content-Type`
  (`download_overrides` shows which).
- `expires` ranges from 1 second to 7 days; anything else is
  `StorageError::Invalid`.
- The `POST` policy caps the size in the store itself
  (`content-length-range`): it is how to accept browser uploads with a
  ceiling. The presigned `PUT` signs nothing about the body.
- `public_endpoint` only changes the host of the links: the service's own
  calls go to `endpoint`.

## Downloads through the service or through nginx

`download_response` serves an object from your route, with `ETag`, `Range`,
`304` and `416`, like the local storage one:

```rust
use axum::extract::{Path, State};
use axum::http::HeaderMap;
use axum::response::Response;
use tempest_rust_sdk::AppError;
use tempest_rust_sdk::storage::{AsyncS3Client, DownloadOptions};

async fn download_invoice(
    State(storage): State<AsyncS3Client>,
    Path(id): Path<u64>,
    headers: HeaderMap,
) -> Result<Response, AppError> {
    let response: Response = storage
        .serve_object(
            &format!("invoices/{id}.pdf"),
            DownloadOptions {
                request: Some(headers),
                filename: Some(format!("invoice-{id}.pdf")),
                ..DownloadOptions::default()
            },
        )
        .await?;
    Ok(response)
}
```

`serve_object` follows the client's `accel_redirect`: off, it is
`download_response`; on, it answers an empty `200` with
`X-Accel-Redirect: /_bucket/uploads/invoices/1.pdf?X-Amz-...`, a URL signed
for the **internal** endpoint, and nginx fetches the bytes:

```nginx
location /_bucket/ {
    internal;
    proxy_pass http://minio:9000/;
}
```

The service never reads the file: it only checked access.

## Per-bucket credentials

A bucket with another owner (another account, another key) goes into
`bucket_credentials`. Everything else stays on the main credential:

```rust
use indexmap::IndexMap;
use tempest_rust_sdk::storage::{AsyncS3Client, S3Options, S3Credential};

let storage: AsyncS3Client = AsyncS3Client::new(
    "minio:9000",
    "main-key",
    "main-secret",
    S3Options {
        bucket_credentials: IndexMap::from([(
            "reports".to_owned(),
            S3Credential::new("reports-key", "reports-secret"),
        )]),
        ..S3Options::default()
    },
)
.unwrap();

assert_eq!(storage.routed_buckets(), vec!["reports".to_owned()]);
```

It is Python's `BucketRoutedMinIOClient` (`BucketRoutedS3Client` is an
alias of the same type). `copy_object` across buckets of different
credentials downloads to a temporary file and uploads again, since neither
key reads and writes both sides.

## Errors

A store error arrives translated, as in Python 1.0:
`StorageError::ObjectNotFound` (`404 STORAGE_OBJECT_NOT_FOUND`) for
`NoSuchKey`, `NoSuchObject` and `NoSuchVersion`;
`StorageError::Unavailable` (`503 STORAGE_UNAVAILABLE`) for a network
failure, the "try later" codes (`SlowDown`, `ServiceUnavailable`...) and a
non-S3 `500`/`502`/`503`/`504`; `StorageError::Refused` (`502
STORAGE_ERROR`) for the rest, `NoSuchBucket` and a refused credential
included. The variant keeps the `s3_code` and the cause (`S3Cause`, with
the whole `S3Error`); the HTTP envelope carries no bucket, key or S3
message. A call refused before
the network (invalid bucket name, `expires` out of range) is
`StorageError::Invalid`; a disabled client, `StorageError::Disabled`.

The transport retries like `minio-py`'s `urllib3`: up to 5 times, on
connection errors and on `500`/`502`/`503`/`504` of any method but `POST`,
waiting 0, 0.4, 0.8, 1.6 and 3.2 s.

## Different from Python

| Where | Python | Rust |
| --- | --- | --- |
| Region without `region` | `GET ?location` per bucket. | `us-east-1` directly (what MinIO answers). |
| Retries exhausted | Honours `Retry-After`; when spent, `StorageUnavailableException`. | Backoff only; when spent, the last answer, translated. |
| Copy over 5 GiB on one credential | `compose_object` (multipart copy). | `StorageError::Invalid`. |
| Remove one version | `remove_object(..., version_id=)`. | `remove_object_version`. |
| Upload an open file | `put_object(data=<file>, length=-1)`. | `put_object_stream` with an `AsyncRead`. |
| Multipart parts | 3 threads. | Sequential; the `ETag` is the same. |
| `BucketRoutedS3Client` | Subclass. | Alias; routes live in `S3Options::bucket_credentials`. |
| `presigned_get_urls` | `async`. | Synchronous: signing does no I/O. |
| Download `304`/`416` | No `Content-Length`. | `content-length: 0` (axum adds it). |
| Resumable upload (tus) | `S3TusStore`, `make_tus_router`. | The same: [resumable upload](storage-tus.md). |

## Recap

- `AsyncS3Client::new(endpoint, key, secret, S3Options)`; feature
  `s3`.
- `put_object` (with multipart), `stat_object`, `stream_object`,
  `list_objects`, `copy_object`, `remove_object(s)` talk to the store.
- `presigned_get_url`, `presigned_put_url` and `presigned_post_policy` sign
  with SigV4, byte for byte Python's.
- `serve_object` serves through the app or hands off to nginx with
  `X-Accel-Redirect`.
- `bucket_credentials` gives a bucket its own credential.
