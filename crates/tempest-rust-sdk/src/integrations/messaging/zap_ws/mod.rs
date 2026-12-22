//! The `WebSocket` of the zap-api: the port of
//! `tempest_fastapi_sdk.integrations.messaging.zap_ws`.
//!
//! The frames need the `http` feature alone. [`ZapStream`], the connection,
//! also needs `websocket`, the name of the extra Python asks for.
//!
//! To use another `WebSocket` crate, open the socket at [`DEFAULT_URL`], send
//! [`SocketHeaders`] on the upgrade, write [`ZapStreamClientFrame::to_json`]
//! and read [`ZapStreamServerFrame::parse`].

#[cfg(feature = "websocket")]
mod driver;
#[cfg(feature = "websocket")]
mod error;
mod frames;
#[cfg(feature = "websocket")]
mod handshake;
#[cfg(feature = "websocket")]
mod stream;

#[cfg(feature = "websocket")]
pub use error::{ZapStreamCloseFrame, ZapStreamClosed, ZapStreamError};
pub use frames::{
    AckFrame, AckFrameEvent, DEFAULT_URL, ErrorFrame, SendFrame, ServerMessageFrame,
    ServerMessageFramePayload, ServerMessageFramePayloadDirection, SocketHeaders, SubscribeFrame,
    UnsubscribeFrame, ZapStreamClientFrame, ZapStreamFrameError, ZapStreamServerFrame,
};
#[cfg(feature = "websocket")]
pub use stream::{ZapStream, ZapStreamOptions};
