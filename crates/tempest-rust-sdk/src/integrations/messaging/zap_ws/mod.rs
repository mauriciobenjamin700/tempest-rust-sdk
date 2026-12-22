//! The frames of the zap-api `WebSocket`: the port of
//! `tempest_fastapi_sdk.integrations.messaging.zap_ws`, without its
//! `ZapStream` connection.
//!
//! The SDK ships no `WebSocket` **client**: it would need a direct dependency.
//! Open the socket at [`DEFAULT_URL`] with the crate of your choice, send
//! [`SocketHeaders`] on the upgrade, write [`ZapStreamClientFrame::to_json`]
//! and read [`ZapStreamServerFrame::parse`].

mod frames;

pub use frames::{
    AckFrame, AckFrameEvent, DEFAULT_URL, ErrorFrame, SendFrame, ServerMessageFrame,
    ServerMessageFramePayload, ServerMessageFramePayloadDirection, SocketHeaders, SubscribeFrame,
    UnsubscribeFrame, ZapStreamClientFrame, ZapStreamFrameError, ZapStreamServerFrame,
};
