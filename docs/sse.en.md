# Server-Sent Events

An SSE stream is an HTTP response that does not end: the server writes an
event whenever it wants, and the browser's `EventSource` hands each one to
JavaScript and reconnects on its own when the connection drops. It is the
shortest path to notifications, progress and live dashboards, without a
WebSocket.

The `sse` feature brings the pieces of `tempest_fastapi_sdk.sse`, with the
same bytes on the wire:

- `ServerSentEvent`: one frame in protocol format.
- `EventStream`: the queue of one connection, with heartbeat and a bound.
- `sse_response`: the `text/event-stream` response with the right headers.
- `SseBroker`: per-channel delivery, in one process or across workers.
- `make_sse_router` (with `auth`): the ticket-authenticated stream.

```toml
[dependencies]
tempest-rust-sdk = { version = "0.1", features = ["sse", "auth"] }
```

## One frame

Each event becomes `field: value` lines and ends with a blank line. The
order is Python's: comment, `event`, `id`, `retry` and one `data:` line per
payload line. Text goes as is; any other value goes as Python's
`json.dumps` writes it (`", "` and `": "` between items, non-ASCII escaped).

```rust
use serde_json::json;
use tempest_rust_sdk::sse::ServerSentEvent;

let event = ServerSentEvent {
    event: Some("order".to_owned()),
    id: Some("42".to_owned()),
    ..ServerSentEvent::new(json!({"status": "paid", "amount": 10.5}))
};
assert_eq!(
    event.encode(),
    "event: order\nid: 42\ndata: {\"status\": \"paid\", \"amount\": 10.5}\n\n"
);
```

The `id` is the `Last-Event-ID` the browser sends back in a header when it
reconnects; `retry` is the reconnection delay in milliseconds.

!!! info "Control frame"
    A frame with no payload and no `event`, but with a comment, an `id` or a
    `retry`, goes out **without** a `data:` line. That line is what makes the
    browser fire `onmessage`: with it, the heartbeat's `: keepalive` would
    reach the code as an empty message.

## The queue of one connection

The handler builds one `EventStream` per client, publishes from anywhere (a
task, another handler) and returns the response. `close` ends the stream
after the events already queued.

```rust
use axum::{Router, response::Response, routing::get};
use tempest_rust_sdk::sse::{EventStream, EventStreamOptions, PublishOptions, SseResponseOptions};

async fn progress() -> Response {
    let stream = EventStream::new(EventStreamOptions::default());
    let producer = stream.clone();
    tokio::spawn(async move {
        for step in 1..=3 {
            producer.publish(format!("step {step}"), PublishOptions::default()).await;
        }
        producer.close().await;
    });
    stream.response(SseResponseOptions::default())
}

let app: Router = Router::new().route("/api/progress", get(progress));
```

The response carries `Content-Type: text/event-stream; charset=utf-8`,
`Cache-Control: no-cache`, `Connection: keep-alive` and
`X-Accel-Buffering: no` (nginx does not hold the events in a buffer). Those
three override any header of the same name you pass in
`SseResponseOptions.headers`.

### Heartbeat

With no event for `heartbeat_seconds` (15 by default), the stream writes
`: keepalive`, a comment the browser ignores that keeps the load balancer
from closing the idle connection. For a client that uses the beat as proof
of life, switch to a real event:

```rust
use std::sync::Arc;
use serde_json::json;
use tempest_rust_sdk::sse::{EventStream, EventStreamOptions, HeartbeatEvent, ServerSentEvent};

let stream = EventStream::new(EventStreamOptions {
    heartbeat_seconds: Some(30.0),
    heartbeat_event: Some(HeartbeatEvent::Build(Arc::new(|| ServerSentEvent {
        event: Some("ping".to_owned()),
        ..ServerSentEvent::new(json!({"ok": true}))
    }))),
    ..EventStreamOptions::default()
});
```

### Slow client

The queue is bounded (`max_queue`, 1000). When it is full, `overflow`
decides:

| `OverflowPolicy` | What happens |
| --- | --- |
| `DropOldest` (default) | Drops the oldest queued event. Good for tickers and progress. |
| `DropNewest` | Drops the incoming event. |
| `Block` | `publish` waits for room. Only for a producer dedicated to one connection. |

`dropped_events()` counts the losses. `max_queue: 0` removes the bound.
`close` always gets in, under every policy.

### When the client leaves

`SseResponseOptions.on_disconnect` runs once, when the response body is
dropped: the stream ended or the client disconnected. It is the place to
stop that connection's producer. For async cleanup, `tokio::spawn` inside
it.

## Channels with `SseBroker`

To send the same event to every client of a channel (a user, a room), use
the broker. `response` registers the stream and removes it when the client
leaves.

```rust
# tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(async {
use tempest_rust_sdk::sse::{PublishOptions, SseBroker, SseBrokerOptions, SseResponseOptions};

let broker = SseBroker::new(SseBrokerOptions::default());
let response = broker.response("user-7", SseResponseOptions::default()).unwrap();
assert_eq!(broker.local_subscribers("user-7"), 1);

broker.publish("user-7", "new message", PublishOptions::default()).await.unwrap();
broker.broadcast("maintenance in 5 minutes", PublishOptions::default()).await.unwrap();

drop(response);
assert!(broker.local_channels().is_empty());
# });
```

`broadcast` reaches every stream of every channel, once per stream. The
channel `BROADCAST_CHANNEL` (`"__broadcast__"`) is its own: `register` and
`publish` refuse it.

### More than one worker

In one process the broker delivers directly. With several workers, each one
only sees its own clients; pass a bus in `pubsub`. `publish` becomes a
`PUBLISH` of a JSON envelope on `<prefix>:<channel>`, and `run` (started at
startup) does `PSUBSCRIBE <prefix>:*` and hands each message to the local
streams.

```rust
# tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(async {
use std::sync::Arc;
use tempest_rust_sdk::sse::{MemoryPubSub, PublishOptions, SseBroker, SseBrokerOptions, SsePubSub};

let bus: Arc<dyn SsePubSub> = Arc::new(MemoryPubSub::new());
let options = SseBrokerOptions {
    pubsub: Some(bus),
    channel_prefix: "orders-api:sse".to_owned(),
    heartbeat_seconds: None,
    ..SseBrokerOptions::default()
};
let worker_a = SseBroker::new(options.clone());
let worker_b = SseBroker::new(options);

let stream = worker_b.register("room-1").unwrap();
let consumer = worker_b.clone();
tokio::spawn(async move { consumer.run().await });
tokio::task::yield_now().await;

worker_a.publish("room-1", "hi", PublishOptions::default()).await.unwrap();
assert_eq!(stream.next_frame().await.as_deref(), Some(&b"data: hi\n\n"[..]));
worker_b.aclose();
# });
```

`SsePubSub` is the two Redis commands the broker uses (`PUBLISH` and
`PSUBSCRIBE`). `MemoryPubSub` is the in-process version, for tests and for
several brokers in one process. In production, with the `cache` feature,
the `AsyncRedisManager` itself is the bus:

```rust
use std::sync::Arc;
use tempest_rust_sdk::cache::AsyncRedisManager;
use tempest_rust_sdk::sse::{SseBroker, SseBrokerOptions, SsePubSub};

let redis = AsyncRedisManager::new("redis://127.0.0.1:6379/0");
let broker = SseBroker::new(SseBrokerOptions {
    pubsub: Some(Arc::new(redis.clone()) as Arc<dyn SsePubSub>),
    channel_prefix: "orders-api:sse".to_owned(),
    ..SseBrokerOptions::default()
});
```

`publish` uses the manager's connection, so the startup `connect()` comes
first; `run` opens its own connection for `PSUBSCRIBE`, because a
subscribed connection takes no other command. The envelopes on Redis are
Python's: a Rust worker and a Python worker on the same prefix understand
each other.

!!! warning "One prefix per service"
    Redis pub/sub ignores the database number. Two services on the same
    instance with the default `"sse"` prefix receive each other's events;
    the broker logs a warning when built that way. An envelope published by
    a nested prefix (`app:chat` under `app`) is dropped by the receiver.

## Authenticated stream

The browser's `EventSource` sends no header. A stream route that reads
`Authorization: Bearer` refuses every browser, and the access token in the
query string leaks the credential of the whole API to logs and history.

`make_sse_router` solves it with a ticket. The client trades its session for
a ticket on `POST /sse/ticket` (a normal authenticated call) and opens
`GET /sse/stream?ticket=...`. The ticket is a JWT with `typ="stream"` that
carries the channel in the `ch` claim and lives 60 seconds. The access-token
guards refuse that `typ`, so a ticket copied from a log opens one channel for
a minute and authorizes nothing else.

```rust
use std::sync::Arc;
use axum::Router;
use tempest_rust_sdk::auth::{JwtOptions, JwtUser, JwtUtils};
use tempest_rust_sdk::sse::{ChannelFor, SseBroker, SseBrokerOptions, SseRouterOptions, make_sse_router};

#[derive(Clone)]
struct User {
    id: String,
}

let tokens = Arc::new(JwtUtils::new("a-secret-with-at-least-32-bytes!!!!", JwtOptions::default()));
let channel: ChannelFor<User> = Arc::new(|user: &User| user.id.clone());
let sse: Router = make_sse_router(
    SseBroker::new(SseBrokerOptions::default()),
    tokens,
    JwtUser::<User>::getter(),
    channel,
    SseRouterOptions {
        fallback_user: Some(JwtUser::<User>::soft_getter()),
        ..SseRouterOptions::default()
    },
)
.unwrap();
```

- `POST /sse/ticket` answers `{"ticket": "...", "expires_in": 60}`.
- `GET /sse/stream` with no valid ticket (missing, expired, signed by another
  secret, of another `typ`, without a text `ch`) and no `fallback_user`
  answers `401` with
  `{"detail":"SSE ticket is missing or invalid","code":"UNAUTHORIZED","details":{}}`.
- `fallback_user` is asked only without a ticket: it lets a client that
  sends `Authorization` skip the ticket.
- The channel comes from inside the signed ticket, so the stream route opens
  no database session and the client does not pick its channel.

`JwtUser::getter` needs the `Extension(JwtUserAuth)` on the route, as in
[Authorization](authz.md).

## Different from Python

| Where | Python | Rust |
| --- | --- | --- |
| line break in `event`, `id` or comment | Goes to the wire: `event="a\ndata: x"` injects a `data:` line into the stream. | The comment becomes one `: ` line per line; CR and LF leave `event` and `id`. No value opens a new field. |
| `close` with a full `Block` queue | Waits for the consumer to free a slot; with the client stalled, `close` never returns. | `close` always gets in, as Python's documentation says. |
| repeated response header | `headers={"cache-control": ...}` in lowercase goes out **alongside** `Cache-Control: no-cache`: two headers. | `HeaderMap` is case-insensitive: only `no-cache` stays. |
| `NaN` in the pub/sub envelope | `json.loads` accepts it and the frame goes out as `data: NaN`. | `serde_json` refuses it: `SseDispatchError::InvalidJson`, the message is skipped. |
| `bytes` payload | Decoded as UTF-8. | `SseData` is text or JSON: decode first. |
| async `on_disconnect` | Awaited. | Synchronous callback; for async cleanup, `tokio::spawn` inside it. |
| `SSEBroker`'s `redis=` | A Redis client. | `pubsub: Arc<dyn SsePubSub>`: the `AsyncRedisManager` (`cache` feature) or another bus. |
| `broker` / `tokens` as a per-request factory | Accepted. | The value only (`SseBroker` and `Arc<JwtUtils>` are already shareable). |
| `channel_for` | Defaults to `str(user.id)`. | Required: Rust cannot read an `id` from any `U`. |
| `tag`, `docs_locale` | OpenAPI text of the two routes. | The routes are not in the OpenAPI document. |

## Recap

- `ServerSentEvent::encode` writes Python's bytes, with a control frame that
  has no `data:`.
- `EventStream` is the queue of one connection: heartbeat, a bound with a
  policy and a `close` that always passes.
- `sse_response` sets the headers that keep caches and buffers out of the
  way.
- `SseBroker` delivers per channel; with an `SsePubSub`, across workers.
- `make_sse_router` opens the browser's stream with a one-minute ticket,
  without putting the access token in the URL.
