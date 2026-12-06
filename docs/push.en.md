# Unified push (browser and phone)

One API for "notify this user", whatever the device. `DeviceService` keeps
one row per device and picks the transport by platform: `WebPushTransport`
for the browser (on top of [Web Push](webpush.md)), `FcmTransport` for iOS
and Android through Firebase Cloud Messaging. A device the provider
disowned (`404`/`410` on the web, `UNREGISTERED` on FCM) is deleted. It is
the port of `tempest_fastapi_sdk.push`; the requests to Google (OAuth token
and FCM v1 send) are compared byte for byte with `firebase-admin` in
`tests/push_contract.rs`.

```toml
[dependencies]
tempest-rust-sdk = { version = "0.0.0", features = ["webpush", "firebase"] }
```

The `webpush` feature already brings `DeviceService`, the routes and the
web transport; `firebase` adds `FcmTransport` (RS256 signing with the `rsa`
crate, no Google SDK).

## The payload and masking

`PushPayloadSchema` is what every provider has in common: `title`, `body`,
`image`, `tag` and `data` (strings only, as FCM requires). A device token
is a secret; logs and errors show `platform/sha256[..12]`:

```rust
use serde_json::json;
use tempest_rust_sdk::Schema;
use tempest_rust_sdk::push::{PushDevice, PushPayloadSchema, PushPlatformEnum, mask_push_token};

let payload = PushPayloadSchema::model_validate(&json!({"title": "Hi", "data": {"order": "42"}})).unwrap();
assert_eq!(payload.data["order"], "42");
assert!(PushPayloadSchema::model_validate(&json!({"data": {"n": 1}})).is_err());

assert_eq!(mask_push_token("tok"), "1a7674eb4ee7");
let device = PushDevice::new(PushPlatformEnum::Ios, "tok");
assert_eq!(device.masked_token(), "ios/1a7674eb4ee7");
```

## The transports

Each transport implements `PushDispatcher`: it says which platforms it
serves and delivers one notification to one device. The first transport in
the list that serves a platform takes it; a device with no transport is
skipped and shows up in `skipped`.

```rust
use std::sync::Arc;
use tempest_rust_sdk::push::{FcmTransport, FcmTransportOptions, PushDispatcher, WebPushTransport};
use tempest_rust_sdk::settings::FirebaseSettings;
use tempest_rust_sdk::webpush::WebPushDispatcher;

fn transports(
    dispatcher: WebPushDispatcher,
    settings: &FirebaseSettings,
) -> Vec<Arc<dyn PushDispatcher>> {
    let fcm = FcmTransport::from_settings(settings, FcmTransportOptions::default()).unwrap();
    vec![Arc::new(WebPushTransport::new(dispatcher)), Arc::new(fcm)]
}
```

`FcmTransport::from_settings` reads `FIREBASE_CREDENTIALS_JSON` or
`FIREBASE_CREDENTIALS_PATH` (the service account) and
`FIREBASE_PROJECT_ID`. With `FIREBASE_ENABLED=false` it serves no platform,
so iOS and Android devices are skipped instead of failing:

```rust
use tempest_rust_sdk::push::{FcmTransport, PushDispatcher};

let fcm = FcmTransport::disabled();
assert!(!fcm.enabled());
assert!(fcm.platforms().is_empty());
```

The OAuth token is cached and refreshed 225 s before it expires; FCM `500`
and `503` get up to five attempts, and a `401` refreshes the token and
tries again.

!!! note "Different from Python"
    In Python, a failure of Google's token endpoint
    (`google.auth.exceptions.RefreshError`) escapes `FCMTransport`, and the
    `asyncio.gather` of `notify_user` aborts the notification of **every**
    device, web ones included. Here it is a `PushError`
    (`"FCM delivery failed for ios/...: RefreshError"`) of that device and
    the rest go on.

## Storing devices and notifying

`device_token_model` is the `device_tokens` table (unique token, token and
keys as secret columns, `last_seen_at`). `DeviceService::register` is
idempotent by token and checks a web endpoint with the same egress check as
Web Push; `notify_user` delivers concurrently and returns a
`PushFanoutResult`:

```rust
use std::sync::Arc;
use tempest_rust_sdk::db::BaseRepository;
use tempest_rust_sdk::push::{
    DeviceService, NotifyDevicesOptions, PushDispatcher, PushFanoutResult, PushPayloadSchema,
};
use uuid::Uuid;

async fn notify(
    db: &sea_orm::DatabaseConnection,
    transports: &[Arc<dyn PushDispatcher>],
    user_id: Uuid,
    current_device: String,
) -> Result<PushFanoutResult, tempest_rust_sdk::AppError> {
    let service = DeviceService::new(BaseRepository::new(db), transports);
    let payload = PushPayloadSchema {
        title: Some("Synced".to_owned()),
        ..PushPayloadSchema::default()
    };
    let options = NotifyDevicesOptions {
        exclude_tokens: vec![current_device],
        ..NotifyDevicesOptions::default()
    };
    service.notify_user(user_id, &payload, &options).await
}
```

`delivered()`, `pruned()` and `failed()` sum the result up, and `as_dict()`
is the same JSON as Python's. A delivery that fails never takes the others
down.

## The routes

`make_push_router` mounts `POST {prefix}/register` (`201
{"status":"registered"}`), `POST {prefix}/unregister` (deletes only the
caller's own device) and, with `vapid_public_key`, the
`GET {prefix}/vapid-public-key` the browser needs to subscribe:

```rust
use std::sync::Arc;
use tempest_rust_sdk::UnauthorizedException;
use tempest_rust_sdk::api::{ExceptionHandlerOptions, register_exception_handlers};
use tempest_rust_sdk::push::{PushDispatcher, PushRouterOptions, make_push_router};
use tempest_rust_sdk::webpush::{CurrentUserId, VapidPublicKey};

fn routes(
    db: sea_orm::DatabaseConnection,
    transports: Vec<Arc<dyn PushDispatcher>>,
    public_key: String,
) -> axum::Router {
    let current_user_id: CurrentUserId =
        Arc::new(|_parts| Box::pin(async { Err(UnauthorizedException::default().into()) }));
    register_exception_handlers(
        make_push_router(
            db,
            transports,
            current_user_id,
            PushRouterOptions {
                vapid_public_key: Some(VapidPublicKey::Static(public_key)),
                ..PushRouterOptions::default()
            },
        ),
        ExceptionHandlerOptions::default(),
    )
}
```

As with Web Push, a token already registered to another account keeps its
original owner (`transfer_ownership` changes that), and a private web
endpoint answers `422 PUSH_ENDPOINT_NOT_PUBLIC`.

## Recap

- `DeviceService` picks the transport by platform; a device with no
  transport is skipped.
- `WebPushTransport` uses `WebPushDispatcher`; `FcmTransport` talks to the
  FCM HTTP v1 API directly.
- A device the provider disowned is deleted; other failures land in
  `failed()` and the row stays.
- A Google token failure is that device's failure, not the fan-out's.
