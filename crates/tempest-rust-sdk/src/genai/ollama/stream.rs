//! A reply in pieces.

use std::sync::Arc;

use serde_json::Value;

use super::ndjson::NdjsonLines;
use super::requests::{Call, Endpoint, Engine};
use super::truncation::requested_window;
use super::{Body, OllamaError};
use crate::core::BoxFuture;
use crate::genai::{ChatStreamEvent, GenAiError, GenAiFuture, GenAiStream, StreamSource, ToolCall};
use crate::http_client::ByteStream;
use crate::python::is_truthy;

/// Reads the lines of one kind of reply.
trait LineReader<T>: Send {
    /// The piece in `line`, if there is one.
    fn read(&mut self, line: &Body) -> Option<T>;

    /// What is left to say after the last line.
    fn finish(&mut self) -> Option<T> {
        None
    }
}

/// The text of the reply.
struct TextReader(Endpoint);

impl LineReader<String> for TextReader {
    fn read(&mut self, line: &Body) -> Option<String> {
        Some(self.0.text(line)).filter(|piece| !piece.is_empty())
    }
}

/// The text of the reply, and the tools it asks for at the end.
#[derive(Default)]
struct EventReader {
    calls: Vec<ToolCall>,
}

impl LineReader<ChatStreamEvent> for EventReader {
    fn read(&mut self, line: &Body) -> Option<ChatStreamEvent> {
        if let Some(Value::Array(calls)) = line
            .get("message")
            .and_then(|message| message.get("tool_calls"))
        {
            self.calls.extend(calls.iter().map(ToolCall::from_value));
        }
        Some(Endpoint::Chat.text(line))
            .filter(|piece| !piece.is_empty())
            .map(ChatStreamEvent::TextDelta)
    }

    fn finish(&mut self) -> Option<ChatStreamEvent> {
        (!self.calls.is_empty())
            .then(|| ChatStreamEvent::ToolCalls(std::mem::take(&mut self.calls)))
    }
}

/// Where a stream is.
enum State {
    /// The request; it goes out when this is first awaited.
    Opening(BoxFuture<'static, Result<ByteStream, GenAiError>>),
    /// Reading the reply. Dropping it closes the connection.
    Reading(Box<NdjsonLines>),
    /// The last line was read, and is still to be checked for a cut prompt.
    Closing(Body),
    /// Nothing is left.
    Ended,
}

/// A reply read line by line.
struct ReplyStream<R> {
    engine: Arc<Engine>,
    window: Option<u64>,
    state: State,
    reader: R,
}

impl<T: Send, R: LineReader<T>> StreamSource<T> for ReplyStream<R> {
    fn next(&mut self) -> GenAiFuture<'_, Option<T>> {
        Box::pin(async move {
            loop {
                match &mut self.state {
                    State::Opening(request) => {
                        self.state = State::Reading(Box::new(NdjsonLines::new(request.await?)));
                    }
                    State::Reading(lines) => {
                        let line: Vec<u8> = lines
                            .next()
                            .await
                            .map_err(|error| self.engine.daemon.failure(error))?
                            .ok_or_else(|| OllamaError::interrupted(&self.engine.daemon.model))?;
                        let line: Body = self.engine.daemon.decode(&line)?;
                        let piece: Option<T> = self.reader.read(&line);
                        if line.get("done").is_some_and(is_truthy) {
                            self.state = State::Closing(line);
                        }
                        if piece.is_some() {
                            return Ok(piece);
                        }
                    }
                    State::Closing(last) => {
                        self.engine.warn_if_truncated(self.window, last).await;
                        self.state = State::Ended;
                        return Ok(self.reader.finish());
                    }
                    State::Ended => return Ok(None),
                }
            }
        })
    }
}

/// The reply to the body `payload` builds from the call. A call that is
/// refused is the error of the first `next`.
fn open<T: Send + 'static>(
    engine: &Arc<Engine>,
    endpoint: Endpoint,
    call: Result<Call, GenAiError>,
    payload: impl FnOnce(&Call) -> Body,
    reader: impl LineReader<T> + 'static,
) -> GenAiStream<T> {
    let payload: Body = match call {
        Ok(call) => payload(&call),
        Err(error) => return GenAiStream::from_pieces(vec![Err(error)]),
    };
    let window: Option<u64> = requested_window(&payload);
    let sender: Arc<Engine> = Arc::clone(engine);
    GenAiStream::new(ReplyStream {
        engine: Arc::clone(engine),
        window,
        state: State::Opening(Box::pin(async move {
            sender.daemon.stream(endpoint.path(), payload).await
        })),
        reader,
    })
}

/// A reply as text.
pub(super) fn text_stream(
    engine: &Arc<Engine>,
    endpoint: Endpoint,
    call: Result<Call, GenAiError>,
    payload: impl FnOnce(&Call) -> Body,
) -> GenAiStream<String> {
    open(engine, endpoint, call, payload, TextReader(endpoint))
}

/// A reply of `/api/chat` as text and tool calls.
pub(super) fn event_stream(
    engine: &Arc<Engine>,
    call: Result<Call, GenAiError>,
    payload: impl FnOnce(&Call) -> Body,
) -> GenAiStream<ChatStreamEvent> {
    open(
        engine,
        Endpoint::Chat,
        call,
        payload,
        EventReader::default(),
    )
}
