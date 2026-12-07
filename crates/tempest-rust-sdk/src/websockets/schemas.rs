//! The message envelope of the WebSocket router: Python's `WSEnvelope`.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// The canonical frame the SDK sends — data, heartbeat, hello — so a client
/// dispatches on `type` alone: Python's `WSEnvelope`.
///
/// Serializes as `{"type":...,"data":{...},"request_id":...}`, the compact
/// JSON Starlette's `send_json` writes.
///
/// ```
/// use tempest_rust_sdk::websockets::WsEnvelope;
///
/// let ping = WsEnvelope::new("ping");
/// assert_eq!(ping.to_json(), r#"{"type":"ping","data":{},"request_id":null}"#);
/// ```
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct WsEnvelope {
    /// Event name. `ping` / `pong` are the heartbeat's.
    #[serde(rename = "type")]
    pub kind: String,
    /// Payload; empty when none.
    #[serde(default)]
    pub data: Map<String, Value>,
    /// The HTTP request id this frame relates to, for tracing.
    #[serde(default)]
    pub request_id: Option<String>,
}

impl WsEnvelope {
    /// An envelope of `kind` with no data.
    #[must_use]
    pub fn new(kind: &str) -> Self {
        Self {
            kind: kind.to_owned(),
            ..Self::default()
        }
    }

    /// An envelope of `kind` carrying `data`.
    #[must_use]
    pub fn with_data(kind: &str, data: Map<String, Value>) -> Self {
        Self {
            kind: kind.to_owned(),
            data,
            request_id: None,
        }
    }

    /// The compact JSON text of the frame.
    #[must_use]
    pub fn to_json(&self) -> String {
        serde_json::to_string(self).unwrap_or_default()
    }
}
