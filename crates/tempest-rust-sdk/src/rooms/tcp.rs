//! Game rooms over raw TCP, for a client that does not speak WebSocket:
//! Python's `rooms/tcp.py`.
//!
//! Same protocol as every other transport, framed for a byte stream,
//! because a stream has no message boundaries:
//!
//! ```text
//! [u32 length, big-endian][u8 kind][payload: length bytes]
//! ```
//!
//! `kind` [`FRAME_JSON`] (`0`) carries a UTF-8 JSON control message;
//! [`FRAME_BINARY`] (`1`) a binary relay frame, `[u8 slot][payload]`.
//! `length` counts the payload only.
//!
//! The server pings with `{"type": "ping"}` every `heartbeat_seconds`; any
//! inbound frame proves the client alive (a `{"type": "pong"}` is
//! swallowed), and a client silent for `heartbeat_timeout_seconds` is
//! closed without a word. A raw stream has no close code, so a connection
//! the server ends on purpose (one whose player resumed elsewhere) first
//! gets `{"type": "close", "code": 4409, "reason": "replaced"}`. Sockets get
//! `TCP_NODELAY`. There is no TLS: put it behind a TCP proxy that
//! terminates TLS, or use it on a network you trust.

use std::fmt;
use std::io;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use serde_json::Value;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use tokio::net::tcp::OwnedWriteHalf;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;

use super::errors::{RoomError, RoomErrorKind};
use super::model::{RoomPeer, RoomPeerFuture};
use super::registry::RoomRegistry;
use super::session::{RoomSession, hello_message, ping_message};
use crate::python::dumps_compact;

/// Bytes of the frame header: `[u32 payload length][u8 kind]`, big-endian.
/// Python's `FRAME_HEADER` is the `struct.Struct("!IB")` of this size.
pub const FRAME_HEADER_SIZE: usize = 5;

/// Frame kind of a UTF-8 JSON control message.
pub const FRAME_JSON: u8 = 0;

/// Frame kind of a binary relay frame.
pub const FRAME_BINARY: u8 = 1;

/// Largest payload [`serve_game_rooms_tcp`] accepts by default.
pub const DEFAULT_MAX_FRAME_BYTES: u32 = 65_536;

/// Frames queued for one connection before a sender waits.
const OUTBOUND_CAPACITY: usize = 256;

/// A frame announced a payload above the server's limit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrameTooLargeError {
    /// The announced payload length.
    pub length: u32,
    /// The limit.
    pub max_frame_bytes: u32,
}

impl fmt::Display for FrameTooLargeError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "frame of {} bytes over {}",
            self.length, self.max_frame_bytes
        )
    }
}

impl std::error::Error for FrameTooLargeError {}

/// Why [`read_frame`] returned no frame.
#[derive(Debug)]
pub enum ReadFrameError {
    /// The stream ended (`UnexpectedEof`, mid-frame or between frames) or
    /// failed.
    Io(io::Error),
    /// The header announced more than the limit; nothing more was read.
    TooLarge(FrameTooLargeError),
}

impl fmt::Display for ReadFrameError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) => error.fmt(formatter),
            Self::TooLarge(error) => error.fmt(formatter),
        }
    }
}

impl std::error::Error for ReadFrameError {}

/// Frame one message: `header + payload`.
///
/// # Panics
///
/// When `payload` is 4 GiB or more, which no length field can carry.
#[must_use]
pub fn encode_frame(kind: u8, payload: &[u8]) -> Vec<u8> {
    let length: u32 = u32::try_from(payload.len()).expect("a frame payload fits in a u32 length");
    let mut frame: Vec<u8> = Vec::with_capacity(FRAME_HEADER_SIZE + payload.len());
    frame.extend_from_slice(&length.to_be_bytes());
    frame.push(kind);
    frame.extend_from_slice(payload);
    frame
}

/// Read one frame: `(kind, payload)`.
///
/// # Errors
///
/// [`ReadFrameError::Io`] when the stream ends or fails;
/// [`ReadFrameError::TooLarge`] when the header announces more than
/// `max_frame_bytes`.
pub async fn read_frame<R: AsyncRead + Unpin>(
    reader: &mut R,
    max_frame_bytes: u32,
) -> Result<(u8, Vec<u8>), ReadFrameError> {
    let mut header: [u8; FRAME_HEADER_SIZE] = [0; FRAME_HEADER_SIZE];
    reader
        .read_exact(&mut header)
        .await
        .map_err(ReadFrameError::Io)?;
    let length: u32 = u32::from_be_bytes([header[0], header[1], header[2], header[3]]);
    if length > max_frame_bytes {
        return Err(ReadFrameError::TooLarge(FrameTooLargeError {
            length,
            max_frame_bytes,
        }));
    }
    let mut payload: Vec<u8> = vec![0; length as usize];
    reader
        .read_exact(&mut payload)
        .await
        .map_err(ReadFrameError::Io)?;
    Ok((header[4], payload))
}

enum Outbound {
    Frame(Vec<u8>),
    Close,
}

/// A [`RoomPeer`] over a TCP stream.
///
/// Frames go through a queue drained by the connection's writer task, so a
/// frame is written whole, never interleaved with another.
pub struct TcpRoomPeer {
    outbound: mpsc::Sender<Outbound>,
}

impl fmt::Debug for TcpRoomPeer {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("TcpRoomPeer")
            .field("closed", &self.outbound.is_closed())
            .finish()
    }
}

impl TcpRoomPeer {
    async fn push(&self, item: Outbound) -> Result<(), super::model::RoomPeerError> {
        self.outbound
            .send(item)
            .await
            .map_err(|_| Box::new(io::Error::from(io::ErrorKind::BrokenPipe)).into())
    }
}

impl RoomPeer for TcpRoomPeer {
    fn send_json(&self, message: Value) -> RoomPeerFuture<'_> {
        Box::pin(async move {
            let payload: String = dumps_compact(&message, true);
            self.push(Outbound::Frame(encode_frame(
                FRAME_JSON,
                payload.as_bytes(),
            )))
            .await
        })
    }

    fn send_bytes(&self, data: Vec<u8>) -> RoomPeerFuture<'_> {
        Box::pin(async move {
            self.push(Outbound::Frame(encode_frame(FRAME_BINARY, &data)))
                .await
        })
    }

    /// Say why with `{"type": "close", "code": code, "reason": reason}`,
    /// because a raw stream has no close code of its own, then close.
    fn close(&self, code: u16, reason: String) -> RoomPeerFuture<'_> {
        Box::pin(async move {
            let _ = self
                .send_json(serde_json::json!({"type": "close", "code": code, "reason": reason}))
                .await;
            self.push(Outbound::Close).await
        })
    }
}

async fn write_frames(
    mut writer: OwnedWriteHalf,
    mut outbound: mpsc::Receiver<Outbound>,
    closed: watch::Sender<bool>,
) {
    while let Some(item) = outbound.recv().await {
        match item {
            Outbound::Frame(frame) => {
                if writer.write_all(&frame).await.is_err() {
                    break;
                }
            }
            Outbound::Close => break,
        }
    }
    outbound.close();
    let _ = writer.shutdown().await;
    let _ = closed.send(true);
}

/// The optional arguments of [`serve_game_rooms_tcp`].
#[derive(Debug, Clone, PartialEq)]
pub struct TcpRoomServerOptions {
    /// Interface to bind; `"0.0.0.0"` to accept phones on the network.
    pub host: String,
    /// TCP port; `0` picks a free one (read it from
    /// [`TcpRoomServer::local_addr`]).
    pub port: u16,
    /// How often the server pings.
    pub heartbeat_seconds: f64,
    /// Silence tolerated before closing.
    pub heartbeat_timeout_seconds: f64,
    /// Largest payload accepted; a larger header closes the connection.
    pub max_frame_bytes: u32,
}

impl Default for TcpRoomServerOptions {
    fn default() -> Self {
        Self {
            host: "127.0.0.1".to_owned(),
            port: 47_200,
            heartbeat_seconds: 15.0,
            heartbeat_timeout_seconds: 45.0,
            max_frame_bytes: DEFAULT_MAX_FRAME_BYTES,
        }
    }
}

/// Why [`serve_game_rooms_tcp`] did not start.
#[derive(Debug)]
pub enum ServeGameRoomsError {
    /// `heartbeat_timeout_seconds` is not above `heartbeat_seconds` (or a
    /// value is not a finite positive number of seconds).
    Heartbeat,
    /// The listener could not bind.
    Io(io::Error),
}

impl fmt::Display for ServeGameRoomsError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Heartbeat => {
                formatter.write_str("heartbeat_timeout_seconds must exceed heartbeat_seconds")
            }
            Self::Io(error) => error.fmt(formatter),
        }
    }
}

impl std::error::Error for ServeGameRoomsError {}

/// A listening TCP game room server. [`close`](Self::close) (or drop) stops
/// accepting; open connections keep running until they end.
#[derive(Debug)]
pub struct TcpRoomServer {
    local_addr: SocketAddr,
    accept: JoinHandle<()>,
}

impl TcpRoomServer {
    /// The bound address, with the port the OS picked for `port: 0`.
    #[must_use]
    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    /// Stop accepting connections.
    pub fn close(&self) {
        self.accept.abort();
    }
}

impl Drop for TcpRoomServer {
    fn drop(&mut self) {
        self.accept.abort();
    }
}

#[derive(Clone, Copy)]
struct Timing {
    heartbeat: Duration,
    heartbeat_seconds: f64,
    timeout: Duration,
    max_frame_bytes: u32,
}

/// Start a TCP game room server.
///
/// Share `registry` with another transport to put its players in the same
/// rooms.
///
/// # Errors
///
/// [`ServeGameRoomsError::Heartbeat`] when the timeout is not above the
/// heartbeat interval; [`ServeGameRoomsError::Io`] when the address does
/// not bind.
pub async fn serve_game_rooms_tcp(
    registry: RoomRegistry,
    options: TcpRoomServerOptions,
) -> Result<TcpRoomServer, ServeGameRoomsError> {
    if options.heartbeat_timeout_seconds <= options.heartbeat_seconds {
        return Err(ServeGameRoomsError::Heartbeat);
    }
    let heartbeat: Duration = Duration::try_from_secs_f64(options.heartbeat_seconds)
        .map_err(|_| ServeGameRoomsError::Heartbeat)?;
    let timeout: Duration = Duration::try_from_secs_f64(options.heartbeat_timeout_seconds)
        .map_err(|_| ServeGameRoomsError::Heartbeat)?;
    if heartbeat.is_zero() {
        return Err(ServeGameRoomsError::Heartbeat);
    }
    let timing: Timing = Timing {
        heartbeat,
        heartbeat_seconds: options.heartbeat_seconds,
        timeout,
        max_frame_bytes: options.max_frame_bytes,
    };
    let listener: TcpListener = TcpListener::bind((options.host.as_str(), options.port))
        .await
        .map_err(ServeGameRoomsError::Io)?;
    let local_addr: SocketAddr = listener.local_addr().map_err(ServeGameRoomsError::Io)?;
    let accept: JoinHandle<()> = tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                continue;
            };
            tokio::spawn(serve_connection(registry.clone(), stream, timing));
        }
    });
    Ok(TcpRoomServer { local_addr, accept })
}

async fn serve_connection(registry: RoomRegistry, stream: TcpStream, timing: Timing) {
    let _ = stream.set_nodelay(true);
    let (mut reader, writer) = stream.into_split();
    let (sender, receiver) = mpsc::channel(OUTBOUND_CAPACITY);
    let (closed, mut is_closed) = watch::channel(false);
    let writer_task: JoinHandle<()> = tokio::spawn(write_frames(writer, receiver, closed));
    let tcp_peer: Arc<TcpRoomPeer> = Arc::new(TcpRoomPeer { outbound: sender });
    let peer: Arc<dyn RoomPeer> = Arc::clone(&tcp_peer) as Arc<dyn RoomPeer>;
    let mut session: RoomSession = RoomSession::new(registry.clone(), Arc::clone(&peer), None);
    let pinger_peer: Arc<dyn RoomPeer> = Arc::clone(&peer);
    let pinger: JoinHandle<()> = tokio::spawn(async move {
        loop {
            tokio::time::sleep(timing.heartbeat).await;
            if pinger_peer.send_json(ping_message()).await.is_err() {
                return;
            }
        }
    });
    let _ = peer
        .send_json(hello_message(&registry, timing.heartbeat_seconds))
        .await;
    loop {
        let read = tokio::select! {
            _ = is_closed.wait_for(|closed| *closed) => break,
            read = tokio::time::timeout(timing.timeout, read_frame(&mut reader, timing.max_frame_bytes)) => read,
        };
        match read {
            Ok(Ok((kind, payload))) => dispatch(&mut session, kind, payload).await,
            Ok(Err(ReadFrameError::TooLarge(error))) => {
                tracing::info!(target: "tempest.rooms", "closing TCP room connection: {error}");
                break;
            }
            Ok(Err(ReadFrameError::Io(_))) | Err(_) => break,
        }
    }
    pinger.abort();
    session.close().await;
    let _ = tcp_peer.push(Outbound::Close).await;
    let _ = writer_task.await;
}

async fn dispatch(session: &mut RoomSession, kind: u8, payload: Vec<u8>) {
    if kind == FRAME_BINARY {
        return session.handle_binary(&payload).await;
    }
    if kind != FRAME_JSON {
        return session
            .refuse(
                &RoomError::new(
                    RoomErrorKind::BadRequest,
                    format!("unknown frame kind {kind}"),
                ),
                None,
            )
            .await;
    }
    let message: Option<Value> = String::from_utf8(payload)
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok());
    let Some(message) = message else {
        return session
            .refuse(
                &RoomError::new(RoomErrorKind::BadRequest, "frame is not UTF-8 JSON"),
                None,
            )
            .await;
    };
    if message.get("type").and_then(Value::as_str) == Some("pong") {
        return;
    }
    session.handle_json(message).await;
}
