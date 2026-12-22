# zap-api: WhatsApp

Talk to zap-api, a self-hosted WhatsApp gateway: send messages, receive the
signed webhook and keep what came in and what went out. Port of
`tempest_fastapi_sdk.integrations.messaging.zap`, compared with Python v1.0.0 in
`tests/zap_contract.rs`, `tests/zap_inbox_contract.rs` and
`tests/zap_stream_contract.rs`.

```toml
[dependencies]
tempest-rust-sdk = { version = "0.1.0", features = ["http", "api", "sqlite", "settings"] }
```

The `http` feature brings the client, the schemas and the signature check. The
`ZapWebhookDelivery` extractor and `make_zap_webhook_router` need `api`;
`ZapInbox` needs `db` (`sqlite` or `postgres`), and `make_zap_inbox_router`
needs both. The `ZapStream` WebSocket connection needs `websocket`, the same
extra as in Python.

## Send a message

`ZapSettings` reads `ZAP_BASE_URL`, `ZAP_API_KEY`, `ZAP_WEBHOOK_SECRET` and
`ZAP_TIMEOUT`. `ZapClient` has one method per gateway route.

```rust
use tempest_rust_sdk::integrations::messaging::zap::{
    SendTextRequest, ZapClient, ZapHttpClientOptions, zap_http_client,
};
use tempest_rust_sdk::settings::{BaseAppSettings, SettingsSources, ZapSettings};

# async fn run() -> Result<(), Box<dyn std::error::Error>> {
let settings = ZapSettings::load_from(
    SettingsSources::new()
        .with_env("ZAP_BASE_URL", "http://127.0.0.1:3000")
        .with_env("ZAP_API_KEY", "CHANGE_ME"),
)?;
let kwargs = settings.zap_http_kwargs();
let zap = ZapClient::new(zap_http_client(
    &kwargs.base_url,
    &kwargs.api_key,
    ZapHttpClientOptions {
        timeout: kwargs.timeout,
        ..ZapHttpClientOptions::default()
    },
)?);

let accepted = zap
    .send_text(
        &SendTextRequest {
            to: "5583999990000".to_owned(),
            text: "Order confirmed".to_owned(),
            reply_to: None,
        },
        Some("order-1042"),
    )
    .await?;
println!("{:?} {:?}", accepted.id, accepted.status);
# Ok(())
# }
```

A send is asynchronous: the answer is the row that entered the gateway's queue,
not the delivery. Later statuses arrive on the webhook, with the same `id`.

Pass a fresh `idempotency_key` per message and repeat it when retrying **that**
message. The gateway answers the original row with `deduped = true`, without
sending twice.

The body is checked before it goes out. To check without sending, use
`validate`:

```rust
use tempest_rust_sdk::integrations::messaging::zap::SendTextRequest;
use tempest_rust_sdk::{Validate, ValidateError};

let request = SendTextRequest {
    to: "83 99999-0000".to_owned(),
    text: "oi".to_owned(),
    reply_to: None,
};
let Err(ValidateError::Fields(errors)) = request.validate() else {
    panic!("refused");
};
assert_eq!(errors[0].msg, r"String should match pattern '^\d{10,15}$'");
```

A file goes by URL (`send_image`), as base64 (`send_image_base64`) or as an
upload (`upload_image`).

!!! warning "An upload is not checked"
    As in Python, `upload_*` sends the values as given. Call `validate` on the
    form to get the error before the request.

## Receive the webhook

Incoming messages and status changes reach the same URL.
`make_zap_webhook_router` checks the signature and hands the typed body to the
handler of its event.

```rust
use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use tempest_rust_sdk::integrations::messaging::zap::{
    ZapInboundMessage, ZapWebhookRouterOptions, ZapWebhookVerification, make_zap_webhook_router,
    webhook_verifier,
};
use tower::ServiceExt;

# tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(async {
let app = make_zap_webhook_router(
    ZapWebhookVerification::new("CHANGE_ME").unwrap(),
    ZapWebhookRouterOptions {
        on_inbound: Some(Arc::new(|message: ZapInboundMessage| {
            Box::pin(async move {
                println!("{:?}: {:?}", message.chat_key, message.text);
                Ok(())
            })
        })),
        ..ZapWebhookRouterOptions::default()
    },
);

let body = r#"{
    "event": "message.received",
    "messageId": "3EB0A",
    "from": "5583999990000@s.whatsapp.net",
    "chatKey": "5583999990000",
    "text": "oi",
    "timestamp": "2026-01-02T03:04:05Z"
}"#;
let digest = webhook_verifier("CHANGE_ME").unwrap().expected(body.as_bytes());
let signed = Request::post("/webhooks/zap")
    .header("x-zap-signature", format!("sha256={digest}"))
    .body(Body::from(body))
    .unwrap();
assert_eq!(app.clone().oneshot(signed).await.unwrap().status(), StatusCode::OK);

let unsigned = Request::post("/webhooks/zap").body(Body::from(body)).unwrap();
assert_eq!(app.oneshot(unsigned).await.unwrap().status(), StatusCode::UNAUTHORIZED);
# });
```

The gateway retries everything that is not a `2xx`. So:

- an event with no handler, or one the SDK does not know, answers `200` and goes
  to the log at `debug`, with the field names only;
- a handler that returns `Err` answers that error, and the same message comes
  back. Use `message_id` to avoid processing it twice.

While rotating the secret, accept both:
`ZapWebhookVerification::new(new)?.or_verifier(webhook_verifier(old)?)`.

When the route must be your own, layer `Extension(ZapWebhookVerification)` on it
and take `ZapWebhookDelivery` as an extractor.

## Store and reply

`ZapInbox` owns the rules every service rewrites, over two tables you declare:

- an incoming message is stored once, even when delivered twice;
- a delivery status only moves forward, even with callbacks out of order;
- a send is recorded once per `idempotency_key`.

`make_zap_inbox_router` is the ready route around it. `on_reply` runs after the
message is stored, outside the request.

```rust
use std::sync::Arc;

use axum::Router;
use sea_orm::DatabaseConnection;
use tempest_rust_sdk::AppError;
use tempest_rust_sdk::integrations::messaging::zap::{
    DEFAULT_REPLY_KEY_PREFIX, ZapClient, ZapInboundMessage, ZapInbox, ZapInboxRouterOptions,
    ZapWebhookVerification, make_zap_inbox_router,
};

mod message {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "ZapMessageModel", zap_inbound_message)]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "zap_messages")]
    pub struct Model {}

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

mod delivery {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "ZapDeliveryModel", zap_delivery)]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "zap_deliveries")]
    pub struct Model {}

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

type Inbox = ZapInbox<'static, message::Entity, delivery::Entity>;

async fn answer(message: ZapInboundMessage, inbox: Inbox) -> Result<(), AppError> {
    let chat_key = message.chat_key.unwrap_or_default();
    inbox
        .send_reply(&chat_key, &message.message_id, "Got it!", DEFAULT_REPLY_KEY_PREFIX)
        .await?;
    Ok(())
}

fn webhook(db: DatabaseConnection, zap: ZapClient, secret: &str) -> Router {
    make_zap_inbox_router(
        db,
        zap,
        ZapWebhookVerification::new(secret).expect("a webhook secret"),
        ZapInboxRouterOptions {
            on_reply: Some(Arc::new(|message: ZapInboundMessage, inbox: Inbox| {
                Box::pin(answer(message, inbox))
            })),
            ..ZapInboxRouterOptions::default()
        },
    )
}
# let _ = webhook;
```

Always reply to `chat_key`, never to `from_`, which may be an `@lid` address. A
message from a group, a broadcast list or a channel is `skipped` by default:
change it with `accepted_servers`.

!!! warning "`on_reply` does not survive a crash"
    If the process dies while replying, the reply is lost: the next delivery is
    already a `duplicate`. When that matters, queue the reply in `on_reply`.

## WebSocket

`ZapStream` receives the messages over a connection your service opens, with no
public URL. It needs the `http` and `websocket` features.

```rust
use tempest_rust_sdk::integrations::messaging::zap_ws::{
    SubscribeFrame, ZapStream, ZapStreamClientFrame, ZapStreamError, ZapStreamOptions,
    ZapStreamServerFrame,
};

# async fn run() -> Result<(), ZapStreamError> {
let stream = ZapStream::connect(ZapStreamOptions {
    url: "wss://zap.example.com/ws".to_owned(),
    ..ZapStreamOptions::new("CHANGE_ME")
})
.await?;

let subscribe = ZapStreamClientFrame::Subscribe(SubscribeFrame { room: "*".to_owned() });
stream.send(&subscribe).await?;

while let Some(frame) = stream.next().await {
    match frame {
        Ok(ZapStreamServerFrame::Message(message)) => {
            println!("{}: {:?}", message.payload.remote_jid, message.payload.text);
        }
        Ok(ZapStreamServerFrame::Ack(ack)) => println!("{}", ack.event),
        Ok(ZapStreamServerFrame::Error(error)) => println!("{}", error.message),
        Err(ZapStreamError::Frame(error)) => println!("frame skipped: {error}"),
        Err(error) => return Err(error),
    }
}
# Ok(())
# }
```

A `room` is a phone number, a JID, or `*`, which follows every conversation. One
connection follows as many rooms as you subscribe to. The answer to each `send`
comes as an `Ack` or an `Error`, among the other frames.

- `next()` gives `None` when the connection closes well (`1000`, `1001` or no
  code). Any other end comes once as `ZapStreamError::Closed`, then `None`.
- `receive()` reads a single frame, and any end is `ZapStreamError::Closed`.
- A frame the SDK does not know is a `ZapStreamError::Frame`, with the connection
  still open: go on to the next one.
- `close()` closes and waits for the gateway. Dropping the `ZapStream` closes it
  too, in the background.

With an `Arc<ZapStream>`, one task can send while another receives.

!!! warning "`ZapStream` does not reconnect"
    As in Python, when the connection drops it is you who calls `connect` again
    and repeats the subscriptions. What reached the gateway in the meantime does
    not come back: if nothing may be lost, use the webhook.

!!! warning "Keep consuming"
    The connection keeps 16 frames and then stops reading. If the consumer stalls
    for longer than the keepalive (a ping every 20 s, 20 s for the pong), it
    closes with `1011`. Slow work goes to a queue.

Opening the connection takes at most 10 seconds, and a message above 1 MiB closes
it with `1009`. A refused key is `ZapStreamError::Status(401)`. The key goes in
the `x-api-key` header: over `ws://` it travels unencrypted, so use `wss://`
outside a trusted network. The certificate is checked against the system roots; in
a minimal image, install the `ca-certificates` package.

### Only the frames

With the `http` feature alone you get the frames, to use with another WebSocket
client:

```rust
use tempest_rust_sdk::integrations::messaging::zap_ws::{
    SubscribeFrame, ZapStreamClientFrame, ZapStreamServerFrame,
};

let subscribe = ZapStreamClientFrame::Subscribe(SubscribeFrame { room: "*".to_owned() });
assert_eq!(subscribe.to_json().unwrap(), r#"{"action": "subscribe", "room": "*"}"#);

let frame = ZapStreamServerFrame::parse(r#"{"type":"error","message":"invalid room"}"#).unwrap();
assert!(matches!(frame, ZapStreamServerFrame::Error(error) if error.message == "invalid room"));
```

In that case, connect to `zap_ws::DEFAULT_URL` and send the key in the `x-api-key` header.

## Different from Python

- `make_zap_webhook_dependency` becomes the `ZapWebhookDelivery` extractor with
  `Extension(ZapWebhookVerification)` (D15).
- `delivery.content` is an enum (`Inbound`, `Status`, `Unmodeled`); `event()`,
  `inbound()` and `status()` read as in Python.
- The body of `send_*` is required, and uploads take a form.
- `ZapInbox` only writes a status over the value it read. In Python, two
  simultaneous callbacks can take `read` back to `delivered`.
- `ZapStream::connect` plays the part of `async with`: a stream that is not
  connected does not exist. The URL and the key go in `ZapStreamOptions`.
- `ZapStream` follows no redirect. Python follows one even to another host,
  taking the key along.
- `ZapStream` offers no compression (`permessage-deflate`), and over `ws://` it
  ignores the proxy variables.
- The routers have no `tags`, `include_in_schema` or `docs_locale`, and
  `make_zap_inbox_router` takes the connection and the client ready.

## Recap

- `ZapClient` sends; the answer is the queue, not the delivery.
- `make_zap_webhook_router` verifies and dispatches by event.
- `ZapInbox` and `make_zap_inbox_router` store once and never step a status back.
- `ZapStream` receives over the WebSocket, without reconnecting by itself.
