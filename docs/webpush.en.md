# Browser Web Push

Notifications to the browser without a third-party service: the server
signs with VAPID (ES256), encrypts the body with `aes128gcm` (RFC 8291) and
`POST`s it to the endpoint the browser handed out in
`PushManager.subscribe()`. It is the port of `tempest_fastapi_sdk.webpush`;
the cipher, the JWT and the headers are compared byte for byte with
`pywebpush` in `tests/webpush_contract.rs`.

```toml
[dependencies]
tempest-rust-sdk = { version = "0.0.0", features = ["webpush"] }
```

The `webpush` feature turns on `api`, `db`, `http` and `settings`. The
`tempest-react-sdk` front end (`WebPushClient`) talks to the routes on this
page as they are.

## The dispatcher

`WebPushDispatcher` holds the VAPID key and the JWT `sub`. The key is the
raw scalar or the DER in URL-safe base64, or the path to a PEM/DER file; the
`sub` is `mailto:<e-mail>` or `https://<host>`. All of it is checked on
construction:

```rust
use tempest_rust_sdk::webpush::{WebPushDispatcher, WebPushDispatcherOptions};

let dispatcher = WebPushDispatcher::new(
    "n2QSiqRWzt9Nzt_e925s_JD-YO8cRfPQyQS7F8vcd8o",
    "mailto:ops@example.com",
    WebPushDispatcherOptions::default(),
)
.unwrap();
assert_eq!(
    dispatcher.vapid_public_key(),
    "BAbH04cgBSaw03Ml4ciZOf0_y1wFeTWYeaJ2KFb4Xb4BA0qBlMc_kVpHqiG0OXd00w_0dmZPngvt_6FdrdRsTh4",
);

let error = WebPushDispatcher::new(
    "n2QSiqRWzt9Nzt_e925s_JD-YO8cRfPQyQS7F8vcd8o",
    "ops@example.com",
    WebPushDispatcherOptions::default(),
)
.unwrap_err();
assert!(error.0.contains("mailto:"));
```

The public key (`vapid_public_key()`) is the `applicationServerKey` the
browser asks for when it subscribes.

!!! note "Different from Python"
    `pywebpush` only finds an invalid key or a non-integer `exp` on the
    first push. Here the constructor returns `WebPushConfigurationError`
    before the service starts.

## The payload

`WebPushPayloadSchema` is the object the service worker reads in
`event.data.json()`. A `None` field is left out so the browser applies its
own default; `data["url"]` becomes the click target when `url` is absent:

```rust
use serde_json::json;
use tempest_rust_sdk::Schema;
use tempest_rust_sdk::webpush::WebPushPayloadSchema;

let payload = WebPushPayloadSchema::model_validate(&json!({
    "title": "Olá",
    "data": {"url": "/inbox"},
}))
.unwrap();
assert_eq!(payload.to_json(), r#"{"title":"Olá","url":"/inbox","data":{"url":"/inbox"}}"#);
```

`send` also takes loose JSON (`WebPushBody::Json`), text and bytes, as
Python's `send` does.

## Where it will not send

The endpoint comes from the browser, that is, from the client. A forged
endpoint pointing at the internal network would turn the server into an
SSRF proxy, so every dispatch goes through the same egress check as
`HttpClient`: `https` only, public addresses only, no redirects, and the
connection goes to the address the check resolved. `check_endpoint` applies
the check without sending:

```rust
use tempest_rust_sdk::webpush::{WebPushDispatcher, WebPushDispatcherOptions, WebPushErrorKind};

# tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(async {
let dispatcher = WebPushDispatcher::new(
    "n2QSiqRWzt9Nzt_e925s_JD-YO8cRfPQyQS7F8vcd8o",
    "mailto:ops@example.com",
    WebPushDispatcherOptions::default(),
)
.unwrap();
for endpoint in ["http://push.example.com/a", "https://10.0.0.7/a", "https://[::1]/a"] {
    let error = dispatcher.check_endpoint(endpoint).await.unwrap_err();
    assert_eq!(error.kind, WebPushErrorKind::EndpointRefused { permanent: true });
}
# });
```

A refusal by literal address or scheme is permanent: the endpoint will
never work and `send_many` returns it for pruning. A refusal decided by DNS
is not: the host may resolve to a public address again. It only becomes a
prune after `prune_after_dns_refusals` refusals in a row (default `3`)
spread over `dns_refusal_window_seconds` (default one hour); the hosts of
the known push services (`KNOWN_PUSH_SERVICE_HOSTS`) are never counted. A
push service on the internal network: `allow_private_networks: true`.

## Sending

`send` delivers one notification and returns a `WebPushError`:

| `kind` | When | What to do |
| --- | --- | --- |
| `Gone` | the push service answered `404`/`410` | delete the subscription |
| `EndpointRefused { permanent }` | the egress check refused; nothing was sent | delete if `permanent` |
| `Delivery` | anything else: DNS, timeout, `5xx`, unusable browser key | keep it and try again |

`send_many` fans out with bounded concurrency (`max_concurrency`) and
returns only the endpoints to prune; the rest is logged. A subscription
with a broken key fails alone, without taking the others down.

## Storing subscriptions and notifying

`web_push_subscription_model` is the `web_push_subscriptions` table (unique
endpoint, keys and endpoint as secret columns). On top of it,
`WebPushSubscriptionService` does `subscribe` (idempotent by endpoint),
`unsubscribe`, `notify_user`, `notify_all` (cursor-paginated) and prunes
what the push service refused:

```rust
use tempest_rust_sdk::db::BaseRepository;
use tempest_rust_sdk::webpush::{
    NotifyUserOptions, WebPushBody, WebPushDispatcher, WebPushPayloadSchema,
    WebPushSubscriptionService,
};
use uuid::Uuid;

async fn notify(
    db: &sea_orm::DatabaseConnection,
    dispatcher: WebPushDispatcher,
    user_id: Uuid,
) -> Result<usize, tempest_rust_sdk::AppError> {
    let service = WebPushSubscriptionService::new(BaseRepository::new(db), dispatcher);
    let body = WebPushBody::Payload(WebPushPayloadSchema {
        title: Some("Order shipped".to_owned()),
        url: Some("/orders/42".to_owned()),
        ..WebPushPayloadSchema::default()
    });
    service.notify_user(user_id, &body, &NotifyUserOptions::default()).await
}
```

An endpoint already registered to another account keeps its original
owner, and the caller gets the same answer as for a new subscription: the
endpoint is the browser's secret, and a `subscribe` must not be a way to
take over someone else's subscription. `transfer_ownership: true` changes
that.

## The routes

`make_web_push_router` mounts `POST {prefix}/subscribe`,
`POST {prefix}/unsubscribe` and, with `vapid_public_key`, the public
`GET {prefix}/vapid-public-key`. `current_user_id` resolves the user before
the body is read, so an anonymous request answers `401` whatever its body:

```rust
use std::sync::Arc;
use tempest_rust_sdk::UnauthorizedException;
use tempest_rust_sdk::api::{ExceptionHandlerOptions, register_exception_handlers};
use tempest_rust_sdk::webpush::{
    CurrentUserId, VapidPublicKey, WebPushDispatcher, WebPushRouterOptions, make_web_push_router,
};

fn routes(db: sea_orm::DatabaseConnection, dispatcher: WebPushDispatcher) -> axum::Router {
    let current_user_id: CurrentUserId =
        Arc::new(|_parts| Box::pin(async { Err(UnauthorizedException::default().into()) }));
    let key: String = dispatcher.vapid_public_key();
    register_exception_handlers(
        make_web_push_router(
            db,
            dispatcher,
            current_user_id,
            WebPushRouterOptions {
                vapid_public_key: Some(VapidPublicKey::Static(key)),
                ..WebPushRouterOptions::default()
            },
        ),
        ExceptionHandlerOptions::default(),
    )
}
```

An endpoint the egress check refuses answers `422 PUSH_ENDPOINT_NOT_PUBLIC`
at `subscribe` already; a host that does not resolve is accepted, because
DNS may just be down.

## Recap

- `WebPushDispatcher` signs, encrypts and sends; key and `sub` are checked
  on construction.
- Every dispatch goes through the egress check: `https` and public
  addresses only.
- `Gone` and a permanent refusal mean prune; the rest waits for the next
  try.
- `WebPushSubscriptionService` and `make_web_push_router` are the database
  and routes side. To notify phones too, see [Unified push](push.md).
