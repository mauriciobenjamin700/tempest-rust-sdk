//! The task that owns the socket of a [`ZapStream`](super::ZapStream): what
//! `websockets` does in the background, with its defaults.

use std::future::poll_fn;
use std::pin::Pin;
use std::sync::{Arc, OnceLock};
use std::task::{Context, Poll};
use std::time::Duration;

use futures_util::{Sink, Stream};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;
use tokio::time::{Instant, Sleep, sleep, timeout};
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::error::ProtocolError;
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;
use tokio_tungstenite::tungstenite::protocol::{CloseFrame, Role, WebSocketConfig};
use tokio_tungstenite::tungstenite::{Bytes, Error, Message};

use super::{ZapStreamCloseFrame, ZapStreamClosed};

/// The largest message accepted, whole or in fragments.
const MAX_SIZE: usize = 1 << 20;

/// How many messages wait for the consumer before the socket stops being read.
const MAX_QUEUE: usize = 16;

/// The clocks of a connection.
#[derive(Clone, Copy)]
pub(super) struct Timing {
    /// Between two keepalive pings.
    pub(super) ping_interval: Duration,
    /// How long a pong may take.
    pub(super) ping_timeout: Duration,
    /// How long the gateway may take to finish closing.
    pub(super) close_timeout: Duration,
}

impl Default for Timing {
    fn default() -> Self {
        Self {
            ping_interval: Duration::from_secs(20),
            ping_timeout: Duration::from_secs(20),
            close_timeout: Duration::from_secs(10),
        }
    }
}

/// A text to send. `written` is answered once the socket took it, and dropped
/// when the connection ended first.
pub(super) struct Outgoing {
    pub(super) text: String,
    pub(super) written: oneshot::Sender<()>,
}

/// The ends of the task [`spawn`] started. `closed` is set before `incoming`
/// ends and before a pending [`Outgoing`] is dropped.
pub(super) struct Link {
    pub(super) outgoing: mpsc::Sender<Outgoing>,
    pub(super) incoming: mpsc::Receiver<Bytes>,
    pub(super) closed: Arc<OnceLock<ZapStreamClosed>>,
    pub(super) driver: JoinHandle<()>,
}

/// Run an upgraded connection in a task. Dropping [`Link::incoming`] closes it.
pub(super) async fn spawn<S>(connection: S, timing: Timing) -> Link
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let config: WebSocketConfig = WebSocketConfig::default()
        .max_message_size(Some(MAX_SIZE))
        .max_frame_size(Some(MAX_SIZE));
    let socket: WebSocketStream<S> =
        WebSocketStream::from_raw_socket(connection, Role::Client, Some(config)).await;
    let (outgoing, commands) = mpsc::channel(1);
    let (deliver, incoming) = mpsc::channel(MAX_QUEUE);
    let closed: Arc<OnceLock<ZapStreamClosed>> = Arc::default();
    let driver: Driver<S> = Driver {
        socket,
        timing,
        commands,
        deliver,
        undelivered: None,
        written: None,
        flushing: false,
        writable: true,
    };
    Link {
        outgoing,
        incoming,
        closed: Arc::clone(&closed),
        driver: tokio::spawn(driver.drive(closed)),
    }
}

/// What the socket did.
enum Event {
    /// Everything written left the buffer.
    Flushed,
    /// Nothing more can be written; what already arrived can still be read.
    Unwritable,
    Received(Message),
    Failed(Error),
    /// The gateway closed the TCP connection.
    Ended,
}

/// What the task does next.
enum Step {
    /// The stream was closed or dropped.
    Close,
    /// The queue has room for the message held.
    Deliver,
    /// A ping is due, or a pong is late.
    Keepalive,
    Send(Outgoing),
    Socket(Event),
}

struct Driver<S> {
    socket: WebSocketStream<S>,
    timing: Timing,
    commands: mpsc::Receiver<Outgoing>,
    deliver: mpsc::Sender<Bytes>,
    /// A message received while the queue was full. No other is read before it
    /// is delivered.
    undelivered: Option<Bytes>,
    /// Who waits for the flush under way.
    written: Option<oneshot::Sender<()>>,
    flushing: bool,
    writable: bool,
}

impl<S: AsyncRead + AsyncWrite + Unpin> Driver<S> {
    /// Run to the end, record it, then hand over the last message.
    async fn drive(mut self, closed: Arc<OnceLock<ZapStreamClosed>>) {
        let end: ZapStreamClosed = self.run().await;
        let _ = closed.set(end);
        let Self {
            deliver,
            undelivered,
            ..
        } = self;
        if let Some(message) = undelivered {
            let _ = deliver.send(message).await;
        }
    }

    /// Serve the connection until it ends.
    async fn run(&mut self) -> ZapStreamClosed {
        let mut keepalive: Pin<Box<Sleep>> = Box::pin(sleep(self.timing.ping_interval));
        let mut pinged_at: Instant = Instant::now();
        let mut pings: u32 = 0;
        let mut expected: Option<Bytes> = None;
        loop {
            let reading: bool = self.undelivered.is_none();
            let step: Step = tokio::select! {
                biased;
                () = self.deliver.closed() => Step::Close,
                room = self.deliver.reserve(), if !reading => {
                    drop(room);
                    Step::Deliver
                }
                () = &mut keepalive => Step::Keepalive,
                command = self.commands.recv(), if self.writable && !self.flushing => {
                    command.map_or(Step::Close, Step::Send)
                }
                event = next_event(&mut self.socket, self.flushing, reading) => Step::Socket(event),
            };
            match step {
                Step::Close => return self.close().await,
                Step::Deliver => {
                    if let Some(message) = self.undelivered.take() {
                        let _ = self.deliver.try_send(message);
                    }
                }
                Step::Keepalive if expected.is_some() => {
                    return self.fail(CloseCode::Error, "keepalive ping timeout").await;
                }
                Step::Keepalive => {
                    let payload: Bytes = Bytes::copy_from_slice(&pings.to_be_bytes());
                    pings = pings.wrapping_add(1);
                    self.write(Message::Ping(payload.clone()));
                    expected = Some(payload);
                    pinged_at = Instant::now();
                    keepalive
                        .as_mut()
                        .reset(pinged_at + self.timing.ping_timeout);
                }
                Step::Send(command) => {
                    self.written = Some(command.written);
                    self.write(Message::text(command.text));
                }
                Step::Socket(Event::Flushed) => self.flushed(),
                Step::Socket(Event::Unwritable) => self.unwritable(),
                Step::Socket(Event::Failed(error)) => return self.broken(&error).await,
                Step::Socket(Event::Ended) => return ZapStreamClosed::default(),
                Step::Socket(Event::Received(message)) => match message {
                    Message::Text(text) => self.undelivered = Some(text.into()),
                    Message::Binary(bytes) => self.undelivered = Some(bytes),
                    Message::Pong(payload) if expected.as_ref() == Some(&payload) => {
                        expected = None;
                        keepalive
                            .as_mut()
                            .reset(pinged_at + self.timing.ping_interval);
                    }
                    Message::Close(frame) => return self.closed_by_peer(frame).await,
                    Message::Ping(_) | Message::Pong(_) | Message::Frame(_) => {}
                },
            }
        }
    }

    /// Queue `message` and start flushing it.
    fn write(&mut self, message: Message) {
        if !self.writable {
            return;
        }
        match Pin::new(&mut self.socket).start_send(message) {
            Ok(()) => self.flushing = true,
            Err(_) => self.unwritable(),
        }
    }

    /// The buffer is empty: whoever sent may go on.
    fn flushed(&mut self) {
        self.flushing = false;
        if let Some(written) = self.written.take() {
            let _ = written.send(());
        }
    }

    /// Stop writing. The reading side tells how the connection ended, and only
    /// then is a pending send answered.
    fn unwritable(&mut self) {
        self.flushing = false;
        self.writable = false;
    }

    /// Answer the gateway's close frame, which the socket queued a reply to.
    async fn closed_by_peer(&mut self, frame: Option<CloseFrame>) -> ZapStreamClosed {
        self.finish().await;
        let frame: ZapStreamCloseFrame = close_frame(frame);
        ZapStreamClosed {
            received: Some(frame.clone()),
            sent: Some(frame),
            received_first: true,
        }
    }

    /// Close with `1000` and wait for the gateway's own close frame.
    async fn close(&mut self) -> ZapStreamClosed {
        let sent: CloseFrame = CloseFrame {
            code: CloseCode::Normal,
            reason: "".into(),
        };
        self.write(Message::Close(Some(sent.clone())));
        ZapStreamClosed {
            sent: self.writable.then(|| close_frame(Some(sent))),
            received: self.finish().await,
            received_first: false,
        }
    }

    /// The gateway broke the protocol, or the network the connection.
    async fn broken(&mut self, error: &Error) -> ZapStreamClosed {
        match error {
            Error::Capacity(_) => {
                self.fail(CloseCode::Size, "message exceeds limit of 1048576 bytes")
                    .await
            }
            Error::Utf8(_) => self.fail(CloseCode::Invalid, "invalid UTF-8").await,
            Error::Protocol(ProtocolError::ResetWithoutClosingHandshake) => {
                ZapStreamClosed::default()
            }
            Error::Protocol(error) => self.fail(CloseCode::Protocol, &error.to_string()).await,
            _ => ZapStreamClosed::default(),
        }
    }

    /// Close with an error code. What the gateway still sends is discarded.
    async fn fail(&mut self, code: CloseCode, reason: &str) -> ZapStreamClosed {
        let sent: CloseFrame = CloseFrame {
            code,
            reason: reason.into(),
        };
        self.write(Message::Close(Some(sent.clone())));
        let written: bool = self.writable;
        let _ = timeout(self.timing.close_timeout, async {
            while self.flushing {
                match next_event(&mut self.socket, true, false).await {
                    Event::Flushed => self.flushed(),
                    _ => return,
                }
            }
            let connection: &mut S = self.socket.get_mut();
            let _ = connection.shutdown().await;
            let mut discarded: [u8; 4096] = [0; 4096];
            while matches!(connection.read(&mut discarded).await, Ok(size) if size > 0) {}
        })
        .await;
        ZapStreamClosed {
            received: None,
            sent: written.then(|| close_frame(Some(sent))),
            received_first: false,
        }
    }

    /// Flush and read until the gateway closes the TCP connection, at most
    /// `close_timeout`. Returns its close frame, if one came.
    async fn finish(&mut self) -> Option<ZapStreamCloseFrame> {
        let mut received: Option<ZapStreamCloseFrame> = None;
        let _ = timeout(self.timing.close_timeout, async {
            loop {
                match next_event(&mut self.socket, self.flushing, true).await {
                    Event::Flushed => self.flushed(),
                    Event::Unwritable => self.unwritable(),
                    Event::Received(Message::Close(frame)) => received = Some(close_frame(frame)),
                    Event::Received(_) => {}
                    Event::Failed(_) | Event::Ended => return,
                }
            }
        })
        .await;
        received
    }
}

/// The close frame as `websockets` reports it: `1005` stands for no code.
fn close_frame(frame: Option<CloseFrame>) -> ZapStreamCloseFrame {
    frame.map_or_else(
        || ZapStreamCloseFrame {
            code: CloseCode::Status.into(),
            reason: String::new(),
        },
        |frame| ZapStreamCloseFrame {
            code: frame.code.into(),
            reason: frame.reason.to_string(),
        },
    )
}

/// The next thing the socket does. Cancelling it loses nothing.
async fn next_event<S: AsyncRead + AsyncWrite + Unpin>(
    socket: &mut WebSocketStream<S>,
    flushing: bool,
    reading: bool,
) -> Event {
    poll_fn(|context| poll_event(socket, flushing, reading, context)).await
}

/// Flush and read at once, so a gateway that is also writing never blocks a
/// send.
fn poll_event<S: AsyncRead + AsyncWrite + Unpin>(
    socket: &mut WebSocketStream<S>,
    flushing: bool,
    reading: bool,
    context: &mut Context<'_>,
) -> Poll<Event> {
    if flushing {
        match Pin::new(&mut *socket).poll_flush(context) {
            Poll::Ready(Ok(())) => return Poll::Ready(Event::Flushed),
            Poll::Ready(Err(_)) => return Poll::Ready(Event::Unwritable),
            Poll::Pending => {}
        }
    }
    if !reading {
        return Poll::Pending;
    }
    Pin::new(socket).poll_next(context).map(|item| match item {
        Some(Ok(message)) => Event::Received(message),
        Some(Err(error)) => Event::Failed(error),
        None => Event::Ended,
    })
}

#[cfg(test)]
mod tests {
    use serde_json::Value;
    use tokio::io::{DuplexStream, duplex};
    use tokio::sync::mpsc::error::TryRecvError;

    use super::*;

    const FIXTURES: &str = include_str!("../../../../tests/fixtures/zap_stream.json");

    /// A connection whose gateway is the other end of a pipe of `size` bytes.
    async fn link(size: usize) -> (Link, DuplexStream) {
        let (client, gateway) = duplex(size);
        (spawn(client, Timing::default()).await, gateway)
    }

    /// The opcode and the unmasked payload of the next client frame, and when
    /// it came.
    async fn read_frame(gateway: &mut DuplexStream) -> (u8, Vec<u8>, Instant) {
        let mut head: [u8; 6] = [0; 6];
        gateway.read_exact(&mut head).await.unwrap();
        let mut payload: Vec<u8> = vec![0; usize::from(head[1] & 0x7F)];
        gateway.read_exact(&mut payload).await.unwrap();
        for (index, byte) in payload.iter_mut().enumerate() {
            *byte ^= head[2 + index % 4];
        }
        (head[0] & 0x0F, payload, Instant::now())
    }

    fn command(text: &str) -> (Outgoing, oneshot::Receiver<()>) {
        let (written, wait) = oneshot::channel();
        let text: String = text.to_owned();
        (Outgoing { text, written }, wait)
    }

    #[test]
    fn the_defaults_are_the_ones_of_python() {
        let fixtures: Value = serde_json::from_str(FIXTURES).unwrap();
        let defaults: &Value = &fixtures["defaults"];
        let timing: Timing = Timing::default();
        assert_eq!(defaults["ping_interval"], timing.ping_interval.as_secs());
        assert_eq!(defaults["ping_timeout"], timing.ping_timeout.as_secs());
        assert_eq!(defaults["close_timeout"], timing.close_timeout.as_secs());
        assert_eq!(defaults["max_size"], MAX_SIZE);
        assert_eq!(defaults["max_queue"], MAX_QUEUE);
    }

    #[tokio::test(start_paused = true)]
    async fn a_ping_goes_out_every_interval_while_pongs_come_back() {
        let start: Instant = Instant::now();
        let (link, mut gateway) = link(4096).await;
        for round in 1..=3 {
            let (opcode, payload, at) = read_frame(&mut gateway).await;
            assert_eq!(opcode, 9);
            assert_eq!((at - start).as_secs(), 20 * round);
            tokio::time::sleep(Duration::from_secs(5)).await;
            gateway.write_all(&[0x8A, 4]).await.unwrap();
            gateway.write_all(&payload).await.unwrap();
        }
        assert!(link.closed.get().is_none());
    }

    #[tokio::test(start_paused = true)]
    async fn a_missing_pong_closes_with_1011() {
        let start: Instant = Instant::now();
        let (mut link, mut gateway) = link(4096).await;
        assert_eq!(read_frame(&mut gateway).await.0, 9);
        gateway.write_all(&[0x8A, 1, b'x']).await.unwrap();
        let (opcode, payload, at) = read_frame(&mut gateway).await;
        assert_eq!((opcode, &payload[..2]), (8, &[0x03, 0xF3][..]));
        assert_eq!((at - start).as_secs(), 40);
        assert!(link.incoming.recv().await.is_none());
        assert_eq!(start.elapsed().as_secs(), 50);
        assert_eq!(
            link.closed.get().unwrap().to_string(),
            "sent 1011 (internal error) keepalive ping timeout; no close frame received"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_full_queue_stops_the_reading_and_loses_nothing() {
        let (mut link, mut gateway) = link(64).await;
        let gateway = tokio::spawn(async move {
            for number in 0..100_u8 {
                gateway.write_all(&[0x81, 1, number]).await.unwrap();
            }
            gateway.write_all(&[0x88, 2, 0x03, 0xE8]).await.unwrap();
            assert_eq!(read_frame(&mut gateway).await.0, 8);
        });
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert_eq!(link.incoming.len(), MAX_QUEUE);
        assert!(!gateway.is_finished());
        for number in 0..100_u8 {
            assert_eq!(link.incoming.recv().await.unwrap(), vec![number]);
        }
        assert!(link.incoming.recv().await.is_none());
        assert!(link.closed.get().unwrap().is_ok());
        gateway.await.unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn a_stalled_consumer_still_gets_what_arrived() {
        let (mut link, mut gateway) = link(4096).await;
        for number in 0..=u8::try_from(MAX_QUEUE).unwrap() {
            gateway.write_all(&[0x81, 1, number]).await.unwrap();
        }
        tokio::time::sleep(Duration::from_secs(120)).await;
        assert_eq!(link.closed.get().unwrap().sent.as_ref().unwrap().code, 1011);
        for number in 0..=u8::try_from(MAX_QUEUE).unwrap() {
            assert_eq!(link.incoming.recv().await.unwrap(), vec![number]);
        }
        assert!(link.incoming.recv().await.is_none());
    }

    #[tokio::test(start_paused = true)]
    async fn a_send_under_way_does_not_stop_the_reading() {
        let (mut link, mut gateway) = link(64).await;
        let (long, mut wait) = command(&"x".repeat(1000));
        link.outgoing.send(long).await.ok().unwrap();
        gateway.write_all(&[0x81, 1, b'a']).await.unwrap();
        assert_eq!(link.incoming.recv().await.unwrap(), "a");
        assert!(wait.try_recv().is_err());
        let mut sent: Vec<u8> = vec![0; 1008];
        gateway.read_exact(&mut sent).await.unwrap();
        wait.await.unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn a_send_the_connection_dropped_is_told_how_it_ended() {
        let (link, gateway) = link(64).await;
        let (long, wait) = command(&"x".repeat(1000));
        link.outgoing.send(long).await.ok().unwrap();
        tokio::time::sleep(Duration::from_secs(1)).await;
        drop(gateway);
        assert!(wait.await.is_err());
        assert_eq!(link.closed.get(), Some(&ZapStreamClosed::default()));
    }

    #[tokio::test(start_paused = true)]
    async fn a_gateway_that_never_closes_is_given_up_on() {
        let start: Instant = Instant::now();
        let (mut link, mut gateway) = link(4096).await;
        assert_eq!(link.incoming.try_recv(), Err(TryRecvError::Empty));
        drop(link.incoming);
        link.driver.await.unwrap();
        assert_eq!(start.elapsed().as_secs(), 10);
        assert_eq!(read_frame(&mut gateway).await.0, 8);
        assert_eq!(
            link.closed.get().unwrap().to_string(),
            "sent 1000 (OK); no close frame received"
        );
    }
}
