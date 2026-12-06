# Resumable upload (tus)

A field technician takes ten photos with no signal; when the network comes
back they upload, and if the connection drops halfway through the third one
the transfer resumes from the byte where it stopped. In the browser this is
`createResumableUpload` from `tempest-react-sdk`, which speaks the
[tus 1.0.0](https://tus.io/protocols/resumable-upload) protocol. This page
builds the server side with `make_tus_router`, the port of
`tempest_fastapi_sdk.storage.tus`.

```toml
[dependencies]
tempest-rust-sdk = { version = "0.0.0", features = ["storage"] }
```

The router and `LocalTusStore` come with the `storage` feature. `S3TusStore`
over `AsyncMinioClient` needs the `minio` feature.

!!! tip "Same wire, same disk"
    Every request (status, headers and body) and every stored file match
    Python's, under the same clock. An upload started on a FastAPI service
    continues on a Rust service pointed at the same directory or bucket.

## The minimal example

```rust
use std::sync::Arc;

use axum::Router;
use axum::http::request::Parts;
use tempest_rust_sdk::AppError;
use tempest_rust_sdk::api::{ExceptionHandlerOptions, register_exception_handlers};
use tempest_rust_sdk::core::{BoxError, BoxFuture};
use tempest_rust_sdk::storage::{
    LocalTusStore, TusCompleteCallback, TusCurrentUserId, TusRouterOptions, TusStore, TusUpload,
    make_tus_router,
};

let current_user_id: TusCurrentUserId = Arc::new(|_parts: &Parts| {
    Box::pin(async { Ok(Some("00000000-0000-0000-0000-000000000001".to_owned())) })
        as BoxFuture<'static, Result<Option<String>, AppError>>
});

let photo_received: TusCompleteCallback = Arc::new(|upload: TusUpload, _store: Arc<dyn TusStore>| {
    Box::pin(async move {
        println!("upload complete: {} {:?} {}", upload.id, upload.filename(), upload.length);
        Ok(())
    }) as BoxFuture<'static, Result<(), BoxError>>
});

let store: Arc<dyn TusStore> = Arc::new(LocalTusStore::new("var/tus"));
let app: Router = register_exception_handlers(
    make_tus_router(
        store,
        TusRouterOptions {
            current_user_id: Some(current_user_id),
            on_complete: Some(photo_received),
            ..TusRouterOptions::default()
        },
    ),
    ExceptionHandlerOptions::default(),
);
# let _ = app;
```

Replace the `current_user_id` above with the authentication the service
already uses: it receives the request `Parts` (headers, extensions) and
returns the user's id. The default `prefix` is `/api/uploads`, the same
`endpoint` as the `tempest-react-sdk` examples:

```ts
const done = await createResumableUpload({
  endpoint: "/api/uploads",
  file,
  metadata: { filename: file.name },
  getToken: auth.getToken,
}).start();
```

## What the client sends and what the router answers

The implemented subset is what `createResumableUpload` sends:

| Step | Request | Response |
| --- | --- | --- |
| Create | `POST /api/uploads` + `Tus-Resumable`, `Upload-Length`, `Idempotency-Key`, `Upload-Metadata` | `201` + relative `Location` (`/api/uploads/<id>`) + `Upload-Expires` |
| Probe | `HEAD /api/uploads/<id>` | `200` + `Upload-Offset`, `Upload-Length`, `Cache-Control: no-store` |
| Write | `PATCH /api/uploads/<id>` + `Upload-Offset`, `Content-Type: application/offset+octet-stream` | `204` + the new `Upload-Offset` |
| Discard | `DELETE /api/uploads/<id>` | `204` |

Left out, as in Python, because the client never sends them: discovery
`OPTIONS`, `Upload-Defer-Length`, a body on `POST`, checksum, concatenation
and `X-HTTP-Method-Override`.

## The finished file: `on_complete`

When the last byte arrives, the router calls `on_complete(upload, store)`
**once per upload, inside the request of the last `PATCH`**, under the
upload's lock, before the `204`. The callback receives the store as
`Arc<dyn TusStore>`; to use what only `LocalTusStore` has (`data_path`), keep
your own `Arc` of it:

```rust
use std::path::PathBuf;
use std::sync::Arc;

use tempest_rust_sdk::core::{BoxError, BoxFuture};
use tempest_rust_sdk::storage::{LocalTusStore, TusCompleteCallback, TusStore, TusUpload};

let local: Arc<LocalTusStore> = Arc::new(LocalTusStore::new("var/tus"));
let archive: Arc<LocalTusStore> = Arc::clone(&local);
let archive_photo: TusCompleteCallback = Arc::new(move |upload: TusUpload, _store: Arc<dyn TusStore>| {
    let local: Arc<LocalTusStore> = Arc::clone(&archive);
    Box::pin(async move {
        let name: String = upload.filename().unwrap_or_else(|| "photo.bin".to_owned());
        let target: PathBuf = PathBuf::from("var/photos").join(format!("{}-{name}", upload.id));
        tokio::fs::rename(local.data_path(&upload.id)?, target).await?;
        local.delete(&upload.id).await?;
        Ok(())
    }) as BoxFuture<'static, Result<(), BoxError>>
});
let store: Arc<dyn TusStore> = local;
# let _ = (archive_photo, store);
```

- `upload.metadata` holds the decoded `Upload-Metadata` (base64 → UTF-8):
  `nota-ação.webm` arrives with its accent.
- `upload.filename()` is the **sanitized** name: only the last path
  component, letters, digits and `-_. ()`. `../../etc/passwd` becomes
  `passwd`. Use it, never `metadata["filename"]`, to build a path.
- `store.stream(&id, TUS_STREAM_CHUNK_SIZE)` reads the bytes from any store;
  `LocalTusStore::data_path` and `S3TusStore::object_key` give the path and
  the key.
- Deleting the upload inside the callback is allowed: the router does not
  recreate the record, and the next `HEAD` answers `404`.
- A `PATCH` on a complete upload answers `409 TUS_UPLOAD_COMPLETED` without
  writing anything or calling the callback again.

!!! warning "A failing callback"
    An `AppError` returned by the callback is answered as is (with
    `Tus-Resumable`); any other error becomes a `500`. Either way the upload
    stays complete with `notified = false`, and the client does not retry.
    Find those uploads with `store.list_uploads()`, filtering
    `upload.completed() && !upload.notified`.

## Upload owner

What `current_user_id` returns in `Ok(Some(id))` becomes the owner. Only the
same id probes, continues or deletes that upload; anyone else gets
`404 TUS_UPLOAD_NOT_FOUND`, the same as an unknown id. `Ok(None)` is an
anonymous caller, and an `Err(AppError)` (the `401` of an expired token) is
the response, with `Tus-Resumable`.

Without `current_user_id`, uploads are anonymous and the URL is the only
credential: the id carries 192 random bits (32 URL-safe base64 characters),
and the store refuses as absent any id outside `[A-Za-z0-9_-]{16,128}`, so a
`LocalTusStore` path never leaves its directory.

## `Idempotency-Key` on creation

The client generates one key per upload and repeats it if the `201` is lost.
The router keeps `sha256(owner + "\0" + key) → id` in the store itself:

- same key, same owner, same `Upload-Length` → the **same** `Location`;
- same key from another owner → another upload;
- same key, same owner, another `Upload-Length` →
  `422 TUS_IDEMPOTENCY_KEY_REUSED`.

Without an owner the key is **ignored**: every anonymous caller would share
one key space. The mapping lives in the store, so it survives a restart.

## MinIO / S3: `S3TusStore`

```rust
use std::sync::Arc;

use axum::Router;
use tempest_rust_sdk::storage::{
    AsyncMinioClient, MinioOptions, S3TusStore, S3TusStoreOptions, TusObjectClient,
    TusRouterOptions, TusStore, make_tus_router,
};

let client: Arc<dyn TusObjectClient> = Arc::new(
    AsyncMinioClient::new("localhost:9000", "minioadmin", "minioadmin", MinioOptions::default())
        .unwrap(),
);
let store: Arc<dyn TusStore> = Arc::new(S3TusStore::new(
    client,
    S3TusStoreOptions {
        prefix: "tus/".to_owned(),
        ..S3TusStoreOptions::default()
    },
));
let router: Router = make_tus_router(store, TusRouterOptions::default());
# let _ = router;
```

S3 has no append, and a multipart part needs 5 MiB, but the client picks the
chunk size. So each accepted `PATCH` becomes one object, keyed by the offset
it starts at, and the file is assembled once, when the last byte arrives:

| Key | Content |
| --- | --- |
| `tus/<id>/info.json` | the record (offset, length, owner, expiry) |
| `tus/<id>/chunks/<20-digit offset>` | one object per `PATCH` |
| `tus/<id>/data` | the finished file; the chunks are deleted |
| `tus/_idempotency/<digest>` | the id an `Idempotency-Key` created |

`TusObjectClient` is what the store needs from the client (`put_object` from
an `AsyncRead`, `stream_object`, `list_objects`, `remove_object`).
`AsyncMinioClient` and `LocalObjectStorageClient` implement it; the latter is
for testing without a bucket.

`min_chunk_size` (default 64 KiB) refuses with `400 TUS_CHUNK_TOO_SMALL` a
chunk smaller than that, except the one that ends the upload: without a
floor, a client sending 1 byte per `PATCH` would create one object per byte.

!!! warning "The cost"
    Every byte is written to the bucket **twice** (chunk, then file) and read
    once. The last `PATCH` waits for the assembly, which passes the file
    through a temporary (8 MiB in memory, the rest on the server's disk). For
    multi-gigabyte files, raise the proxy timeout or prefer `LocalTusStore`
    on a shared disk.

## Expiry and cleanup

An incomplete upload expires `expiration` after its creation or its last
`PATCH` that stored bytes (default 24 h); the deadline is sent as
`Upload-Expires`. Past it, `HEAD` and `PATCH` answer `410 TUS_UPLOAD_EXPIRED`.
A **complete** upload never expires. `expiration: None` turns the deadline
off.

Deleting what expired is up to you, on a schedule:

```rust
use tempest_rust_sdk::storage::{LocalTusStore, StorageError, TusStore};

# async fn run() -> Result<(), StorageError> {
let store: LocalTusStore = LocalTusStore::new("var/tus");
let purged: Vec<String> = store.purge_expired(None).await?;
# let _ = purged;
# Ok(())
# }
```

`purge_expired` returns the deleted ids (empty when nothing expired); `None`
is the system clock. An upload with a request in progress is skipped.

## Per-owner limits

```rust
use tempest_rust_sdk::storage::TusRouterOptions;

let options: TusRouterOptions = TusRouterOptions {
    max_uploads_per_owner: Some(20),
    max_bytes_per_owner: Some(2 * 1024 * 1024 * 1024),
    ..TusRouterOptions::default()
};
# let _ = options;
```

Past either one, creation answers `403 TUS_QUOTA_EXCEEDED` with
`details.limit` (`"uploads"` or `"bytes"`) and `details.max`. They count the
owner's **unfinished, unexpired** uploads, and only apply with
`current_user_id`. Each limited creation reads every record: keep the store
swept with `purge_expired`.

## Concurrency and mobile networks

`PATCH` takes the upload's lock **before** reading the body. A second `PATCH`
(or `DELETE`) on the same upload in progress answers `409 TUS_UPLOAD_LOCKED`
right away. The body goes to a spool with 1 MiB in memory; the rest, up to
`max_chunk_size`, to a temporary file.

A phone that loses signal mid-chunk leaves a half-open connection. Every
piece of the body has a deadline, `body_read_timeout` (default 30 s): past it
with nothing arriving, the `PATCH` answers `408 TUS_BODY_READ_TIMEOUT`, the
whole chunk is discarded and the lock released. A disconnect mid-body also
stores nothing: a bodiless `400`.

!!! warning "The lock is per process"
    Two replicas can race on the same upload. With more than one, route an
    upload's requests to the same replica (sticky session on the
    `/api/uploads/<id>` path). A restart loses nothing: the record is written
    only after the bytes and is the authority on the offset.

## CORS

A frontend on another origin only reads `Location` and `Upload-Offset` if the
backend exposes them. `TUS_CORS_EXPOSE_HEADERS` and `TUS_CORS_ALLOW_HEADERS`
hold the lists; pass them to `tower-http`'s `CorsLayer` (`expose_headers`,
`allow_headers`), with the `POST`, `HEAD`, `PATCH` and `DELETE` methods.

```rust
use tempest_rust_sdk::storage::{TUS_CORS_ALLOW_HEADERS, TUS_CORS_EXPOSE_HEADERS};

assert!(TUS_CORS_EXPOSE_HEADERS.contains(&"Location"));
assert!(TUS_CORS_ALLOW_HEADERS.contains(&"Idempotency-Key"));
```

## Errors

Every response of the routes carries `Tus-Resumable: 1.0.0`, refusals
included. The exception is a `500` (a store error, or a callback error that
is not an `AppError`).

| Status | `code` | When |
| --- | --- | --- |
| `400` | `TUS_HEADER_INVALID` | `Upload-Length`/`Upload-Offset` missing, not numeric or longer than 20 digits; `Upload-Metadata` not base64/UTF-8. `details.header` names the header |
| `400` | `TUS_CHUNK_TOO_SMALL` | a chunk that does not end the upload below `min_chunk_size`; `details.min_bytes` |
| `403` | `TUS_QUOTA_EXCEEDED` | creation would pass a per-owner limit |
| `404` | `TUS_UPLOAD_NOT_FOUND` | unknown, malformed or someone else's id |
| `408` | `TUS_BODY_READ_TIMEOUT` | the body stalled longer than `body_read_timeout` |
| `409` | `TUS_OFFSET_MISMATCH` | `Upload-Offset` differs from the stored one; `details.offset` is the server's |
| `409` | `TUS_UPLOAD_COMPLETED` | `PATCH` on an upload that has every byte |
| `409` | `TUS_UPLOAD_LOCKED` | another `PATCH`/`DELETE` of the same upload in progress |
| `410` | `TUS_UPLOAD_EXPIRED` | incomplete upload past `Upload-Expires` |
| `412` | `TUS_VERSION_UNSUPPORTED` | `Tus-Resumable` missing or not `1.0.0`; the response carries `Tus-Version` |
| `413` | `TUS_UPLOAD_TOO_LARGE` | `Upload-Length` above `max_size` (with `Tus-Max-Size`), or a body past `Upload-Length` or `max_chunk_size` |
| `415` | `TUS_CONTENT_TYPE_INVALID` | `PATCH` without `Content-Type: application/offset+octet-stream` |
| `422` | `TUS_IDEMPOTENCY_KEY_REUSED` | the key already created an upload of another length |

## Different from Python

| Where | Python | Rust |
| --- | --- | --- |
| `current_user_id` | FastAPI dependency; `str()` of the result, `TypeError` outside `str`/`int`/`UUID`. | `Fn(&Parts)` returning `Option<String>`: another type does not compile. |
| Clock | `datetime.now(UTC)`. | `TusRouterOptions::clock` (system clock by default). |
| `tags`, `include_in_schema` | Router parameters. | None: the routes are not in the OpenAPI. |
| `S3TusStore(client, ...)` | Any client with the methods. | `Arc<dyn TusObjectClient>`. |
| Id with a final `\n` | The regex `$` accepts `"<16 letters>\n"`. | Refused. |
| Name with an Indic vowel sign | `str.isalnum` drops it: `किताब.pdf` becomes `कतब.pdf`. | `char::is_alphanumeric` keeps `किताब.pdf`. |
| `204` | No `Content-Length`. | `content-length: 0` (axum adds it). |

## Recap

- `make_tus_router(store, TusRouterOptions)` serves `createResumableUpload`:
  `POST`, `HEAD`, `PATCH`, `DELETE`.
- `LocalTusStore` stores on disk; `S3TusStore` in the bucket, one object per
  chunk and the assembly at the end.
- `on_complete` runs once per upload; `PATCH` on a complete upload is `409`.
- Per-owner `Idempotency-Key`, per-owner limits, expiry with
  `purge_expired`, sanitized name in `upload.filename()`.
