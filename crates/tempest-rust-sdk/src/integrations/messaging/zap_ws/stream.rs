//! [`ZapStream`], the connection.

use std::fmt;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use reqwest::Url;
use tokio::sync::{Mutex, mpsc, oneshot};
use tokio::task::JoinHandle;
use tokio_tungstenite::tungstenite::Bytes;

use super::driver::{Outgoing, Timing, spawn};
use super::handshake::upgrade;
use super::{
    DEFAULT_URL, ZapStreamClientFrame, ZapStreamClosed, ZapStreamError, ZapStreamServerFrame,
};

/// How long the TCP connection, the TLS and the upgrade may take together.
const OPEN_TIMEOUT: Duration = Duration::from_secs(10);

/// The arguments of [`ZapStream::connect`]. `Debug` hides the key, the header
/// values, and the credentials and query of the URL.
#[derive(Clone)]
pub struct ZapStreamOptions {
    /// The `ws://` or `wss://` URL. Default [`DEFAULT_URL`].
    pub url: String,
    /// Sent as the `x-api-key` header on the upgrade.
    pub x_api_key: String,
    /// Headers sent on the upgrade next to the key. One named `x-api-key`
    /// replaces it; the ones of the handshake are refused.
    pub extra_headers: Vec<(String, String)>,
}

impl ZapStreamOptions {
    /// The options for the gateway of this machine.
    #[must_use]
    pub fn new(x_api_key: &str) -> Self {
        Self {
            url: DEFAULT_URL.to_owned(),
            x_api_key: x_api_key.to_owned(),
            extra_headers: Vec::new(),
        }
    }
}

impl fmt::Debug for ZapStreamOptions {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let names: Vec<&str> = self
            .extra_headers
            .iter()
            .map(|(name, _)| name.as_str())
            .collect();
        formatter
            .debug_struct("ZapStreamOptions")
            .field("url", &public_url(&self.url))
            .field("x_api_key", &"***")
            .field("extra_headers", &names)
            .finish()
    }
}

/// `url` without credentials and query.
fn public_url(url: &str) -> String {
    let Ok(parsed) = Url::parse(url) else {
        return "<invalid>".to_owned();
    };
    let host: &str = parsed.host_str().unwrap_or_default();
    let port: String = parsed
        .port()
        .map(|port| format!(":{port}"))
        .unwrap_or_default();
    format!("{}://{host}{port}{}", parsed.scheme(), parsed.path())
}

/// The frames received, and whether [`ZapStream::next`] already reported the
/// end.
struct Incoming {
    frames: mpsc::Receiver<Bytes>,
    ended: bool,
}

/// One connection to the `WebSocket` of the zap-api: the port of `ZapStream`.
///
/// [`connect`](Self::connect) is Python's `async with`: a stream that is not
/// connected does not exist. A room is a concept of the frames, so one
/// connection follows as many as needed.
///
/// A task of the runtime owns the socket. It answers pings, sends one every 20
/// seconds and closes with `1011` when no pong comes back in another 20. It
/// keeps up to 16 frames; past that it stops reading until one is taken, so a
/// consumer that stalls for longer than the keepalive loses the connection, as
/// in Python. A message above 1 MiB closes it with `1009`.
///
/// It does not reconnect: after the end, connect again and send the
/// subscriptions again.
///
/// Every method but [`close`](Self::close) takes `&self`, so one task can send
/// while another receives. Dropping the stream closes the connection in the
/// background, with the same handshake as `close`.
pub struct ZapStream {
    outgoing: mpsc::Sender<Outgoing>,
    incoming: Mutex<Incoming>,
    closed: Arc<OnceLock<ZapStreamClosed>>,
    driver: JoinHandle<()>,
    url: String,
}

impl fmt::Debug for ZapStream {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ZapStream")
            .field("url", &self.url)
            .field("closed", &self.closed.get())
            .finish_non_exhaustive()
    }
}

impl ZapStream {
    /// Open the connection, in at most 10 seconds.
    ///
    /// A redirect is never followed, so the key only reaches the host of the
    /// URL. Over `ws://` it travels in clear text: use `wss://` outside a
    /// trusted network.
    ///
    /// # Errors
    ///
    /// [`ZapStreamError::Config`] for a URL or a header that cannot be used,
    /// [`ZapStreamError::Connect`] and [`ZapStreamError::Timeout`] when the
    /// gateway does not answer, and [`ZapStreamError::Status`] or
    /// [`ZapStreamError::Handshake`] when it refuses.
    pub async fn connect(options: ZapStreamOptions) -> Result<Self, ZapStreamError> {
        let connection = tokio::time::timeout(OPEN_TIMEOUT, upgrade(&options))
            .await
            .map_err(|_| ZapStreamError::Timeout)??;
        let link = spawn(connection, Timing::default()).await;
        Ok(Self {
            outgoing: link.outgoing,
            incoming: Mutex::new(Incoming {
                frames: link.incoming,
                ended: false,
            }),
            closed: link.closed,
            driver: link.driver,
            url: public_url(&options.url),
        })
    }

    /// Put one frame on the wire, waiting until the socket takes it.
    ///
    /// The gateway answers with an [`Ack`](ZapStreamServerFrame::Ack) or an
    /// [`Error`](ZapStreamServerFrame::Error) among the frames received. A
    /// call cancelled halfway may or may not have sent the frame.
    ///
    /// # Errors
    ///
    /// [`ZapStreamError::Invalid`] when the frame breaks a constraint of the
    /// document, and [`ZapStreamError::Closed`] when the connection ended.
    pub async fn send(&self, frame: &ZapStreamClientFrame) -> Result<(), ZapStreamError> {
        let text: String = frame.to_json()?;
        let (written, wait) = oneshot::channel();
        self.outgoing
            .send(Outgoing { text, written })
            .await
            .map_err(|_| self.closed_error())?;
        wait.await.map_err(|_| self.closed_error())
    }

    /// Read the next frame the gateway sends. Cancelling it loses nothing.
    ///
    /// # Errors
    ///
    /// [`ZapStreamError::Frame`] when the frame cannot be read, with the
    /// connection still open, and [`ZapStreamError::Closed`] once it ended,
    /// even when it ended well.
    pub async fn receive(&self) -> Result<ZapStreamServerFrame, ZapStreamError> {
        let frame: Option<Bytes> = self.incoming.lock().await.frames.recv().await;
        self.read(frame)
    }

    /// The next frame, or `None` once the connection ended: Python's
    /// `async for`. Cancelling it loses nothing.
    ///
    /// An end with [`is_ok`](ZapStreamClosed::is_ok) is just `None`. Any other
    /// is one [`ZapStreamError::Closed`], then `None`, so a loop that skips
    /// errors still ends. A frame that cannot be read is a
    /// [`ZapStreamError::Frame`], and the next call goes on.
    pub async fn next(&self) -> Option<Result<ZapStreamServerFrame, ZapStreamError>> {
        let mut incoming = self.incoming.lock().await;
        let frame: Option<Bytes> = incoming.frames.recv().await;
        if frame.is_none() && (incoming.ended || self.how_closed().is_ok()) {
            return None;
        }
        incoming.ended = frame.is_none();
        Some(self.read(frame))
    }

    /// Close the connection with `1000` and wait for the gateway to close its
    /// side, at most 10 seconds. The frames not received yet are lost.
    pub async fn close(self) {
        let Self {
            outgoing,
            incoming,
            driver,
            ..
        } = self;
        drop((outgoing, incoming));
        let _ = driver.await;
    }

    /// Parse a frame, or say why there is none.
    fn read(&self, frame: Option<Bytes>) -> Result<ZapStreamServerFrame, ZapStreamError> {
        let frame: Bytes = frame.ok_or_else(|| self.closed_error())?;
        Ok(ZapStreamServerFrame::parse_bytes(&frame)?)
    }

    /// How the connection ended. A runtime shut down leaves no record.
    fn how_closed(&self) -> ZapStreamClosed {
        self.closed.get().cloned().unwrap_or_default()
    }

    /// The error of a connection that ended.
    fn closed_error(&self) -> ZapStreamError {
        ZapStreamError::Closed(self.how_closed())
    }
}
