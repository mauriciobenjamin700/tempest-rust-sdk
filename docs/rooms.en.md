# Online game rooms

A relay server for multiplayer games: it groups players into rooms joined
by a short code, tells them who the host is, relays their messages (JSON or
opaque game bytes) stamped with the sender the server knows, and keeps a
dropped player's seat for a reconnection window. It never simulates the
game: authority stays with the clients. It is the port of
`tempest_fastapi_sdk.rooms`; every frame the TCP server sends is compared
byte for byte with Python.

```toml
[dependencies]
tempest-rust-sdk = { version = "0.0.0", features = ["rooms"] }
```

## The policy and the registry

`RoomPolicy` holds the rules of every room: seats per room, protocol
version, reconnection window, messages per second, how many rooms the
process holds, code length. `RoomRegistry::new` refuses a policy out of
range with Python's message:

```rust
use tempest_rust_sdk::rooms::{RoomPolicy, RoomRegistry, RoomRegistryOptions};

let registry = RoomRegistry::new(
    RoomPolicy {
        max_players: 2,
        protocol_version: Some("1.0".to_owned()),
        ..RoomPolicy::default()
    },
    RoomRegistryOptions::default(),
)
.unwrap();
assert_eq!(registry.room_count(), 0);

let error = RoomPolicy { code_length: 3, ..RoomPolicy::default() }.check().unwrap_err();
assert_eq!(error.to_string(), "code_length must be between 4 and 12");
```

The registry lives in this process: every player of a room must reach the
same replica (a single replica, or sticky sessions by room code). Clones of
a `RoomRegistry` share the rooms.

## The TCP server

`serve_game_rooms_tcp` serves the protocol over raw TCP, for a client that
does not speak WebSocket. Every message travels in a frame
`[u32 length, big-endian][u8 kind][payload]`: kind `FRAME_JSON` (`0`)
carries a JSON control message; `FRAME_BINARY` (`1`), a relay frame
`[u8 slot][payload]`.

```rust
use tempest_rust_sdk::rooms::{
    FRAME_JSON, RoomPolicy, RoomRegistry, RoomRegistryOptions, TcpRoomServerOptions,
    encode_frame, read_frame, serve_game_rooms_tcp,
};
use tokio::io::AsyncWriteExt;
use tokio::net::TcpStream;

# tokio::runtime::Builder::new_multi_thread().enable_all().build().unwrap().block_on(async {
let registry = RoomRegistry::new(RoomPolicy::default(), RoomRegistryOptions::default()).unwrap();
let server = serve_game_rooms_tcp(
    registry.clone(),
    TcpRoomServerOptions { port: 0, ..TcpRoomServerOptions::default() },
)
.await
.unwrap();

let mut stream = TcpStream::connect(server.local_addr()).await.unwrap();
let (kind, hello) = read_frame(&mut stream, 65_536).await.unwrap();
assert_eq!(kind, FRAME_JSON);
assert!(String::from_utf8(hello).unwrap().starts_with(r#"{"type":"hello""#));

stream
    .write_all(&encode_frame(FRAME_JSON, br#"{"type": "create", "name": "Ana"}"#))
    .await
    .unwrap();
let (_, welcome) = read_frame(&mut stream, 65_536).await.unwrap();
let welcome: serde_json::Value = serde_json::from_slice(&welcome).unwrap();
assert_eq!(welcome["type"], "welcome");
assert_eq!(welcome["room"]["players"][0]["name"], "Ana");
assert_eq!(registry.room_count(), 1);
server.close();
# });
```

The server sends `{"type": "ping"}` every `heartbeat_seconds`; any frame
from the client proves it alive (a `{"type": "pong"}` is swallowed), and a
client silent for `heartbeat_timeout_seconds` is closed. Sockets get
`TCP_NODELAY`. There is no TLS: put it behind a TCP proxy that terminates
TLS, or use it on a network you trust.

## The protocol

Client to server: `create {name?, version?, token?}`,
`join {code, name?, version?, token?}`, `resume {code, player_id,
resume_token}`, `send {data, to?}`, `start`, `end`, `leave`, `echo {t?}`;
binary frames `[u8 destination slot | 0xFF for everyone else][payload]`.

Server to client: `hello`, `welcome`, `left`, `player_joined`,
`player_left`, `player_disconnected`, `player_reconnected`, `host_changed`,
`room_state`, `message {from, data}`, `echo`, `error {code, message,
request}` and `ping`; binary frames `[u8 sender slot][payload]`.

A refusal does not drop the connection: it becomes `error` with a stable
`code` (`room_not_found`, `room_full`, `not_host`, `rate_limited`, …), which
is what the client should branch on. A connection replaced by a `resume`
elsewhere gets `{"type": "close", "code": 4409, "reason": "replaced"}`
before the stream ends.

## Another transport: `RoomPeer` and `RoomSession`

A transport is a `RoomPeer` (send JSON, send bytes, close) plus a read loop
that hands every frame to a `RoomSession`. That is how the TCP server is
built, and it is the seam of the WebSocket endpoint:

```rust
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};
use tempest_rust_sdk::rooms::{
    RoomPeer, RoomPeerFuture, RoomPolicy, RoomRegistry, RoomRegistryOptions, RoomSession,
};

#[derive(Default)]
struct Inbox(Mutex<Vec<Value>>);

impl RoomPeer for Inbox {
    fn send_json(&self, message: Value) -> RoomPeerFuture<'_> {
        self.0.lock().unwrap().push(message);
        Box::pin(async { Ok(()) })
    }

    fn send_bytes(&self, _data: Vec<u8>) -> RoomPeerFuture<'_> {
        Box::pin(async { Ok(()) })
    }

    fn close(&self, _code: u16, _reason: String) -> RoomPeerFuture<'_> {
        Box::pin(async { Ok(()) })
    }
}

# tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(async {
let registry = RoomRegistry::new(RoomPolicy::default(), RoomRegistryOptions::default()).unwrap();
let peer = Arc::new(Inbox::default());
let mut session = RoomSession::new(registry, peer.clone(), None);
session.handle_text(r#"{"type": "start"}"#).await;
assert_eq!(
    peer.0.lock().unwrap()[0],
    json!({
        "type": "error",
        "code": "not_in_room",
        "message": "create, join or resume a room first",
        "request": "start",
    })
);
# });
```

When the connection drops, call `session.close().await`: the seat waits for
a `resume` for `reconnect_grace_seconds` and the other players get
`player_disconnected`.

## Identity

Without a resolver every player is a guest with a random `player_id`. With
`RoomRegistryOptions::identity_resolver`, every connection needs a valid
token (in the `token` field of `create`/`join`, over TCP) and the
`player_id` comes from it; a second connection of the same account takes
the seat over, as a `resume` would.

```rust
use std::sync::Arc;

use tempest_rust_sdk::rooms::{RoomIdentity, RoomPolicy, RoomRegistry, RoomRegistryOptions};

let registry = RoomRegistry::new(
    RoomPolicy::default(),
    RoomRegistryOptions {
        identity_resolver: Some(Arc::new(|token: String| async move {
            (token == "tok-alice").then(|| RoomIdentity {
                player_id: "user-alice".to_owned(),
                name: "Alice".to_owned(),
            })
        })),
        clock: None,
    },
)
.unwrap();
assert!(registry.requires_identity());
```

## Different from Python

- The WebSocket endpoint (`make_game_room_router`, `WebSocketRoomPeer`,
  `make_jwt_room_identity_resolver`, `UNAUTHORIZED_CLOSE_CODE`,
  `DEFAULT_GAME_ROOM_PATH`) arrives with the `websockets` port, which brings
  the heartbeat and the bearer resolver it uses (D50). `RoomPeer` is
  already the seam.
- The error classes become one `RoomError` with a `RoomErrorKind`: each
  `code` is the same.
- `FRAME_HEADER` (a `struct.Struct`) becomes `FRAME_HEADER_SIZE` (`5`).
- `serve_game_rooms_tcp` returns a `TcpRoomServer` (`local_addr`, `close`)
  instead of an `asyncio.Server`.
- A `type` that is not text in a room with `allowed_message_types` is
  `message_not_allowed`. In Python, a list or object there raises
  `TypeError` and drops the connection.
- `NaN`/`Infinity` in a frame is refused as invalid JSON; Python accepts it
  and answers `NaN` in the `echo`, which no JSON parser reads.
- An integer beyond 64 bits in `data` is relayed as a float.
- `reconnect_grace_seconds` is always a float in `hello` and in
  `player_disconnected` (`0.0`); Python writes `0` when the policy got an
  integer.

## Recap

- `RoomPolicy` + `RoomRegistry`: the rooms of this process.
- `serve_game_rooms_tcp`: the protocol over TCP, with heartbeat and frame
  limit.
- `RoomPeer` + `RoomSession`: the protocol over any transport.
- `identity_resolver`: players identified by token instead of guests.
