//! Channel fan-out over local streams, optionally bridged by a pub/sub bus:
//! Python's `SSEBroker`.

use std::collections::BTreeMap;
use std::fmt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use axum::response::Response;
use serde_json::{Map, Value};
use tokio::sync::{Notify, mpsc};

use super::event::{ServerSentEvent, SseData};
use super::stream::{
    EventStream, EventStreamOptions, HeartbeatEvent, OverflowPolicy, PublishOptions,
    SseResponseOptions, sse_response,
};
use crate::core::{BoxError, BoxFuture};
use crate::python::dumps_ascii;

/// The channel [`SseBroker::broadcast`] reserves for itself: Python's
/// `BROADCAST_CHANNEL`. [`SseBroker::register`] and
/// [`SseBroker::publish`] refuse it.
pub const BROADCAST_CHANNEL: &str = "__broadcast__";

/// The `channel_prefix` a broker uses when none is given.
pub const DEFAULT_CHANNEL_PREFIX: &str = "sse";

/// One message a pub/sub subscription delivered: the channel it was
/// published on and its payload, both as raw bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PubSubMessage {
    /// The channel (`<prefix>:<channel>`).
    pub channel: Vec<u8>,
    /// The JSON envelope.
    pub data: Vec<u8>,
}

/// The cross-process bus behind a multi-worker broker: the two Redis
/// commands Python's `SSEBroker` calls (`PUBLISH` and `PSUBSCRIBE`).
///
/// A Redis client implements it; [`MemoryPubSub`] is the in-process one,
/// for tests and for several brokers in one process.
pub trait SsePubSub: Send + Sync {
    /// Publish `message` on `channel`.
    fn publish(&self, channel: String, message: String)
    -> BoxFuture<'static, Result<(), BoxError>>;

    /// Subscribe to every channel matching the glob `pattern` (only `*`
    /// is used, as `<prefix>:*`) and return the messages as they arrive.
    fn psubscribe(
        &self,
        pattern: String,
    ) -> BoxFuture<'static, Result<mpsc::UnboundedReceiver<PubSubMessage>, BoxError>>;
}

/// Whether `channel` matches the glob `pattern`, where `*` matches any run
/// and `?` one character.
fn glob_matches(pattern: &[u8], channel: &[u8]) -> bool {
    match pattern.split_first() {
        None => channel.is_empty(),
        Some((b'*', rest)) => (0..=channel.len()).any(|skip| glob_matches(rest, &channel[skip..])),
        Some((b'?', rest)) => !channel.is_empty() && glob_matches(rest, &channel[1..]),
        Some((byte, rest)) => channel.first() == Some(byte) && glob_matches(rest, &channel[1..]),
    }
}

type Subscribers = Vec<(String, mpsc::UnboundedSender<PubSubMessage>)>;

/// An in-process [`SsePubSub`]: every broker that shares it sees every
/// message, as workers sharing one Redis do.
#[derive(Debug, Clone, Default)]
pub struct MemoryPubSub {
    subscribers: Arc<Mutex<Subscribers>>,
}

impl MemoryPubSub {
    /// An empty bus.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }
}

impl SsePubSub for MemoryPubSub {
    fn publish(
        &self,
        channel: String,
        message: String,
    ) -> BoxFuture<'static, Result<(), BoxError>> {
        let mut subscribers = self
            .subscribers
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        subscribers.retain(|(pattern, sender)| {
            !glob_matches(pattern.as_bytes(), channel.as_bytes())
                || sender
                    .send(PubSubMessage {
                        channel: channel.clone().into_bytes(),
                        data: message.clone().into_bytes(),
                    })
                    .is_ok()
        });
        Box::pin(async { Ok(()) })
    }

    fn psubscribe(
        &self,
        pattern: String,
    ) -> BoxFuture<'static, Result<mpsc::UnboundedReceiver<PubSubMessage>, BoxError>> {
        let (sender, receiver) = mpsc::unbounded_channel();
        self.subscribers
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push((pattern, sender));
        Box::pin(async { Ok(receiver) })
    }
}

/// `BROADCAST_CHANNEL` passed where a regular channel goes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReservedChannelError;

impl fmt::Display for ReservedChannelError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "'{BROADCAST_CHANNEL}' is reserved for SSEBroker.broadcast(); use broadcast() to reach every channel."
        )
    }
}

impl std::error::Error for ReservedChannelError {}

/// Why [`SseBroker::publish`], [`SseBroker::broadcast`] or
/// [`SseBroker::run`] failed.
#[derive(Debug)]
pub enum SseBrokerError {
    /// The channel is [`BROADCAST_CHANNEL`].
    Reserved(ReservedChannelError),
    /// [`SseBroker::run`] on a broker without a bus.
    NoPubSub,
    /// The bus failed.
    PubSub(BoxError),
}

impl fmt::Display for SseBrokerError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Reserved(error) => error.fmt(formatter),
            Self::NoPubSub => formatter.write_str("SSEBroker.run() requires a Redis client."),
            Self::PubSub(error) => write!(formatter, "pub/sub failed: {error}"),
        }
    }
}

impl std::error::Error for SseBrokerError {}

impl From<ReservedChannelError> for SseBrokerError {
    fn from(error: ReservedChannelError) -> Self {
        Self::Reserved(error)
    }
}

/// Why [`SseBroker::dispatch`] refused a pub/sub message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SseDispatchError {
    /// The channel or the payload is not UTF-8 (Python's
    /// `UnicodeDecodeError`).
    Utf8,
    /// The payload is not JSON (Python's `JSONDecodeError`).
    InvalidJson,
    /// The JSON is not an object, or a field has the wrong type (Python's
    /// `ValueError`).
    InvalidEnvelope,
}

impl fmt::Display for SseDispatchError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::Utf8 => "SSE envelope is not UTF-8.",
            Self::InvalidJson => "SSE envelope is not JSON.",
            Self::InvalidEnvelope => "SSE envelope is malformed.",
        })
    }
}

impl std::error::Error for SseDispatchError {}

/// The keyword arguments of Python's `SSEBroker(...)`.
#[derive(Clone)]
pub struct SseBrokerOptions {
    /// The bus of a multi-worker broker (Python's `redis=`); `None` fans
    /// out in this process only.
    pub pubsub: Option<Arc<dyn SsePubSub>>,
    /// Namespace of the bus channels (`<prefix>:<channel>`). Give every
    /// service its own: pub/sub ignores the Redis DB index.
    pub channel_prefix: String,
    /// Idle heartbeat of every stream [`SseBroker::register`] opens.
    pub heartbeat_seconds: Option<f64>,
    /// Heartbeat frame of those streams.
    pub heartbeat_event: Option<HeartbeatEvent>,
    /// Queue bound of those streams.
    pub max_queue: usize,
    /// Overflow policy of those streams.
    pub overflow: OverflowPolicy,
}

impl Default for SseBrokerOptions {
    fn default() -> Self {
        let stream: EventStreamOptions = EventStreamOptions::default();
        Self {
            pubsub: None,
            channel_prefix: DEFAULT_CHANNEL_PREFIX.to_owned(),
            heartbeat_seconds: stream.heartbeat_seconds,
            heartbeat_event: stream.heartbeat_event,
            max_queue: stream.max_queue,
            overflow: stream.overflow,
        }
    }
}

impl fmt::Debug for SseBrokerOptions {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("SseBrokerOptions")
            .field("pubsub", &self.pubsub.is_some())
            .field("channel_prefix", &self.channel_prefix)
            .field("heartbeat_seconds", &self.heartbeat_seconds)
            .field("max_queue", &self.max_queue)
            .field("overflow", &self.overflow)
            .finish_non_exhaustive()
    }
}

struct BrokerInner {
    options: SseBrokerOptions,
    channels: Mutex<BTreeMap<String, Vec<EventStream>>>,
    stop: Notify,
    running: AtomicBool,
}

/// Channel fan-out of SSE streams: Python's `SSEBroker`.
///
/// Without a bus, [`publish`](Self::publish) fans out to this process's
/// streams at once. With one, it publishes a JSON envelope on
/// `<prefix>:<channel>`, and [`run`](Self::run) (started from the app's
/// startup) subscribes to `<prefix>:*` and fans every message to the local
/// streams. Clones share the registry.
///
/// ```
/// # tokio::runtime::Runtime::new().unwrap().block_on(async {
/// use tempest_rust_sdk::sse::{PublishOptions, SseBroker, SseBrokerOptions};
///
/// let broker = SseBroker::new(SseBrokerOptions { heartbeat_seconds: None, ..Default::default() });
/// let stream = broker.register("user-1").unwrap();
/// broker.publish("user-1", "hi", PublishOptions::default()).await.unwrap();
/// assert_eq!(stream.next_frame().await.as_deref(), Some(&b"data: hi\n\n"[..]));
/// assert_eq!(broker.local_channels(), vec!["user-1".to_owned()]);
/// # });
/// ```
#[derive(Clone)]
pub struct SseBroker {
    inner: Arc<BrokerInner>,
}

impl fmt::Debug for SseBroker {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("SseBroker")
            .field("options", &self.inner.options)
            .field("channels", &self.local_channels())
            .finish()
    }
}

fn reject_reserved(channel: &str) -> Result<(), ReservedChannelError> {
    if channel == BROADCAST_CHANNEL {
        return Err(ReservedChannelError);
    }
    Ok(())
}

impl SseBroker {
    /// A broker with these options. With a bus and the default prefix, logs
    /// a warning: another service on the same Redis would share the channels.
    #[must_use]
    pub fn new(options: SseBrokerOptions) -> Self {
        if options.pubsub.is_some() && options.channel_prefix == DEFAULT_CHANNEL_PREFIX {
            tracing::warn!(
                target: "tempest_rust_sdk.sse",
                "SSEBroker is using the shared default channel_prefix {:?} with Redis. Redis pub/sub \
                 ignores the DB index, so any other service on the same Redis instance with this \
                 prefix receives these events and sends its own here. Pass an app-unique channel_prefix.",
                options.channel_prefix
            );
        }
        Self {
            inner: Arc::new(BrokerInner {
                options,
                channels: Mutex::new(BTreeMap::new()),
                stop: Notify::new(),
                running: AtomicBool::new(false),
            }),
        }
    }

    /// The options in use.
    #[must_use]
    pub fn options(&self) -> &SseBrokerOptions {
        &self.inner.options
    }

    fn channels(&self) -> std::sync::MutexGuard<'_, BTreeMap<String, Vec<EventStream>>> {
        self.inner
            .channels
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Open a stream subscribed to `channel` and track it.
    ///
    /// # Errors
    ///
    /// [`ReservedChannelError`] for [`BROADCAST_CHANNEL`].
    pub fn register(&self, channel: &str) -> Result<EventStream, ReservedChannelError> {
        reject_reserved(channel)?;
        let options: &SseBrokerOptions = &self.inner.options;
        let stream: EventStream = EventStream::new(EventStreamOptions {
            heartbeat_seconds: options.heartbeat_seconds,
            heartbeat_event: options.heartbeat_event.clone(),
            max_queue: options.max_queue,
            overflow: options.overflow,
        });
        self.channels()
            .entry(channel.to_owned())
            .or_default()
            .push(stream.clone());
        Ok(stream)
    }

    /// Forget `stream` on `channel`; a channel left empty disappears.
    pub fn unregister(&self, channel: &str, stream: &EventStream) {
        let mut channels = self.channels();
        if let Some(streams) = channels.get_mut(channel) {
            streams.retain(|registered| registered != stream);
            if streams.is_empty() {
                channels.remove(channel);
            }
        }
    }

    /// Subscribe to `channel` and answer the SSE response, which
    /// unregisters the stream when it is dropped.
    ///
    /// `options.on_disconnect`, when set, runs after the unregister.
    ///
    /// # Errors
    ///
    /// [`ReservedChannelError`] for [`BROADCAST_CHANNEL`].
    pub fn response(
        &self,
        channel: &str,
        options: SseResponseOptions,
    ) -> Result<Response, ReservedChannelError> {
        let stream: EventStream = self.register(channel)?;
        let broker: Self = self.clone();
        let owned: String = channel.to_owned();
        let registered: EventStream = stream.clone();
        let extra = options.on_disconnect;
        Ok(sse_response(
            stream.body(),
            SseResponseOptions {
                on_disconnect: Some(Box::new(move || {
                    broker.unregister(&owned, &registered);
                    if let Some(callback) = extra {
                        callback();
                    }
                })),
                ..options
            },
        ))
    }

    /// How many local streams are open on `channel`.
    #[must_use]
    pub fn local_subscribers(&self, channel: &str) -> usize {
        self.channels().get(channel).map_or(0, Vec::len)
    }

    /// The channels with at least one local stream, sorted.
    #[must_use]
    pub fn local_channels(&self) -> Vec<String> {
        self.channels().keys().cloned().collect()
    }

    /// Publish to every subscriber of `channel`.
    ///
    /// # Errors
    ///
    /// [`SseBrokerError::Reserved`] for [`BROADCAST_CHANNEL`];
    /// [`SseBrokerError::PubSub`] when the bus fails.
    pub async fn publish(
        &self,
        channel: &str,
        data: impl Into<SseData>,
        options: PublishOptions,
    ) -> Result<(), SseBrokerError> {
        reject_reserved(channel)?;
        let event: ServerSentEvent = options.event_for(data.into());
        match &self.inner.options.pubsub {
            None => {
                self.emit_local(channel, &event).await;
                Ok(())
            }
            Some(pubsub) => pubsub
                .publish(self.key(channel), self.envelope(&event))
                .await
                .map_err(SseBrokerError::PubSub),
        }
    }

    /// Publish to every subscriber of every channel, once per stream.
    ///
    /// # Errors
    ///
    /// [`SseBrokerError::PubSub`] when the bus fails.
    pub async fn broadcast(
        &self,
        data: impl Into<SseData>,
        options: PublishOptions,
    ) -> Result<(), SseBrokerError> {
        let event: ServerSentEvent = options.event_for(data.into());
        match &self.inner.options.pubsub {
            None => {
                self.emit_everywhere(&event).await;
                Ok(())
            }
            Some(pubsub) => pubsub
                .publish(self.key(BROADCAST_CHANNEL), self.envelope(&event))
                .await
                .map_err(SseBrokerError::PubSub),
        }
    }

    /// Consume the bus and fan every message to the local streams, until
    /// [`aclose`](Self::aclose). A message that does not decode is logged
    /// (channel and error, never the payload) and skipped.
    ///
    /// # Errors
    ///
    /// [`SseBrokerError::NoPubSub`] without a bus;
    /// [`SseBrokerError::PubSub`] when the subscription fails.
    pub async fn run(&self) -> Result<(), SseBrokerError> {
        let pubsub: Arc<dyn SsePubSub> = self
            .inner
            .options
            .pubsub
            .clone()
            .ok_or(SseBrokerError::NoPubSub)?;
        let mut messages = pubsub
            .psubscribe(format!("{}:*", self.inner.options.channel_prefix))
            .await
            .map_err(SseBrokerError::PubSub)?;
        self.inner.running.store(true, Ordering::SeqCst);
        loop {
            let message: PubSubMessage = tokio::select! {
                () = self.inner.stop.notified() => break,
                message = messages.recv() => match message {
                    Some(message) => message,
                    None => break,
                },
            };
            if let Err(error) = self.dispatch(&message.channel, &message.data).await {
                tracing::warn!(
                    target: "tempest_rust_sdk.sse",
                    "SSEBroker skipped an undeliverable pub/sub message on {:?}: {error:?}",
                    String::from_utf8_lossy(&message.channel)
                );
            }
        }
        self.inner.running.store(false, Ordering::SeqCst);
        Ok(())
    }

    /// Stop a running [`run`](Self::run); a no-op when none runs.
    pub fn aclose(&self) {
        if self.inner.running.load(Ordering::SeqCst) {
            self.inner.stop.notify_one();
        }
    }

    fn key(&self, channel: &str) -> String {
        format!("{}:{channel}", self.inner.options.channel_prefix)
    }

    fn envelope(&self, event: &ServerSentEvent) -> String {
        let data: Value = match &event.data {
            SseData::Text(text) => Value::String(text.clone()),
            SseData::Json(value) => value.clone(),
        };
        let mut envelope: Map<String, Value> = Map::new();
        envelope.insert("data".to_owned(), data);
        envelope.insert("event".to_owned(), event.event.clone().into());
        envelope.insert("id".to_owned(), event.id.clone().into());
        envelope.insert("retry".to_owned(), event.retry.into());
        envelope.insert(
            "prefix".to_owned(),
            Value::String(self.inner.options.channel_prefix.clone()),
        );
        dumps_ascii(&Value::Object(envelope), false)
    }

    /// Decode one bus message and fan it to the local streams: what
    /// [`run`](Self::run) does per message, for a service that runs its own
    /// subscription loop.
    ///
    /// The channel loses its `<prefix>:`; [`BROADCAST_CHANNEL`] reaches
    /// every stream. An envelope stamped with another `prefix` (a nested
    /// prefix such as `app:chat` under `app`) is dropped; one without
    /// `prefix` is delivered.
    ///
    /// # Errors
    ///
    /// [`SseDispatchError`] when the bytes are not a well-formed envelope.
    pub async fn dispatch(&self, channel_key: &[u8], raw: &[u8]) -> Result<(), SseDispatchError> {
        let key: &str = std::str::from_utf8(channel_key).map_err(|_| SseDispatchError::Utf8)?;
        let body: &str = std::str::from_utf8(raw).map_err(|_| SseDispatchError::Utf8)?;
        let prefix: &str = &self.inner.options.channel_prefix;
        let channel: &str = key
            .strip_prefix(prefix)
            .and_then(|rest| rest.strip_prefix(':'))
            .unwrap_or(key);
        let payload: Value =
            serde_json::from_str(body).map_err(|_| SseDispatchError::InvalidJson)?;
        let Value::Object(payload) = payload else {
            return Err(SseDispatchError::InvalidEnvelope);
        };
        match payload.get("prefix") {
            None | Some(Value::Null) => {}
            Some(Value::String(sender)) if sender == prefix => {}
            Some(_) => return Ok(()),
        }
        let text = |name: &str| -> Result<Option<String>, SseDispatchError> {
            match payload.get(name) {
                None | Some(Value::Null) => Ok(None),
                Some(Value::String(value)) => Ok(Some(value.clone())),
                Some(_) => Err(SseDispatchError::InvalidEnvelope),
            }
        };
        let event: Option<String> = text("event")?;
        let id: Option<String> = text("id")?;
        let retry: Option<i64> = match payload.get("retry") {
            None | Some(Value::Null) => None,
            Some(Value::Number(number)) if number.is_i64() => number.as_i64(),
            Some(_) => return Err(SseDispatchError::InvalidEnvelope),
        };
        let data: SseData = match payload.get("data") {
            None => SseData::default(),
            Some(Value::String(text)) => SseData::Text(text.clone()),
            Some(other) => SseData::Json(other.clone()),
        };
        let frame: ServerSentEvent = ServerSentEvent {
            data,
            event,
            id,
            retry,
            comment: None,
        };
        if channel == BROADCAST_CHANNEL {
            self.emit_everywhere(&frame).await;
        } else {
            self.emit_local(channel, &frame).await;
        }
        Ok(())
    }

    async fn emit_local(&self, channel: &str, event: &ServerSentEvent) {
        let streams: Vec<EventStream> = self.channels().get(channel).cloned().unwrap_or_default();
        for stream in streams {
            stream.publish_event(event.clone()).await;
        }
    }

    async fn emit_everywhere(&self, event: &ServerSentEvent) {
        let mut streams: Vec<EventStream> = Vec::new();
        for registered in self.channels().values().flatten() {
            if !streams.contains(registered) {
                streams.push(registered.clone());
            }
        }
        for stream in streams {
            stream.publish_event(event.clone()).await;
        }
    }
}

impl From<SseBrokerError> for crate::exceptions::AppError {
    /// A `500`, as the unhandled exception is in Python; the cause goes to
    /// the log, never to the response.
    fn from(error: SseBrokerError) -> Self {
        tracing::error!(error = %error, "SSE publish failed");
        Self::default()
    }
}
