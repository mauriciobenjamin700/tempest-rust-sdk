# Google Drive: uploads into a company folder

Your service receives contracts, receipts and photos, and the company wants to see
them in a Google Drive folder instead of an S3 bucket. `GoogleDriveUploadStorage`
writes into that folder (or a Shared Drive) through a **service account**: no user
login and no consent screen. It is the port of
`tempest_fastapi_sdk.integrations.storage.google_drive`, compared byte for byte
with Python v1.0.0 in `tests/google_drive_contract.rs`.

```toml
[dependencies]
tempest-rust-sdk = { version = "0.1.0", features = ["google-drive", "settings"] }
```

The `google-drive` feature is named after the Python extra. The token exchange is
one signed JWT and one `POST`, both done by the SDK.

## Prepare the account and the folder

1. In [Google Cloud](https://console.cloud.google.com/), enable the **Google Drive
   API** and create a service account, with no IAM role.
2. In the **Keys** tab, generate a **JSON** key. Whoever holds that file acts as
   the account: keep it in your secret manager, never in the repository.
3. Share the folder with the key's `client_email`. Prefer a **Shared Drive**
   (*Content manager* role): in a My Drive folder the file belongs to the service
   account, which according to Google has no quota of its own.

The folder id is the last segment of its URL in the browser.

| Variable | What it is |
| --- | --- |
| `GOOGLE_DRIVE_FOLDER_ID` | the folder files are written into |
| `GOOGLE_DRIVE_CREDENTIALS_PATH` | path to the service-account JSON |
| `GOOGLE_DRIVE_CREDENTIALS_JSON` | the whole JSON, inline (wins over the path) |
| `GOOGLE_DRIVE_DRIVE_ID` | optional: the Shared Drive, to narrow searches |

## Build the backend

```rust
use tempest_rust_sdk::integrations::storage::google_drive::GoogleDriveUploadStorage;
use tempest_rust_sdk::settings::{BaseAppSettings, GoogleDriveSettings, SettingsSources};

let key: &str = r#"{
    "type": "service_account",
    "client_email": "uploader@my-company.iam.gserviceaccount.com",
    "private_key": "-----BEGIN PRIVATE KEY-----\n...\n-----END PRIVATE KEY-----\n"
}"#;
let settings: GoogleDriveSettings = GoogleDriveSettings::load_from(
    SettingsSources::new()
        .with_env("GOOGLE_DRIVE_FOLDER_ID", "1AbCdEfGhIjKlMnOp")
        .with_env("GOOGLE_DRIVE_CREDENTIALS_JSON", key),
)
.unwrap();
let storage: GoogleDriveUploadStorage =
    GoogleDriveUploadStorage::from_service_account(settings.google_drive_kwargs().into())
        .unwrap();
assert_eq!(storage.folder_id(), "1AbCdEfGhIjKlMnOp");
assert!(!format!("{storage:?}").contains("PRIVATE KEY"));
```

The backend is cheap to clone, and the HTTP client closes with the last clone. The
private key is only used for the first token: a damaged one shows up there, with
`reason` `invalid_private_key`, before any request.

## Write, look up and delete

The body is any `http_body::Body`, so the `Body` of an axum route goes straight to
Drive without sitting whole in memory.

```rust
use std::sync::Arc;

use axum::body::Body;
use tempest_rust_sdk::integrations::storage::UploadResult;
use tempest_rust_sdk::integrations::storage::google_drive::{
    GoogleDriveError, GoogleDriveUploadStorage, GoogleDriveWriteOptions,
};

async fn save_contract(
    storage: &GoogleDriveUploadStorage,
    body: Body,
) -> Result<UploadResult, GoogleDriveError> {
    storage
        .write_stream(
            "contracts/42.pdf",
            body,
            GoogleDriveWriteOptions {
                content_type: "application/pdf".to_owned(),
                max_size_bytes: Some(20 * 1024 * 1024),
                validator: Some(Arc::new(|head| head.starts_with(b"%PDF-"))),
                ..GoogleDriveWriteOptions::default()
            },
        )
        .await
}

async fn remove_contract(storage: &GoogleDriveUploadStorage) -> Result<bool, GoogleDriveError> {
    storage.delete("contracts/42.pdf").await
}
```

- **The key becomes a property.** Drive identifies files by id, so the key goes
  into `appProperties`, under `tempest_key`; the visible name is its last segment.
- **Same key, same file.** Writing again replaces the content and keeps the id and
  the link.
- **`delete` is permanent**: it skips the trash.
- **`UploadResult::url` is the `webViewLink`**: permanent, and it only opens for
  someone with access to the file in Drive.

!!! note "Key limit"
    Drive limits each property to 124 bytes (name + value), which leaves 113 for
    the key. Past that the answer is `422 VALIDATION_ERROR`, before any request.

!!! warning "Two simultaneous writes of a new key"
    Drive has no conditional create: both may create a file. `exists` answers
    `true`, the next write replaces the first one and `delete` removes them all.

## Resumable upload

The stream goes up in pieces of `chunk_size` bytes (8 MiB by default, always a
multiple of 256 KiB). When a piece fails with `429`, `5xx`, a quota `403` or a
dropped connection, the client waits (`Retry-After` or exponential backoff),
**asks the session how much it already holds** and re-sends only what is missing.

!!! tip "Slow network"
    Each piece has to go up within the HTTP client's timeout (60 s). On a slow
    network, lower `chunk_size` or pass an `http_client` with a longer timeout.

## Presigned URLs and the admin panel

Drive has no temporary URL, and `storage.presigned_url(...)` always returns
`PresignedUrlUnsupportedException` (`501`). Serve the file through an
authenticated route of your own, or use `web_view_link(key)`.

The backend implements the `UploadStorage` trait, the same one as the local disk
and S3. In a panel (`feature = "admin"`), pass `Arc::new(storage)` in
`upload_storage`: the field's download redirects to the Drive link.

## When it goes wrong

`GoogleDriveError` converts into `AppError`, with Python's envelope:

| Code | When |
| --- | --- |
| `GOOGLE_DRIVE_FOLDER_NOT_FOUND` (`502`) | wrong id, or a folder not shared with the `client_email` |
| `GOOGLE_DRIVE_ERROR` (`502`) | Google refused; `details` carries `status` and `reason` |
| `FILE_TOO_LARGE` (`413`) | the stream passed `max_size_bytes` |
| `INVALID_FILE_TYPE` (`415`) | the `validator` refused the first chunk |

Neither the key, the JWT, the token nor the upload session URL shows up in a log,
an error or `Debug`.

## Different from Python

- There is no `aclose()`: `Drop` closes the client.
- An `HttpClient` passed as `http_client` applies neither its own retry policy nor
  its circuit breaker: the protocol decides what may be sent again.
- A `308` claiming more bytes than were sent is an error
  (`upload_range_overrun`). Python skips those bytes and reports success.
- Through the `UploadStorage` trait, `presigned_url` answers `Ok(None)` and
  `write_stream` takes the whole bytes. To stream, use the type's own method.

## Recap

- Service account, JSON key and a folder shared with the `client_email`.
- `from_service_account(settings.google_drive_kwargs().into())` builds the backend.
- `write_stream` uploads in pieces and resumes where it stopped.
- Keep the key in your database; the Drive link is only for people with access.
