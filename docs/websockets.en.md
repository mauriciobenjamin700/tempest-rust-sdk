# WebSockets

The `websocket` feature (the name of Python's `[websocket]` extra) brings
`tempest_fastapi_sdk.websockets` over axum's `ws`, with the same protocol on
the wire: the same JSON frames and the same close codes.

- `heartbeat`: periodic pings and a close for the peer that vanished.
- `WebSocketHub`: the registry of live connections, with per-user,
  per-topic and global delivery.
- `make_websocket_router`: one endpoint with a bearer at the handshake,
  heartbeat, a `hello` frame and hub registration before your handler.
- `make_jwt_bearer_resolver` (with `auth`): the token checked as the HTTP
  guards check it.

```toml
[dependencies]
tempest-rust-sdk = { version = "0.1", features = ["websocket", "auth"] }
```

## The envelope

Every frame the SDK sends has the same shape, so the client dispatches on
`type`:

```rust
use serde_json::{Map, json};
use tempest_rust_sdk::websockets::WsEnvelope;

let mut data = Map::new();
data.insert("order".to_owned(), json!(42));
let frame = WsEnvelope::with_data("order.paid", data);
assert_eq!(frame.to_json(), r#"{"type":"order.paid","data":{"order":42},"request_id":null}"#);
```

`ping` and `pong` belong to the heartbeat; the rest is the application's.

## The endpoint

```rust
use std::sync::Arc;
use axum::Router;
use axum::extract::ws::Message;
use tempest_rust_sdk::auth::{JwtOptions, JwtUtils};
use tempest_rust_sdk::websockets::{
    JwtBearerResolverOptions, LiveSocket, WebSocketConnection, WebSocketHub, WebSocketHubOptions,
    WebSocketRouterOptions, WsEnvelope, make_jwt_bearer_resolver, make_websocket_router,
};

async fn chat(mut socket: LiveSocket, connection: WebSocketConnection, hub: WebSocketHub) {
    hub.subscribe(connection.connection_id, "lobby");
    while let Some(message) = socket.recv().await {
        if let Message::Text(text) = message {
            let mut data = serde_json::Map::new();
            data.insert("text".to_owned(), text.as_str().into());
            hub.broadcast(&WsEnvelope::with_data("chat.message", data), Some("lobby")).await;
        }
    }
}

let tokens = Arc::new(JwtUtils::new("a-secret-with-at-least-32-bytes!!!!", JwtOptions::default()));
let ws: Router = make_websocket_router(
    chat,
    WebSocketHub::new(WebSocketHubOptions::default()),
    make_jwt_bearer_resolver(tokens, JwtBearerResolverOptions::default()),
    WebSocketRouterOptions::default(),
);
```

What happens before your handler, in this order:

1. **Bearer at the handshake.** The token comes from
   `Sec-WebSocket-Protocol: bearer, <jwt>` (preferred: query strings end up
   in proxy logs) or from `?token=<jwt>` (the only way the browser's
   `new WebSocket()` can send a credential). With no token, or with the
   resolver returning `None`, the handshake is **accepted and then closed**
   with `4401`: closing before accepting becomes an HTTP `403`, and the
   browser would only show `1006`.
2. **Subprotocol.** A client that offered `bearer` first gets `bearer` back
   (never the token), or the browser treats the handshake as failed.
3. **Heartbeat.** A ping every `heartbeat_seconds` (30); a `4408` close after
   `heartbeat_timeout_seconds` (60) without any frame from the client; a
   `1009` close for a frame larger than `max_message_bytes` (64 KiB).
4. **Hello.** The first frame is
   `{"type":"hello","data":{"heartbeat_seconds":30},"request_id":null}`: the
   client calibrates its own watchdog from the server's value instead of a
   number hard-coded in the client.
5. **Hub.** The connection joins the hub and leaves on its own when the
   handler returns; the router then closes the socket with `1000`.

The handler gets a `LiveSocket` instead of the raw socket: `recv` returns
`None` once the client left (Python raises `WebSocketDisconnect`),
`send`/`send_json` write, `close(code, reason)` closes.

### Any frame is proof of life

The heartbeat counts **every** text or binary frame that arrives, not only
`pong`. A client in the middle of an exchange is present; demanding the
exact reply would drop one that has not got to it yet. `{"type": "pong"}`
counts too and is swallowed, never reaching the handler.

!!! info "When it closes"
    The silence is measured at the beat's scheduled instant and has to
    **exceed** the limit. With 30 / 60, a silent client gets pings at 30 and
    60 seconds and is closed at the 90-second beat.

### Heartbeat without the router

`heartbeat` works on its own on any accepted socket, for an endpoint that
wants neither the bearer nor the hub (an anonymous room, for example):

```rust
use axum::extract::ws::{WebSocket, WebSocketUpgrade};
use axum::response::Response;
use serde_json::json;
use tempest_rust_sdk::websockets::{HeartbeatOptions, heartbeat};

async fn signaling(upgrade: WebSocketUpgrade) -> Response {
    upgrade.on_upgrade(|socket: WebSocket| async move {
        let mut live = heartbeat(socket, HeartbeatOptions {
            max_message_bytes: Some(16 * 1024),
            ping_message: json!({"type": "ping"}).as_object().cloned(),
            ..HeartbeatOptions::default()
        });
        let interval = live.liveness().interval_seconds;
        let _ = live.send_json(&json!({"type": "hello", "heartbeat_seconds": interval})).await;
        while let Some(_frame) = live.recv().await {}
    })
}
```

`liveness().touch()` marks the peer alive by proof the socket cannot see (a
message that arrived over another channel).

## The hub

| Method | Delivers to |
| --- | --- |
| `send_to(user, &envelope)` | every socket of the user |
| `send_many(&map)` | a different envelope per user |
| `broadcast(&envelope, Some(topic))` | the topic's subscribers |
| `broadcast(&envelope, None)` | every connection |

Each returns how many sockets took the frame; a dead connection leaves the
hub and does not count. `subscribe`/`unsubscribe` change a connection's
topics; `online_users`, `connection_count` and `topic_count` read the state.

`max_per_user` (5) caps concurrent connections per user: the sixth closes
the oldest with `4429`.

The hub is per process. With several replicas, run one or use sticky
sessions until the bus bridge exists.

## Configuration from the environment

With the `settings` feature, the three option structs come from
`WebSocketSettings` (`WS_HEARTBEAT_SECONDS`, `WS_HEARTBEAT_TIMEOUT_SECONDS`,
`WS_MAX_CONNECTIONS_PER_USER`, `WS_MAX_MESSAGE_BYTES`), as Python reads
`settings=`:

```rust
use tempest_rust_sdk::settings::WebSocketSettings;
use tempest_rust_sdk::websockets::{HeartbeatOptions, WebSocketHubOptions, WebSocketRouterOptions};

let settings = WebSocketSettings {
    ws_heartbeat_seconds: 20,
    ws_heartbeat_timeout_seconds: 45,
    ws_max_connections_per_user: 3,
    ws_max_message_bytes: 16_384,
};
let router = WebSocketRouterOptions::from(&settings);
let hub = WebSocketHubOptions::from(&settings);
let beat = HeartbeatOptions::from(&settings);
assert_eq!((router.heartbeat_seconds, router.max_message_bytes), (20, 16_384));
assert_eq!(hub.max_per_user, 3);
assert_eq!(beat.timeout_seconds, 45);
```

## The JWT resolver

`make_jwt_bearer_resolver` refuses a token that does not decode, whose type
is not in `accepted` (the access token only, by default) or whose `sub` is
not a UUID. `strict` is on: a token without a type marker is refused too.
That is what keeps the refresh token and the MFA-pending token, signed with
the same secret, from opening a session.

## Different from Python

| Where | Python | Rust |
| --- | --- | --- |
| the handler's socket | Starlette's `WebSocket`, with `receive` wrapped by the heartbeat. | `LiveSocket`: a task owns the socket and the heartbeat runs while the handler is busy. `recv` returns `None` where Python raises `WebSocketDisconnect`. |
| heartbeat deadline | `time.monotonic()` when the `sleep` wakes up: timer lag can close one beat early (with 30 / 60, a silent client drops at 60 s instead of 90 s). | Measured at the beat's scheduled instant: the close does not depend on timer lag. The Python fixture runs on a controlled clock and gives the same result. |
| `settings: WebSocketSettings` | Read by the router, the hub and `heartbeat`. | `WebSocketRouterOptions`, `WebSocketHubOptions` and `HeartbeatOptions`, each with `From<&WebSocketSettings>` (`settings` feature). |
| `tags` | OpenAPI tags. | A WebSocket route is not in the OpenAPI document. |
| `WebSocketConnection.topics` | An attribute of the handle. | `hub.topics_of(connection_id)`. |
| `subscribe` / `unsubscribe` / `unregister` | `async`. | Synchronous: they only touch the registry. |
| `send_many` | Users in parallel (`asyncio.gather`). | In order; each send only queues the frame. Same count. |
| protocol `ping`/`pong` frames | The ASGI server never shows them. | They neither reach the handler nor count as proof of life. |

## Recap

- `make_websocket_router` hands the handler only authenticated sockets, with
  heartbeat, `hello` and hub registration.
- The close code says why: `4401` no credential, `4408` silence, `4429` too
  many connections, `1009` frame too big, `1000` normal end.
- `heartbeat` and `WebSocketHub` work alone, outside the router.
- `make_jwt_bearer_resolver` accepts only an access token with a UUID `sub`.
