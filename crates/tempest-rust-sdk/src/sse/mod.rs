//! Server-Sent Events: Python's `tempest_fastapi_sdk.sse`, behind the `sse`
//! feature.
//!
//! [`ServerSentEvent`] is one frame in wire format, [`EventStream`] the
//! bounded queue feeding one connection (with idle heartbeats), and
//! [`sse_response`] the `text/event-stream` response around any body.
//! [`SseBroker`] fans events out per channel, in this process or across
//! workers through an [`SsePubSub`] bus (with `cache`, the
//! `AsyncRedisManager` is one). With `auth`, [`make_sse_router`]
//! serves an authenticated stream through a short-lived ticket, because the
//! browser `EventSource` cannot send a header.
//!
//! The frames are written by hand rather than by `axum::response::sse`:
//! the bytes follow the Python SDK (field order, line breaks on CR/LF/CRLF only, control
//! frames without `data:`), which axum's `Event` does not.

mod broker;
mod event;
#[cfg(feature = "cache")]
mod redis_pubsub;
#[cfg(feature = "auth")]
mod router;
mod stream;

pub use broker::{
    BROADCAST_CHANNEL, DEFAULT_CHANNEL_PREFIX, MemoryPubSub, PubSubMessage, ReservedChannelError,
    SseBroker, SseBrokerError, SseBrokerOptions, SseDispatchError, SsePubSub,
};
pub use event::{ServerSentEvent, SseData};
#[cfg(feature = "auth")]
pub use router::{
    ChannelFor, DEFAULT_SSE_TICKET_TTL, SSE_CHANNEL_CLAIM, SSE_TICKET_ERROR, SseRouterConfigError,
    SseRouterOptions, SseTicketResponseSchema, make_sse_router,
};
pub use stream::{
    EventStream, EventStreamOptions, HeartbeatEvent, OnDisconnect, OverflowPolicy, PublishOptions,
    SSE_HEADERS, SSE_MEDIA_TYPE, SseResponseOptions, sse_response,
};
