//! A reply that arrives in pieces: Python's `AsyncIterator`.

use std::fmt;

use super::error::GenAiError;
use super::message::ToolCall;
use super::protocols::GenAiFuture;

/// What produces the pieces of a [`GenAiStream`]: implement it to stream
/// from a backend of your own.
pub trait StreamSource<T>: Send {
    /// The next piece, or `None` at the end. It is not called again after
    /// an error or the end.
    fn next(&mut self) -> GenAiFuture<'_, Option<T>>;
}

/// The pieces of a reply, in order.
///
/// Nothing is sent before the first [`next`](Self::next). Dropping the
/// stream abandons the generation: a hosted backend closes the connection.
pub struct GenAiStream<T> {
    source: Option<Box<dyn StreamSource<T>>>,
}

impl<T> fmt::Debug for GenAiStream<T> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("GenAiStream")
            .field("done", &self.source.is_none())
            .finish()
    }
}

/// The pieces of a reply that is already known.
struct Ready<T>(std::vec::IntoIter<Result<T, GenAiError>>);

impl<T: Send> StreamSource<T> for Ready<T> {
    fn next(&mut self) -> GenAiFuture<'_, Option<T>> {
        let piece: Result<Option<T>, GenAiError> = self.0.next().transpose();
        Box::pin(std::future::ready(piece))
    }
}

impl<T: Send> GenAiStream<T> {
    /// A stream of what `source` produces.
    #[must_use]
    pub fn new(source: impl StreamSource<T> + 'static) -> Self {
        Self {
            source: Some(Box::new(source)),
        }
    }

    /// A stream of known pieces, for a fake.
    #[must_use]
    pub fn from_pieces(pieces: Vec<Result<T, GenAiError>>) -> Self
    where
        T: 'static,
    {
        Self::new(Ready(pieces.into_iter()))
    }

    /// The next piece, or `None` when the reply ended. After an error it
    /// answers `None`.
    pub async fn next(&mut self) -> Option<Result<T, GenAiError>> {
        let piece: Result<Option<T>, GenAiError> = self.source.as_mut()?.next().await;
        if !matches!(piece, Ok(Some(_))) {
            self.source = None;
        }
        piece.transpose()
    }

    /// Every piece.
    ///
    /// # Errors
    ///
    /// The first error; the pieces before it are lost.
    pub async fn collect(mut self) -> Result<Vec<T>, GenAiError> {
        let mut pieces: Vec<T> = Vec::new();
        while let Some(piece) = self.next().await {
            pieces.push(piece?);
        }
        Ok(pieces)
    }
}

/// One event of
/// [`stream_chat_with_tools`](super::ToolStreamingBackend::stream_chat_with_tools).
#[derive(Debug, Clone, PartialEq)]
pub enum ChatStreamEvent {
    /// A piece of the text, never empty: Python's `StreamTextDelta`.
    TextDelta(String),
    /// The tools the model asked for, the last event of a generation:
    /// Python's `StreamToolCalls`.
    ToolCalls(Vec<ToolCall>),
}
