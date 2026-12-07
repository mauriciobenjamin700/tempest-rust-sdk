//! The bounded queue feeding one SSE connection and the response around it:
//! Python's `EventStream`, `OverflowPolicy` and `sse_response`.

use std::collections::VecDeque;
use std::fmt;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::task::{Context, Poll};
use std::time::Duration;

use axum::body::{Body, Bytes};
use axum::http::header::{CACHE_CONTROL, CONNECTION, CONTENT_TYPE, HeaderName};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::Response;
use http_body::{Frame, SizeHint};
use tokio::sync::Notify;

use super::event::{ServerSentEvent, SseData};
use crate::core::{BoxError, BoxFuture};

/// The `Content-Type` of every SSE response, as Starlette writes it.
pub const SSE_MEDIA_TYPE: &str = "text/event-stream; charset=utf-8";

/// The headers every SSE response carries, over any the caller passes:
/// no proxy caches the long-lived response, and `X-Accel-Buffering: no`
/// stops nginx from buffering it.
pub const SSE_HEADERS: [(&str, &str); 3] = [
    ("cache-control", "no-cache"),
    ("connection", "keep-alive"),
    ("x-accel-buffering", "no"),
];

/// How [`EventStream`] reacts when its bounded queue is full: Python's
/// `OverflowPolicy`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum OverflowPolicy {
    /// Evict the oldest queued event to make room (`"drop_oldest"`).
    #[default]
    DropOldest,
    /// Discard the incoming event (`"drop_newest"`).
    DropNewest,
    /// Make [`EventStream::publish`] wait for a free slot (`"block"`).
    Block,
}

/// What an idle heartbeat puts on the wire.
#[derive(Clone)]
pub enum HeartbeatEvent {
    /// The same frame on every beat.
    Fixed(ServerSentEvent),
    /// A frame built per beat, for a payload that changes (a timestamp).
    Build(Arc<dyn Fn() -> ServerSentEvent + Send + Sync>),
}

impl fmt::Debug for HeartbeatEvent {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Fixed(event) => formatter.debug_tuple("Fixed").field(event).finish(),
            Self::Build(_) => formatter.write_str("Build(..)"),
        }
    }
}

/// The keyword arguments of Python's `EventStream(...)`.
#[derive(Debug, Clone)]
pub struct EventStreamOptions {
    /// Idle seconds before a heartbeat; `None` disables it. Zero or less
    /// beats as soon as the queue is empty, as Python's `wait_for` does.
    pub heartbeat_seconds: Option<f64>,
    /// The heartbeat frame; `None` sends the `: keepalive` comment.
    pub heartbeat_event: Option<HeartbeatEvent>,
    /// Buffered events before `overflow` applies; `0` is unbounded.
    pub max_queue: usize,
    /// What a full queue does.
    pub overflow: OverflowPolicy,
}

impl Default for EventStreamOptions {
    fn default() -> Self {
        Self {
            heartbeat_seconds: Some(15.0),
            heartbeat_event: None,
            max_queue: 1000,
            overflow: OverflowPolicy::DropOldest,
        }
    }
}

/// The keyword arguments of Python's `EventStream.publish(...)`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PublishOptions {
    /// Event name.
    pub event: Option<String>,
    /// `Last-Event-ID`.
    pub id: Option<String>,
    /// Reconnect hint in milliseconds.
    pub retry: Option<i64>,
}

impl PublishOptions {
    /// The event of `data` with these fields.
    #[must_use]
    pub fn event_for(self, data: SseData) -> ServerSentEvent {
        ServerSentEvent {
            data,
            event: self.event,
            id: self.id,
            retry: self.retry,
            comment: None,
        }
    }
}

struct Inner {
    queue: Mutex<VecDeque<Option<ServerSentEvent>>>,
    readable: Notify,
    writable: Notify,
    options: EventStreamOptions,
    dropped: AtomicU64,
}

/// The in-memory queue feeding one SSE connection: Python's `EventStream`.
///
/// Clones share the queue: publish from anywhere, and hand
/// [`body`](Self::body) (or [`response`](Self::response)) to the
/// connection. [`close`](Self::close) ends the body after the queued
/// events. The queue is bounded by `max_queue`; past it `overflow` evicts
/// the oldest event, drops the new one, or blocks the publisher, and
/// [`dropped_events`](Self::dropped_events) counts the losses. The close
/// sentinel always gets in, also under [`OverflowPolicy::Block`].
///
/// ```
/// # tokio::runtime::Runtime::new().unwrap().block_on(async {
/// use tempest_rust_sdk::sse::{EventStream, EventStreamOptions, PublishOptions};
///
/// let stream = EventStream::new(EventStreamOptions { heartbeat_seconds: None, ..Default::default() });
/// stream.publish("hello", PublishOptions::default()).await;
/// stream.close().await;
/// assert_eq!(stream.next_frame().await.as_deref(), Some(&b"data: hello\n\n"[..]));
/// assert_eq!(stream.next_frame().await, None);
/// # });
/// ```
#[derive(Clone)]
pub struct EventStream {
    inner: Arc<Inner>,
}

impl fmt::Debug for EventStream {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("EventStream")
            .field("options", &self.inner.options)
            .field("dropped_events", &self.dropped_events())
            .finish_non_exhaustive()
    }
}

impl PartialEq for EventStream {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.inner, &other.inner)
    }
}

impl Eq for EventStream {}

impl EventStream {
    /// An empty stream with these options.
    #[must_use]
    pub fn new(options: EventStreamOptions) -> Self {
        Self {
            inner: Arc::new(Inner {
                queue: Mutex::new(VecDeque::new()),
                readable: Notify::new(),
                writable: Notify::new(),
                options,
                dropped: AtomicU64::new(0),
            }),
        }
    }

    /// The options in use.
    #[must_use]
    pub fn options(&self) -> &EventStreamOptions {
        &self.inner.options
    }

    /// How many events the overflow policy discarded.
    #[must_use]
    pub fn dropped_events(&self) -> u64 {
        self.inner.dropped.load(Ordering::Relaxed)
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, VecDeque<Option<ServerSentEvent>>> {
        self.inner
            .queue
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    async fn put(&self, item: Option<ServerSentEvent>) {
        let options: &EventStreamOptions = &self.inner.options;
        if item.is_none() || options.max_queue == 0 {
            self.lock().push_back(item);
            self.inner.readable.notify_one();
            return;
        }
        if options.overflow == OverflowPolicy::Block {
            loop {
                let writable = self.inner.writable.notified();
                {
                    let mut queue = self.lock();
                    if queue.len() < options.max_queue {
                        queue.push_back(item);
                        drop(queue);
                        self.inner.readable.notify_one();
                        return;
                    }
                }
                writable.await;
            }
        }
        let mut queue = self.lock();
        if queue.len() < options.max_queue {
            queue.push_back(item);
        } else if options.overflow == OverflowPolicy::DropNewest {
            self.inner.dropped.fetch_add(1, Ordering::Relaxed);
            return;
        } else {
            if queue.pop_front().is_some() {
                self.inner.dropped.fetch_add(1, Ordering::Relaxed);
            }
            queue.push_back(item);
        }
        drop(queue);
        self.inner.readable.notify_one();
    }

    /// Queue an event built from `data` and `options`.
    pub async fn publish(&self, data: impl Into<SseData>, options: PublishOptions) {
        self.put(Some(options.event_for(data.into()))).await;
    }

    /// Queue a pre-built event.
    pub async fn publish_event(&self, event: ServerSentEvent) {
        self.put(Some(event)).await;
    }

    /// End the stream once the queued events are out.
    pub async fn close(&self) {
        self.put(None).await;
    }

    async fn pop(&self) -> Option<ServerSentEvent> {
        loop {
            let readable = self.inner.readable.notified();
            {
                let mut queue = self.lock();
                if let Some(item) = queue.pop_front() {
                    drop(queue);
                    self.inner.writable.notify_one();
                    return item;
                }
            }
            readable.await;
        }
    }

    fn heartbeat_frame(&self) -> ServerSentEvent {
        match &self.inner.options.heartbeat_event {
            None => ServerSentEvent::comment("keepalive"),
            Some(HeartbeatEvent::Fixed(event)) => event.clone(),
            Some(HeartbeatEvent::Build(build)) => build(),
        }
    }

    /// The next encoded frame: a queued event, a heartbeat after
    /// `heartbeat_seconds` of silence, or `None` once the stream is closed.
    pub async fn next_frame(&self) -> Option<Bytes> {
        let event: ServerSentEvent = match self.inner.options.heartbeat_seconds {
            None => self.pop().await?,
            Some(seconds) => {
                let idle: Duration = Duration::try_from_secs_f64(seconds).unwrap_or(Duration::ZERO);
                match tokio::time::timeout(idle, self.pop()).await {
                    Ok(event) => event?,
                    Err(_) => self.heartbeat_frame(),
                }
            }
        };
        Some(Bytes::from(event.encode()))
    }

    /// The response body that writes this stream's frames until it closes.
    pub fn body(&self) -> Body {
        Body::new(FrameBody {
            stream: self.clone(),
            pending: None,
        })
    }

    /// [`sse_response`] over [`body`](Self::body).
    #[must_use]
    pub fn response(&self, options: SseResponseOptions) -> Response {
        sse_response(self.body(), options)
    }
}

struct FrameBody {
    stream: EventStream,
    pending: Option<BoxFuture<'static, Option<Bytes>>>,
}

impl http_body::Body for FrameBody {
    type Data = Bytes;
    type Error = BoxError;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, BoxError>>> {
        let stream: EventStream = self.stream.clone();
        let pending = self
            .pending
            .get_or_insert_with(|| Box::pin(async move { stream.next_frame().await }));
        match pending.as_mut().poll(context) {
            Poll::Pending => Poll::Pending,
            Poll::Ready(frame) => {
                self.pending = None;
                Poll::Ready(frame.map(|bytes| Ok(Frame::data(bytes))))
            }
        }
    }

    fn size_hint(&self) -> SizeHint {
        SizeHint::default()
    }
}

/// A cleanup run once when the response body is dropped: the stream ended
/// or the client went away.
pub type OnDisconnect = Box<dyn FnOnce() + Send + 'static>;

/// The keyword arguments of Python's `sse_response(...)`.
pub struct SseResponseOptions {
    /// The status code.
    pub status_code: StatusCode,
    /// Extra headers. The [`SSE_HEADERS`] replace any of the same name, and
    /// a `Content-Type` here wins over [`SSE_MEDIA_TYPE`].
    pub headers: HeaderMap,
    /// Run when the body is dropped. Python awaits a callback that returns
    /// an awaitable; here an async cleanup spawns its own task.
    pub on_disconnect: Option<OnDisconnect>,
}

impl Default for SseResponseOptions {
    fn default() -> Self {
        Self {
            status_code: StatusCode::OK,
            headers: HeaderMap::new(),
            on_disconnect: None,
        }
    }
}

impl fmt::Debug for SseResponseOptions {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("SseResponseOptions")
            .field("status_code", &self.status_code)
            .field("headers", &self.headers)
            .field("on_disconnect", &self.on_disconnect.is_some())
            .finish()
    }
}

struct GuardBody {
    inner: Body,
    on_disconnect: Option<OnDisconnect>,
}

impl Drop for GuardBody {
    fn drop(&mut self) {
        if let Some(callback) = self.on_disconnect.take() {
            callback();
        }
    }
}

impl http_body::Body for GuardBody {
    type Data = Bytes;
    type Error = axum::Error;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, axum::Error>>> {
        Pin::new(&mut self.inner).poll_frame(context)
    }

    fn is_end_stream(&self) -> bool {
        self.inner.is_end_stream()
    }

    fn size_hint(&self) -> SizeHint {
        self.inner.size_hint()
    }
}

/// Wrap `body` in a `text/event-stream` response: Python's `sse_response`.
///
/// Adds [`SSE_HEADERS`] over the caller's headers, so the three that keep
/// proxies from caching or buffering cannot be overridden.
///
/// ```
/// use axum::http::header::CACHE_CONTROL;
/// use axum::response::Response;
/// use tempest_rust_sdk::sse::{EventStream, EventStreamOptions, SseResponseOptions, sse_response};
///
/// let stream = EventStream::new(EventStreamOptions::default());
/// let response: Response = sse_response(stream.body(), SseResponseOptions::default());
/// assert_eq!(response.headers()[CACHE_CONTROL], "no-cache");
/// ```
#[must_use]
pub fn sse_response(body: Body, options: SseResponseOptions) -> Response {
    let SseResponseOptions {
        status_code,
        mut headers,
        on_disconnect,
    } = options;
    for (name, value) in SSE_HEADERS {
        let name: HeaderName = match name {
            "cache-control" => CACHE_CONTROL,
            "connection" => CONNECTION,
            other => HeaderName::from_static(other),
        };
        headers.insert(name, HeaderValue::from_static(value));
    }
    if !headers.contains_key(CONTENT_TYPE) {
        headers.insert(CONTENT_TYPE, HeaderValue::from_static(SSE_MEDIA_TYPE));
    }
    let body: Body = match on_disconnect {
        None => body,
        Some(callback) => Body::new(GuardBody {
            inner: body,
            on_disconnect: Some(callback),
        }),
    };
    let mut response: Response = Response::new(body);
    *response.status_mut() = status_code;
    *response.headers_mut() = headers;
    response
}
