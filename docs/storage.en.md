# Local storage and encryption at rest

The `storage` feature keeps files on the service's disk behind the same
interface as an S3 bucket: `put_object`, `stat_object`, `stream_object`,
`list_objects`, signed download and upload links, and a router that serves
those links with `ETag`, `Range` and `304`. With keys, every file is encrypted
at rest with AES-256-GCM. It is the port of `tempest_fastapi_sdk`'s
`LocalObjectStorageClient`, `local_crypto` and `make_local_storage_router`.

```toml
[dependencies]
tempest-rust-sdk = { version = "0.0.0", features = ["storage"] }
```

`storage-encryption` (the Python extra's name) is an alias of `storage`:
encryption is already included.

!!! tip "One disk, two SDKs"
    The encrypted file, the `meta.json` next to it and the signed URL are the
    Python ones, byte for byte. A Rust replica reads what the Python one
    wrote, with the same key, and accepts the link it signed. The contract
    test encrypts the same data with the same nonce in both SDKs and compares
    the files.

## The client

`LocalObjectStorageClient::new` takes the base directory, the service's
public URL (where links start) and the secret that signs the links:

```rust
use tempest_rust_sdk::storage::{LocalObjectStorageClient, LocalStorageOptions};

let base_dir = std::env::temp_dir().join("tempest-docs-storage-client-en");
let storage: LocalObjectStorageClient = LocalObjectStorageClient::new(
    &base_dir,
    "https://api.example.com",
    "a-long-secret",
    LocalStorageOptions::default(),
)
.unwrap();

assert_eq!(storage.default_bucket(), "uploads");
assert_eq!(storage.route_prefix(), "/storage");
assert_eq!(storage.max_upload_bytes(), 25 * 1024 * 1024);
```

`LocalStorageOptions` holds the rest, with Python's defaults:

| Field | Default | What for |
| --- | --- | --- |
| `default_bucket` | `"uploads"` | bucket of a call passing `None` (or `""`) |
| `route_prefix` | `"/storage"` | where the router answers, and the links' path |
| `max_upload_bytes` | 25 MiB | cap of every upload |
| `enabled` | `true` | `false` answers `503` to every call, without creating a directory |
| `encryption_keys` | empty | key ring; the first one encrypts (see below) |
| `allow_plaintext_read` | `false` | with keys, still read files not yet encrypted |

On disk each bucket is a directory: `objects/<bucket>/<key>` holds the bytes
and `meta/<bucket>/<key>.meta.json` the type, metadata and `ETag`. Writes go
to `tmp/` and are renamed into place, so a reader never sees half a file.

!!! warning "A key is a path"
    `key` and `bucket` are checked before the disk is touched: no `..`, `.`,
    `\`, leading or trailing slash, empty segment, `NUL` or `.meta.json`
    suffix. The error is `StorageError::Invalid`, with Python's message
    (`invalid object key '../a.txt'`).

## Write, read and list

```rust
use tempest_rust_sdk::storage::{
    LocalObjectStorageClient, LocalStorageOptions, ObjectStat, PutObjectOptions,
    StreamOptions,
};

# tokio::runtime::Builder::new_multi_thread().enable_all().build().unwrap().block_on(async {
let base_dir = std::env::temp_dir().join("tempest-docs-storage-ops-en");
# let _ = std::fs::remove_dir_all(&base_dir);
let storage = LocalObjectStorageClient::new(
    &base_dir,
    "https://api.example.com",
    "a-long-secret",
    LocalStorageOptions::default(),
)
.unwrap();

let etag: String = storage
    .put_object(
        "docs/a.txt",
        b"hello world".to_vec(),
        PutObjectOptions {
            content_type: "text/plain".to_owned(),
            ..PutObjectOptions::default()
        },
    )
    .await
    .unwrap();
assert_eq!(etag, "5eb63bbbe01eeed093cb22bb8f5acdc3");

let stat: ObjectStat = storage.stat_object("docs/a.txt", None).await.unwrap();
assert_eq!(stat.size, 11);
assert_eq!(stat.content_type.as_deref(), Some("text/plain"));

let body: Vec<u8> = storage
    .stream_object(
        "docs/a.txt",
        StreamOptions {
            offset: 6,
            ..StreamOptions::default()
        },
    )
    .await
    .unwrap()
    .read_all()
    .await
    .unwrap();
assert_eq!(body, b"world");

let keys: Vec<String> = storage.list_objects("docs/", None, true).await.unwrap();
assert_eq!(keys, ["docs/a.txt"]);

storage.remove_object("docs/a.txt", None).await.unwrap();
# });
```

- The `ETag` is the MD5 of the bytes **on disk** (of the encrypted file, with
  keys), as in Python.
- `stream_object` returns an `ObjectStream`: chunks arrive from a reader
  thread as you consume them (`next_chunk`), or all at once (`read_all`). It
  is also an `http_body::Body`, ready to become a response.
- `list_objects(prefix, bucket, recursive)` with `recursive: false` returns
  the "directories" with a trailing slash (`"docs/"`), as MinIO does.
- `remove_objects` removes several and returns only the failures
  (`ObjectDeleteError`); a missing key is not a failure.
- A streamed body (a request's, for one) goes through `write_stream`, which
  stops at the cap (`StorageError::TooLarge`, `413`) before anything is
  stored.

## Signed links

The client signs the URL; the router (next section) checks the signature and
serves the file. Following the link needs no token, and the link only holds
for that object, that method and that deadline.

```rust
use chrono::TimeDelta;
use tempest_rust_sdk::storage::{
    LocalObjectStorageClient, LocalStorageOptions, PresignedGetOptions, PresignedPost,
    PresignedPostOptions, PresignedPutOptions,
};

let storage = LocalObjectStorageClient::new(
    std::env::temp_dir().join("tempest-docs-storage-links-en"),
    "https://api.example.com",
    "a-long-secret",
    LocalStorageOptions::default(),
)
.unwrap();

let download: String = storage
    .presigned_get_url(
        "docs/report.pdf",
        PresignedGetOptions {
            filename: Some("Report.pdf".to_owned()),
            expires: TimeDelta::minutes(10),
            ..PresignedGetOptions::default()
        },
    )
    .unwrap();
assert!(download.starts_with("https://api.example.com/storage/uploads/docs/report.pdf?expires="));

let upload: String = storage
    .presigned_put_url("avatars/42.png", &PresignedPutOptions::default())
    .unwrap();
assert!(upload.contains("/storage/uploads/avatars/42.png?expires="));

let form: PresignedPost = storage
    .presigned_post_policy(
        "avatars/42.png",
        1024 * 1024,
        PresignedPostOptions {
            content_type: Some("image/png".to_owned()),
            ..PresignedPostOptions::default()
        },
    )
    .unwrap();
assert_eq!(form.fields["key"], "avatars/42.png");
assert_eq!(form.fields["Content-Type"], "image/png");
```

- `GET` lasts 1 hour by default; `PUT` and `POST`, 15 minutes; the most is 7
  days (`LOCAL_PRESIGN_MAX_EXPIRES`).
- The `GET`'s `filename`, `media_type` and `as_attachment` are signed: whoever
  gets the link cannot turn `attachment` into `inline` or the type into
  `text/html`.
- The `POST` policy pins the size (`max_bytes`, `min_bytes`) and, when given,
  the `Content-Type`. The browser sends a form with the `fields` and the file
  in the `file` field.

## The router

`make_local_storage_router` answers `GET`, `PUT` and `POST` on
`{route_prefix}/{bucket}/{*key}`. Merge it into the app and wrap it with
`register_exception_handlers`, so errors come out in the SDK envelope:

```rust
use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use tempest_rust_sdk::api::{ExceptionHandlerOptions, register_exception_handlers};
use tempest_rust_sdk::storage::{
    LocalObjectStorageClient, LocalStorageOptions, LocalStorageRouterOptions,
    PresignedGetOptions, PutObjectOptions, make_local_storage_router,
};
use tower::ServiceExt;

# tokio::runtime::Builder::new_multi_thread().enable_all().build().unwrap().block_on(async {
let storage = LocalObjectStorageClient::new(
    std::env::temp_dir().join("tempest-docs-storage-router-en"),
    "https://api.example.com",
    "a-long-secret",
    LocalStorageOptions::default(),
)
.unwrap();
storage
    .put_object("a.txt", b"hello world".to_vec(), PutObjectOptions::default())
    .await
    .unwrap();

let app: Router = register_exception_handlers(
    Router::new().merge(make_local_storage_router(&storage, LocalStorageRouterOptions::default())),
    ExceptionHandlerOptions::default(),
);

let link: String = storage.presigned_get_url("a.txt", PresignedGetOptions::default()).unwrap();
let path: &str = link.strip_prefix("https://api.example.com").unwrap();
let request = Request::get(path).header("Range", "bytes=0-4").body(Body::empty()).unwrap();
let response = app.clone().oneshot(request).await.unwrap();
assert_eq!(response.status(), StatusCode::PARTIAL_CONTENT);
assert_eq!(response.headers()["content-range"], "bytes 0-4/11");

let forged = Request::get("/storage/uploads/a.txt?expires=1&signature=x").body(Body::empty()).unwrap();
assert_eq!(app.oneshot(forged).await.unwrap().status(), StatusCode::FORBIDDEN);
# });
```

Downloads follow Python's rules, which follow RFC 9110:

- `ETag` and `Last-Modified` on every response; `If-None-Match` (weak
  comparison, lists and `*`) and `If-Modified-Since` (in the three date
  formats) answer `304`.
- A `Range` with one byte range answers `206`; a range past the file, `416`
  with `Content-Range: bytes */<size>`; several ranges or an unknown unit
  serve the whole file. `If-Range` only accepts a strong `ETag` or the exact
  date.
- `X-Content-Type-Options: nosniff`, `Content-Security-Policy: default-src
  'none'; sandbox` and `Cross-Origin-Resource-Policy: same-site` always. Only
  safe types (images, audio, video, PDF, plain text) open `inline`; HTML and
  SVG always download as attachments.
- `LocalStorageRouterOptions` changes the default `as_attachment` (`false`)
  and the `Cache-Control` (`private, no-store`).

A `PUT` upload answers `200` with the `ETag`; a `POST` with a policy answers
`204` with the `ETag`. A file over `max_bytes` is `413 FILE_TOO_LARGE`, under
`min_bytes` is `400 FILE_TOO_SMALL`, and a field that breaks the policy is
`403 SIGNED_URL_INVALID`.

### Downloads from your own route

When access depends on the user rather than on a link, serve the file from
your route with `download_response`, which does the same `Range`/`304`:

```rust
use axum::extract::{Path, State};
use axum::http::HeaderMap;
use axum::response::Response;
use tempest_rust_sdk::AppError;
use tempest_rust_sdk::storage::{DownloadOptions, LocalObjectStorageClient};

async fn download_invoice(
    State(storage): State<LocalObjectStorageClient>,
    Path(id): Path<u64>,
    headers: HeaderMap,
) -> Result<Response, AppError> {
    let response: Response = storage
        .download_response(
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

`StorageError` becomes `AppError` through `?`: integrity is `500
STORAGE_INTEGRITY_ERROR`, a disabled store is `503`, the cap is `413`. A
missing object becomes `500` too: handle `StorageError::NotFound` first, with
the `404` your route wants.

## Encryption at rest

Pass the key ring in `encryption_keys`: each key's id (1 to 255 UTF-8 bytes)
and 32 random bytes. **The first one encrypts**; the others only decrypt, for
rotation.

```rust
use indexmap::IndexMap;
use tempest_rust_sdk::storage::{
    LocalObjectStorageClient, LocalStorageOptions, PutObjectOptions, StreamOptions,
};

# tokio::runtime::Builder::new_multi_thread().enable_all().build().unwrap().block_on(async {
let base_dir = std::env::temp_dir().join("tempest-docs-storage-vault-en");
# let _ = std::fs::remove_dir_all(&base_dir);
let keys: IndexMap<String, Vec<u8>> = IndexMap::from([("2026-12".to_owned(), vec![7; 32])]);
let vault = LocalObjectStorageClient::new(
    &base_dir,
    "https://api.example.com",
    "a-long-secret",
    LocalStorageOptions {
        encryption_keys: keys,
        ..LocalStorageOptions::default()
    },
)
.unwrap();

vault
    .put_object("ssn.txt", b"078-05-1120".to_vec(), PutObjectOptions::default())
    .await
    .unwrap();

let on_disk: Vec<u8> = std::fs::read(vault.object_path("ssn.txt", None).unwrap()).unwrap();
assert!(on_disk.starts_with(b"TFSDKENC"));

let plain: Vec<u8> = vault
    .stream_object("ssn.txt", StreamOptions::default())
    .await
    .unwrap()
    .read_all()
    .await
    .unwrap();
assert_eq!(plain, b"078-05-1120");
assert_eq!(vault.stat_object("ssn.txt", None).await.unwrap().size, 11);
# });
```

In production the key comes from configuration: `StorageSettings` reads
`STORAGE_LOCAL_ENCRYPTION_KEYS` (a JSON object `{"id": "<base64 of 32
bytes>"}`), validates and decodes it, and
`LocalObjectStorageClient::from_kwargs(settings.local_storage_kwargs())`
builds the client (features `storage` + `settings`).

The format:

- header `TFSDKENC`, version `1`, key id length and key id, a random 7-byte
  nonce prefix;
- 64 KiB blocks, each sealed with AES-256-GCM (16-byte tag). The nonce is the
  prefix + the block number + a last-block flag, and the associated data is
  the header + `<bucket>/<key>`.

So a file moved elsewhere, reordered blocks, a missing block or a changed
byte fail authentication: `500 STORAGE_INTEGRITY_ERROR` with
`details.reason` (`authentication`, `format`, `unknown_key`, `plaintext`).
A range (`Range`) decrypts only the blocks it covers. `size`, `Range` and
`Content-Length` count plaintext bytes.

### Migrate and rotate

- `encrypt_existing(prefix, bucket)` encrypts what is still plaintext (turn
  on `allow_plaintext_read` while migrating).
- `reencrypt(prefix, bucket)` rewrites under the new key what an older key
  sealed. Put the new key **first** in the ring, run it, and only then drop
  the old one.

Both return how many objects they rewrote and can run again: what is already
in the right state is skipped.

## Different from Python

| Where | Python | Rust |
| --- | --- | --- |
| Feature | Local storage in the base package; `storage-encryption` brings `cryptography`. | `storage` feature, encryption included; `storage-encryption` is an alias (D34). |
| `put_object` | `bytes` or a file with `length`. | Bytes; a stream goes through `write_stream`. |
| Negative `offset`, `min_bytes` | `ValueError`. | `u64`: does not compile. |
| `expires` over 4300 digits | `500` (CPython's `int()` limit). | `403 SIGNED_URL_INVALID`. |
| Type from the extension | `mimetypes`, which also reads the host's `/etc/mime.types`. | The compiled table only: the same on every host. |
| `304`, `204`, `416` | No `Content-Length`. | `content-length: 0` (axum adds it). |
| `POST` file | Spooled to disk past 1 MiB. | In memory, up to `max_bytes + 1`. |
| Links' clock | `mock.patch` of `utcnow` in tests. | `with_clock(WallClock)`. |
| S3/MinIO, `presign`, `bucket_router` | Available. | Behind the `minio` feature: [S3 and MinIO storage](storage-s3.md). |
| tus (resumable upload) | Available. | Available: [resumable upload](storage-tus.md). |

## Recap

- `LocalObjectStorageClient::new(dir, public_url, secret, options)`;
  `put_object`, `stat_object`, `stream_object`, `list_objects`,
  `remove_object(s)`, `write_stream`.
- `presigned_get_url`, `presigned_put_url`, `presigned_post_policy` sign;
  `make_local_storage_router` serves with `ETag`, `Range` and `304`.
- `encryption_keys` turns on AES-256-GCM at rest; `encrypt_existing` and
  `reencrypt` migrate and rotate.
- Disk, `meta.json` and links are the Python ones: both languages share the
  same directory.
