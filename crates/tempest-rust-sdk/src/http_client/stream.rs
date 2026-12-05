//! Streamed responses: [`LineStream`] and [`ByteStream`].

use std::fmt;
use std::sync::Arc;

use axum::body::Bytes;

use super::encode::{LineDecoder, Utf8Decoder};
use super::{HttpClientError, HttpResponse, Inner, Prepared};

/// What reading a streamed body gave.
enum Piece {
    /// The next chunk.
    Chunk(Bytes),
    /// The body ended.
    End,
    /// The request was sent again: what was buffered belongs to a
    /// response that is gone.
    Restarted,
}

/// A streamed call with an open response: the generator body of Python's
/// `HTTPClient._stream`.
pub(crate) struct Opened {
    inner: Arc<Inner>,
    prepared: Prepared,
    attempt: u32,
    max_attempts: u32,
    response: reqwest::Response,
}

impl Opened {
    /// Send `prepared` until a response worth streaming arrives.
    pub(crate) async fn open(
        inner: Arc<Inner>,
        mut prepared: Prepared,
    ) -> Result<Self, HttpClientError> {
        inner
            .breakers
            .check(&prepared.host)
            .map_err(HttpClientError::CircuitOpen)?;
        let max_attempts: u32 = if prepared.body.replayable() {
            inner.policy.max_attempts.get()
        } else {
            1
        };
        let response: reqwest::Response =
            Self::attempts(&inner, &mut prepared, 1, max_attempts).await?;
        Ok(Self {
            inner,
            prepared,
            attempt: 1,
            max_attempts,
            response,
        })
    }

    /// The attempt loop from `first` on: back off on a retryable error or a
    /// retried status, refuse a final status that is not `2xx`.
    async fn attempts(
        inner: &Inner,
        prepared: &mut Prepared,
        first: u32,
        max_attempts: u32,
    ) -> Result<reqwest::Response, HttpClientError> {
        let mut attempt: u32 = first;
        loop {
            match inner.send(prepared).await {
                Err(error) => {
                    if attempt < max_attempts && error.retryable(&inner.policy) {
                        inner.backoff(attempt).await;
                        attempt += 1;
                        continue;
                    }
                    if error.counts() {
                        inner.breakers.record(&prepared.host, true);
                    }
                    return Err(error);
                }
                Ok(mut response) => {
                    let status: u16 = response.status().as_u16();
                    if inner.policy.retries_status(status) && attempt < max_attempts {
                        inner.backoff(attempt).await;
                        attempt += 1;
                        continue;
                    }
                    if !response.status().is_success() {
                        let content: Bytes = if status >= 400 {
                            Inner::read(&mut response, prepared.timeout)
                                .await
                                .unwrap_or_default()
                        } else {
                            Bytes::new()
                        };
                        if inner.policy.retries_status(status) {
                            inner.breakers.record(&prepared.host, true);
                        }
                        return Err(HttpClientError::Status(Box::new(HttpResponse {
                            status,
                            headers: response.headers().clone(),
                            content,
                            url: prepared.url.clone(),
                        })));
                    }
                    inner.breakers.record(&prepared.host, false);
                    return Ok(response);
                }
            }
        }
    }

    /// The next piece of the body. `yielded` says whether the caller has
    /// already handed something over: before that, a retryable failure
    /// sends the request again.
    async fn next(&mut self, yielded: bool) -> Result<Piece, HttpClientError> {
        let failure: HttpClientError =
            match tokio::time::timeout(self.prepared.timeout, self.response.chunk()).await {
                Ok(Ok(Some(chunk))) => return Ok(Piece::Chunk(chunk)),
                Ok(Ok(None)) => return Ok(Piece::End),
                Ok(Err(error)) => HttpClientError::from_reqwest(error),
                Err(_) => HttpClientError::ReadTimeout,
            };
        if !yielded && self.attempt < self.max_attempts && failure.retryable(&self.inner.policy) {
            self.inner.backoff(self.attempt).await;
            self.attempt += 1;
            self.response = Self::attempts(
                &self.inner,
                &mut self.prepared,
                self.attempt,
                self.max_attempts,
            )
            .await?;
            return Ok(Piece::Restarted);
        }
        if failure.counts() {
            self.inner.breakers.record(&self.prepared.host, true);
        }
        Err(failure)
    }
}

/// The lines of a streamed response: Python's `HTTPClient.stream`.
pub struct LineStream {
    opened: Opened,
    text: Utf8Decoder,
    lines: LineDecoder,
    ready: std::collections::VecDeque<String>,
    yielded: bool,
    done: bool,
}

impl fmt::Debug for LineStream {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("LineStream")
            .field("url", &self.opened.prepared.url)
            .finish_non_exhaustive()
    }
}

impl LineStream {
    pub(crate) fn new(opened: Opened) -> Self {
        Self {
            opened,
            text: Utf8Decoder::default(),
            lines: LineDecoder::default(),
            ready: std::collections::VecDeque::new(),
            yielded: false,
            done: false,
        }
    }

    /// The next line, `None` at the end of the body.
    ///
    /// # Errors
    ///
    /// The transport error that cut the stream; after it, `None`.
    pub async fn next_line(&mut self) -> Option<Result<String, HttpClientError>> {
        loop {
            if let Some(line) = self.ready.pop_front() {
                self.yielded = true;
                return Some(Ok(line));
            }
            if self.done {
                return None;
            }
            match self.opened.next(self.yielded).await {
                Ok(Piece::Chunk(chunk)) => {
                    let text: String = self.text.decode(&chunk);
                    if !text.is_empty() {
                        self.ready.extend(self.lines.decode(&text));
                    }
                }
                Ok(Piece::End) => {
                    self.done = true;
                    let rest: String = self.text.flush();
                    if !rest.is_empty() {
                        self.ready.extend(self.lines.decode(&rest));
                    }
                    self.ready.extend(self.lines.flush());
                }
                Ok(Piece::Restarted) => {
                    self.text = Utf8Decoder::default();
                    self.lines = LineDecoder::default();
                }
                Err(error) => {
                    self.done = true;
                    return Some(Err(error));
                }
            }
        }
    }
}

/// The chunks of a streamed response: Python's `HTTPClient.stream_bytes`.
pub struct ByteStream {
    opened: Opened,
    yielded: bool,
    done: bool,
}

impl fmt::Debug for ByteStream {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ByteStream")
            .field("url", &self.opened.prepared.url)
            .finish_non_exhaustive()
    }
}

impl ByteStream {
    pub(crate) fn new(opened: Opened) -> Self {
        Self {
            opened,
            yielded: false,
            done: false,
        }
    }

    /// The next chunk, as the server flushed it; `None` at the end.
    ///
    /// # Errors
    ///
    /// The transport error that cut the stream; after it, `None`.
    pub async fn next_chunk(&mut self) -> Option<Result<Bytes, HttpClientError>> {
        loop {
            if self.done {
                return None;
            }
            match self.opened.next(self.yielded).await {
                Ok(Piece::Chunk(chunk)) => {
                    if chunk.is_empty() {
                        continue;
                    }
                    self.yielded = true;
                    return Some(Ok(chunk));
                }
                Ok(Piece::End) => self.done = true,
                Ok(Piece::Restarted) => {}
                Err(error) => {
                    self.done = true;
                    return Some(Err(error));
                }
            }
        }
    }
}
