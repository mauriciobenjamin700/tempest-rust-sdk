//! Liveness for any WebSocket: Python's `heartbeat`, `Liveness` and
//! `HEARTBEAT_TIMEOUT_CODE`.

use std::fmt;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use axum::extract::ws::{CloseFrame, Message, Utf8Bytes, WebSocket};
use serde::Serialize;
use serde_json::{Map, Value};
use tokio::sync::mpsc;
use tokio::time::Instant;

use super::schemas::WsEnvelope;
#[cfg(feature = "settings")]
use crate::settings::WebSocketSettings;

/// Close code for a peer silent past the deadline: an application code the
/// client reads as "reconnect".
pub const HEARTBEAT_TIMEOUT_CODE: u16 = 4408;

/// Close code for an inbound frame over `max_message_bytes` (RFC 6455
/// "message too big").
pub const MESSAGE_TOO_BIG_CODE: u16 = 1009;

/// Frames queued towards the socket before a sender waits.
const OUTBOUND_CAPACITY: usize = 64;

/// Inbound frames queued for the handler before the socket stops reading.
const INBOUND_CAPACITY: usize = 32;

/// The keyword arguments of Python's `heartbeat(...)`, with the two
/// `WebSocketSettings` values it reads.
#[derive(Debug, Clone, PartialEq)]
pub struct HeartbeatOptions {
    /// Seconds between pings (`WS_HEARTBEAT_SECONDS`).
    pub interval_seconds: u64,
    /// Silence tolerated before the `4408` close
    /// (`WS_HEARTBEAT_TIMEOUT_SECONDS`).
    pub timeout_seconds: u64,
    /// Close with `1009` on an inbound frame larger than this; `None`
    /// accepts any size.
    pub max_message_bytes: Option<usize>,
    /// The JSON object each ping sends; `None` sends the [`WsEnvelope`]
    /// `ping`.
    pub ping_message: Option<Map<String, Value>>,
}

/// A [`WebSocketSettings`] count as `usize`; the settings already refuse
/// anything under 1.
#[cfg(feature = "settings")]
pub(crate) fn settings_count(value: i64) -> usize {
    usize::try_from(value.unsigned_abs()).unwrap_or(usize::MAX)
}

#[cfg(feature = "settings")]
impl From<&WebSocketSettings> for HeartbeatOptions {
    /// The heartbeat Python's `heartbeat(websocket, settings=...)` runs:
    /// interval, timeout and the frame cap of the settings, the default
    /// ping.
    fn from(settings: &WebSocketSettings) -> Self {
        Self {
            interval_seconds: settings.ws_heartbeat_seconds.unsigned_abs(),
            timeout_seconds: settings.ws_heartbeat_timeout_seconds.unsigned_abs(),
            max_message_bytes: Some(settings_count(settings.ws_max_message_bytes)),
            ping_message: None,
        }
    }
}

impl Default for HeartbeatOptions {
    fn default() -> Self {
        Self {
            interval_seconds: 30,
            timeout_seconds: 60,
            max_message_bytes: None,
            ping_message: None,
        }
    }
}

/// The handle of a socket's liveness: Python's `Liveness`.
#[derive(Debug, Clone)]
pub struct Liveness {
    /// Seconds between pings; announce it so the client calibrates its own
    /// watchdog.
    pub interval_seconds: u64,
    /// Silence tolerated before the close.
    pub timeout_seconds: u64,
    last_seen: Arc<Mutex<Instant>>,
}

impl Liveness {
    fn new(interval_seconds: u64, timeout_seconds: u64) -> Self {
        Self {
            interval_seconds,
            timeout_seconds,
            last_seen: Arc::new(Mutex::new(Instant::now())),
        }
    }

    /// When the last inbound frame arrived (or the socket was wrapped).
    #[must_use]
    pub fn last_seen(&self) -> Instant {
        *self
            .last_seen
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Mark the peer alive now, for proof of life the socket cannot see.
    pub fn touch(&self) {
        *self
            .last_seen
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Instant::now();
    }
}

/// The socket is closed: nothing more can be sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WebSocketClosed;

impl fmt::Display for WebSocketClosed {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("the WebSocket is closed")
    }
}

impl std::error::Error for WebSocketClosed {}

#[derive(Debug)]
enum Outbound {
    Frame(Message),
    Close(u16, String),
}

/// A cloneable handle that sends on a [`LiveSocket`] from anywhere; what
/// the hub keeps per connection.
#[derive(Debug, Clone)]
pub struct WsSender {
    outbound: mpsc::Sender<Outbound>,
}

impl WsSender {
    /// Send a frame, waiting while the socket's queue is full.
    ///
    /// # Errors
    ///
    /// [`WebSocketClosed`] once the socket is gone.
    pub async fn send(&self, message: Message) -> Result<(), WebSocketClosed> {
        self.outbound
            .send(Outbound::Frame(message))
            .await
            .map_err(|_| WebSocketClosed)
    }

    /// Send `value` as a compact JSON text frame (Starlette's `send_json`).
    ///
    /// # Errors
    ///
    /// [`WebSocketClosed`] once the socket is gone.
    pub async fn send_json<T: Serialize + ?Sized>(&self, value: &T) -> Result<(), WebSocketClosed> {
        let text: String = serde_json::to_string(value).map_err(|_| WebSocketClosed)?;
        self.send(Message::Text(Utf8Bytes::from(text))).await
    }

    /// Close the socket with `code` and `reason`.
    ///
    /// # Errors
    ///
    /// [`WebSocketClosed`] when it is already gone.
    pub async fn close(&self, code: u16, reason: &str) -> Result<(), WebSocketClosed> {
        self.outbound
            .send(Outbound::Close(code, reason.to_owned()))
            .await
            .map_err(|_| WebSocketClosed)
    }

    /// Whether the socket is gone.
    #[must_use]
    pub fn is_closed(&self) -> bool {
        self.outbound.is_closed()
    }
}

/// An accepted socket kept honest by a heartbeat: what Python's
/// `heartbeat(ws, ...)` block makes of the socket.
///
/// A task owns the socket: it pings every `interval_seconds` and, at a
/// beat that finds more than `timeout_seconds` of silence, closes with
/// [`HEARTBEAT_TIMEOUT_CODE`] instead. The silence is measured at the
/// beat's scheduled instant, so a late timer never moves the close a beat
/// earlier: with the defaults (30 / 60) a peer that never speaks is closed
/// at the third beat. It also closes closes with [`MESSAGE_TOO_BIG_CODE`] on an oversized frame, and
/// swallows the client's `{"type": "pong"}` replies. **Any** text or binary
/// frame counts as proof of life. Protocol-level ping / pong frames are
/// neither delivered nor counted, as the ASGI server never shows them.
pub struct LiveSocket {
    sender: WsSender,
    inbound: mpsc::Receiver<Message>,
    liveness: Liveness,
}

impl fmt::Debug for LiveSocket {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("LiveSocket")
            .field("liveness", &self.liveness)
            .finish_non_exhaustive()
    }
}

impl LiveSocket {
    /// The next text or binary frame; `None` once the peer is gone or the
    /// socket was closed (Python raises `WebSocketDisconnect`).
    pub async fn recv(&mut self) -> Option<Message> {
        self.inbound.recv().await
    }

    /// The handle that sends on this socket.
    #[must_use]
    pub fn sender(&self) -> WsSender {
        self.sender.clone()
    }

    /// The liveness handle.
    #[must_use]
    pub fn liveness(&self) -> &Liveness {
        &self.liveness
    }

    /// See [`WsSender::send`].
    ///
    /// # Errors
    ///
    /// [`WebSocketClosed`] once the socket is gone.
    pub async fn send(&self, message: Message) -> Result<(), WebSocketClosed> {
        self.sender.send(message).await
    }

    /// See [`WsSender::send_json`].
    ///
    /// # Errors
    ///
    /// [`WebSocketClosed`] once the socket is gone.
    pub async fn send_json<T: Serialize + ?Sized>(&self, value: &T) -> Result<(), WebSocketClosed> {
        self.sender.send_json(value).await
    }

    /// See [`WsSender::close`].
    ///
    /// # Errors
    ///
    /// [`WebSocketClosed`] when it is already gone.
    pub async fn close(&self, code: u16, reason: &str) -> Result<(), WebSocketClosed> {
        self.sender.close(code, reason).await
    }
}

/// Whether `text` is the client's heartbeat reply: a JSON object whose
/// `type` is `"pong"`.
fn is_pong(text: &str) -> bool {
    serde_json::from_str::<Value>(text)
        .ok()
        .is_some_and(|value| value.get("type").and_then(Value::as_str) == Some("pong"))
}

fn close_message(code: u16, reason: String) -> Message {
    Message::Close(Some(CloseFrame {
        code,
        reason: Utf8Bytes::from(reason),
    }))
}

/// Wrap an accepted socket with a heartbeat: Python's `heartbeat(ws, ...)`.
///
/// The returned [`LiveSocket`] replaces the socket: read and write through
/// it. Dropping it (and every [`WsSender`]) ends the task, which drops the
/// socket.
#[must_use]
pub fn heartbeat(socket: WebSocket, options: HeartbeatOptions) -> LiveSocket {
    let liveness: Liveness = Liveness::new(options.interval_seconds, options.timeout_seconds);
    let (outbound_sender, outbound) = mpsc::channel(OUTBOUND_CAPACITY);
    let (inbound_sender, inbound) = mpsc::channel(INBOUND_CAPACITY);
    tokio::spawn(drive(
        socket,
        outbound,
        inbound_sender,
        liveness.clone(),
        options,
    ));
    LiveSocket {
        sender: WsSender {
            outbound: outbound_sender,
        },
        inbound,
        liveness,
    }
}

fn frame_size(message: &Message) -> usize {
    match message {
        Message::Text(text) => text.as_str().len(),
        Message::Binary(bytes) => bytes.len(),
        _ => 0,
    }
}

async fn drive(
    mut socket: WebSocket,
    mut outbound: mpsc::Receiver<Outbound>,
    inbound: mpsc::Sender<Message>,
    liveness: Liveness,
    options: HeartbeatOptions,
) {
    let interval: Duration = Duration::from_secs(options.interval_seconds);
    let timeout: Duration = Duration::from_secs(options.timeout_seconds);
    let mut next_beat: Instant = liveness.last_seen() + interval;
    let mut pending: Option<Message> = None;
    let mut beating: bool = true;
    loop {
        tokio::select! {
            biased;
            command = outbound.recv() => match command {
                Some(Outbound::Frame(message)) => {
                    if socket.send(message).await.is_err() {
                        return;
                    }
                }
                Some(Outbound::Close(code, reason)) => {
                    let _ = socket.send(close_message(code, reason)).await;
                    return;
                }
                None => return,
            },
            permit = inbound.reserve(), if pending.is_some() => match permit {
                Ok(permit) => {
                    if let Some(message) = pending.take() {
                        permit.send(message);
                    }
                }
                Err(_) => pending = None,
            },
            incoming = socket.recv(), if pending.is_none() => {
                let message: Message = match incoming {
                    Some(Ok(message)) => message,
                    Some(Err(_)) | None => return,
                };
                match message {
                    Message::Text(_) | Message::Binary(_) => {
                        if options
                            .max_message_bytes
                            .is_some_and(|limit| frame_size(&message) > limit)
                        {
                            let _ = socket
                                .send(close_message(MESSAGE_TOO_BIG_CODE, String::new()))
                                .await;
                            return;
                        }
                        liveness.touch();
                        if let Message::Text(text) = &message
                            && is_pong(text.as_str())
                        {
                            continue;
                        }
                        pending = Some(message);
                    }
                    Message::Ping(_) | Message::Pong(_) => {}
                    Message::Close(_) => return,
                }
            },
            () = tokio::time::sleep_until(next_beat), if beating => {
                let scheduled: Instant = next_beat;
                next_beat += interval;
                if scheduled.saturating_duration_since(liveness.last_seen()) > timeout {
                    let _ = socket
                        .send(close_message(HEARTBEAT_TIMEOUT_CODE, String::new()))
                        .await;
                    return;
                }
                let ping: Value = options.ping_message.clone().map_or_else(
                    || serde_json::to_value(WsEnvelope::new("ping")).unwrap_or_default(),
                    Value::Object,
                );
                let text: String = serde_json::to_string(&ping).unwrap_or_default();
                if socket.send(Message::Text(Utf8Bytes::from(text))).await.is_err() {
                    beating = false;
                }
            },
        }
    }
}
