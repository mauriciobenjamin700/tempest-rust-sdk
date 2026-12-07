//! `WebSocket` endpoints: Python's `tempest_fastapi_sdk.websockets`, behind the
//! `websocket` feature (the Python extra's name).
//!
//! [`heartbeat`] keeps any accepted socket honest (pings, a `4408` close
//! for a silent peer, a `1009` close for an oversized frame).
//! [`WebSocketHub`] is the in-process registry with per-user, per-topic
//! and global delivery. [`make_websocket_router`] puts the two behind a
//! bearer check at the handshake; with `auth`,
//! [`make_jwt_bearer_resolver`] checks the token as the HTTP guards do.
//!
//! Built on axum's `ws` feature. The handler gets a [`LiveSocket`] instead
//! of the raw socket: a task owns the socket so the heartbeat runs while
//! the handler is busy.

mod heartbeat;
mod hub;
mod router;
mod schemas;

pub use heartbeat::{
    HEARTBEAT_TIMEOUT_CODE, HeartbeatOptions, LiveSocket, Liveness, MESSAGE_TOO_BIG_CODE,
    WebSocketClosed, WsSender, heartbeat,
};
pub use hub::{EVICTED_CLOSE_CODE, WebSocketConnection, WebSocketHub, WebSocketHubOptions};
pub use router::{
    BearerResolver, NORMAL_CLOSURE_CODE, UNAUTHORIZED_CLOSE_CODE, WebSocketRouterOptions,
    WsHandler, make_websocket_router,
};
#[cfg(feature = "auth")]
pub use router::{JwtBearerResolverOptions, make_jwt_bearer_resolver};
pub use schemas::WsEnvelope;
