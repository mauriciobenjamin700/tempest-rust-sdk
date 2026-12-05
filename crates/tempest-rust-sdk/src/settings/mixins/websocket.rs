//! `WebSocketSettings`: heartbeats and limits of the WebSocket router.

use crate::settings::Settings;

/// WebSocket router configuration. Each field reads the variable of the
/// same name in upper case; every value is at least 1.
#[derive(Debug, Clone, PartialEq, Eq, Settings)]
pub struct WebSocketSettings {
    /// `WS_HEARTBEAT_SECONDS`: how often the server sends a
    /// `{"type": "ping"}` frame, so proxies that close idle sockets keep
    /// the connection. Default: `30`.
    #[settings(default = 30, ge = 1)]
    pub ws_heartbeat_seconds: i64,
    /// `WS_HEARTBEAT_TIMEOUT_SECONDS`: the longest wait between a `ping`
    /// and its `pong` before the connection is closed with code `4408`.
    /// Default: `60`.
    #[settings(default = 60, ge = 1)]
    pub ws_heartbeat_timeout_seconds: i64,
    /// `WS_MAX_CONNECTIONS_PER_USER`: connections one user may hold at
    /// once; past it the oldest is closed with code `4429`. Default: `5`.
    #[settings(default = 5, ge = 1)]
    pub ws_max_connections_per_user: i64,
    /// `WS_MAX_MESSAGE_BYTES`: inbound frames larger than this close the
    /// connection with code `1009`. Default: `65536`.
    #[settings(default = 65_536, ge = 1)]
    pub ws_max_message_bytes: i64,
}
