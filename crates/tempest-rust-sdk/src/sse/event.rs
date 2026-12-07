//! One SSE frame and its wire format: Python's `ServerSentEvent` and `SSEData`.

use serde_json::Value;

use crate::python::{dumps_ascii, splitlines};

/// The payload of an event: Python's `SSEData`.
///
/// Text goes to the wire as is; every other value is JSON, written as
/// Python's `json.dumps` writes it (`", "` / `": "` separators, non-ASCII
/// escaped). Python also takes `bytes`, decoded as UTF-8: in Rust, decode
/// first and pass the `String`.
#[derive(Debug, Clone, PartialEq)]
pub enum SseData {
    /// Written verbatim, one `data:` line per line.
    Text(String),
    /// Written as Python's `json.dumps(value)`.
    Json(Value),
}

impl Default for SseData {
    fn default() -> Self {
        Self::Text(String::new())
    }
}

impl From<&str> for SseData {
    fn from(value: &str) -> Self {
        Self::Text(value.to_owned())
    }
}

impl From<String> for SseData {
    fn from(value: String) -> Self {
        Self::Text(value)
    }
}

impl From<Value> for SseData {
    fn from(value: Value) -> Self {
        Self::Json(value)
    }
}

impl SseData {
    /// The text the `data:` lines carry.
    #[must_use]
    pub fn payload(&self) -> String {
        match self {
            Self::Text(text) => text.clone(),
            Self::Json(value) => dumps_ascii(value, false),
        }
    }
}

/// A single SSE frame: Python's `ServerSentEvent`.
///
/// ```
/// use serde_json::json;
/// use tempest_rust_sdk::sse::ServerSentEvent;
///
/// let event = ServerSentEvent {
///     event: Some("update".to_owned()),
///     id: Some("7".to_owned()),
///     ..ServerSentEvent::new(json!({"ok": true}))
/// };
/// assert_eq!(event.encode(), "event: update\nid: 7\ndata: {\"ok\": true}\n\n");
/// assert_eq!(ServerSentEvent::comment("keepalive").encode(), ": keepalive\n\n");
/// ```
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ServerSentEvent {
    /// The payload.
    pub data: SseData,
    /// Event name; the browser routes `addEventListener(name, ...)` by it.
    pub event: Option<String>,
    /// The `Last-Event-ID` the browser sends back after a reconnect.
    pub id: Option<String>,
    /// Reconnection delay, in milliseconds, the browser should use.
    pub retry: Option<i64>,
    /// A comment line (`: comment`) written first; useful for heartbeats.
    pub comment: Option<String>,
}

/// `value` without CR and LF, so a field cannot open another field.
fn single_line(value: &str) -> String {
    value.replace(['\r', '\n'], "")
}

impl ServerSentEvent {
    /// An event carrying `data` and nothing else.
    #[must_use]
    pub fn new(data: impl Into<SseData>) -> Self {
        Self {
            data: data.into(),
            ..Self::default()
        }
    }

    /// A comment-only frame, which the browser never surfaces to JavaScript.
    #[must_use]
    pub fn comment(comment: &str) -> Self {
        Self {
            comment: Some(comment.to_owned()),
            ..Self::default()
        }
    }

    /// The frame in wire format, with the blank line that ends it.
    ///
    /// Fields come in Python's order: comment, `event`, `id`, `retry`, then
    /// one `data:` line per line of the payload (split as Python's
    /// `str.splitlines`). A frame with an empty payload and no `event`, but
    /// with a comment, an `id` or a `retry`, is a **control frame** and gets
    /// no `data:` line: that line is what makes the browser dispatch, so a
    /// `: keepalive` heartbeat would otherwise reach `onmessage` as an empty
    /// message.
    ///
    /// Unlike Python, a line break inside `comment` starts another comment
    /// line, and CR / LF are dropped from `event` and `id`, so no value can
    /// inject a field into the stream.
    #[must_use]
    pub fn encode(&self) -> String {
        let mut lines: Vec<String> = Vec::new();
        if let Some(comment) = &self.comment {
            let comment_lines: Vec<&str> = splitlines(comment);
            if comment_lines.is_empty() {
                lines.push(": ".to_owned());
            }
            for line in comment_lines {
                lines.push(format!(": {line}"));
            }
        }
        if let Some(event) = &self.event {
            lines.push(format!("event: {}", single_line(event)));
        }
        if let Some(id) = &self.id {
            lines.push(format!("id: {}", single_line(id)));
        }
        if let Some(retry) = self.retry {
            lines.push(format!("retry: {retry}"));
        }
        let payload: String = self.data.payload();
        let is_control_frame: bool = payload.is_empty()
            && self.event.is_none()
            && (self.comment.is_some() || self.id.is_some() || self.retry.is_some());
        if !is_control_frame {
            let data_lines: Vec<&str> = splitlines(&payload);
            if data_lines.is_empty() {
                lines.push("data: ".to_owned());
            }
            for line in data_lines {
                lines.push(format!("data: {line}"));
            }
        }
        lines.join("\n") + "\n\n"
    }
}
