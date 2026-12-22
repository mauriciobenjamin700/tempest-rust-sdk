//! Why a [`ZapStream`](super::ZapStream) failed, with the messages of Python's
//! `websockets`.

use std::fmt;

use super::ZapStreamFrameError;
use crate::integrations::messaging::wire::describe;
use crate::schemas::ValidateError;

/// The close codes of a connection that ended well.
const OK_CLOSE_CODES: [u16; 3] = [1000, 1001, 1005];

/// A close frame, sent or received.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ZapStreamCloseFrame {
    /// The close code; `1005` when the frame carried none.
    pub code: u16,
    /// The reason, often empty.
    pub reason: String,
}

impl ZapStreamCloseFrame {
    /// What the code means.
    const fn explanation(&self) -> &'static str {
        match self.code {
            1000 => "OK",
            1001 => "going away",
            1002 => "protocol error",
            1003 => "unsupported data",
            1005 => "no status received [internal]",
            1006 => "abnormal closure [internal]",
            1007 => "invalid frame payload data",
            1008 => "policy violation",
            1009 => "message too big",
            1010 => "mandatory extension",
            1011 => "internal error",
            1012 => "service restart",
            1013 => "try again later",
            1014 => "bad gateway",
            1015 => "TLS handshake failure [internal]",
            3000..=3999 => "registered",
            4000..=4999 => "private use",
            _ => "unknown",
        }
    }
}

impl fmt::Display for ZapStreamCloseFrame {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{} ({})", self.code, self.explanation())?;
        if self.reason.is_empty() {
            Ok(())
        } else {
            write!(formatter, " {}", self.reason)
        }
    }
}

/// How the connection ended: Python's `ConnectionClosed`. No frame on either
/// side means the network dropped it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ZapStreamClosed {
    /// The close frame of the gateway.
    pub received: Option<ZapStreamCloseFrame>,
    /// The close frame of this side.
    pub sent: Option<ZapStreamCloseFrame>,
    /// With both frames, whether the gateway's came first.
    pub received_first: bool,
}

impl ZapStreamClosed {
    /// Whether the connection ended well: Python's `ConnectionClosedOK`. Both
    /// sides closed it, with `1000`, `1001` or no code.
    #[must_use]
    pub fn is_ok(&self) -> bool {
        [&self.received, &self.sent].into_iter().all(|frame| {
            frame
                .as_ref()
                .is_some_and(|frame| OK_CLOSE_CODES.contains(&frame.code))
        })
    }
}

impl fmt::Display for ZapStreamClosed {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match (&self.received, &self.sent) {
            (None, None) => formatter.write_str("no close frame received or sent"),
            (None, Some(sent)) => write!(formatter, "sent {sent}; no close frame received"),
            (Some(received), None) => {
                write!(formatter, "received {received}; no close frame sent")
            }
            (Some(received), Some(sent)) if self.received_first => {
                write!(formatter, "received {received}; then sent {sent}")
            }
            (Some(received), Some(sent)) => {
                write!(formatter, "sent {sent}; then received {received}")
            }
        }
    }
}

/// Why a [`ZapStream`](super::ZapStream) failed. The Python exception each
/// variant stands for is in its documentation. None carries the API key or the
/// URL.
#[derive(Debug)]
#[non_exhaustive]
pub enum ZapStreamError {
    /// The URL or a header cannot be used: `InvalidURI`.
    Config(String),
    /// No connection, or no HTTP answer to the upgrade: `OSError` and
    /// `InvalidMessage`.
    Connect(reqwest::Error),
    /// The gateway did not answer the upgrade in 10 seconds: `TimeoutError`.
    Timeout,
    /// The gateway answered the upgrade with another status: `InvalidStatus`.
    /// `401` is a refused key. A redirect also ends here, never followed.
    Status(u16),
    /// The gateway answered `101` with a wrong handshake: `InvalidHandshake`.
    Handshake(String),
    /// A frame to send breaks a constraint of the document:
    /// `ValidationError`. Nothing was sent.
    Invalid(ValidateError),
    /// A frame received could not be read. The connection is still open.
    Frame(ZapStreamFrameError),
    /// The connection ended: `ConnectionClosed`.
    Closed(ZapStreamClosed),
}

impl fmt::Display for ZapStreamError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Config(message) | Self::Handshake(message) => formatter.write_str(message),
            Self::Connect(error) => error.fmt(formatter),
            Self::Timeout => formatter.write_str("timed out during opening handshake"),
            Self::Status(status) => {
                write!(
                    formatter,
                    "server rejected WebSocket connection: HTTP {status}"
                )
            }
            Self::Invalid(error) => formatter.write_str(&describe(error)),
            Self::Frame(error) => error.fmt(formatter),
            Self::Closed(closed) => closed.fmt(formatter),
        }
    }
}

impl std::error::Error for ZapStreamError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Connect(error) => Some(error),
            Self::Frame(error) => Some(error),
            _ => None,
        }
    }
}

impl From<ZapStreamFrameError> for ZapStreamError {
    fn from(error: ZapStreamFrameError) -> Self {
        Self::Frame(error)
    }
}

impl From<ValidateError> for ZapStreamError {
    fn from(error: ValidateError) -> Self {
        Self::Invalid(error)
    }
}
