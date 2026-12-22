//! The `OpenAI` wire: messages out, replies and pieces in.

use std::collections::BTreeMap;

use serde_json::{Map, Value};

use super::http::{Body, EventReader, Step};
use crate::genai::{
    ChatMessage, ChatStreamEvent, HostedApiError, MessageContent, ToolArguments, ToolCall,
    is_document_part, stream_error,
};
use crate::python::{is_truthy, str_value};

/// Python's `str(value or "")`.
pub(super) fn text_or_empty(value: Option<&Value>) -> String {
    value
        .filter(|value| is_truthy(value))
        .map(str_value)
        .unwrap_or_default()
}

/// Whether a message carries a document.
pub(super) fn carries_document(messages: &[ChatMessage]) -> bool {
    messages.iter().any(|message| {
        matches!(&message.content, Some(MessageContent::Parts(parts)) if parts.iter().any(is_document_part))
    })
}

/// The messages as the wire wants them: the arguments of a tool call as
/// JSON text, its `type` always there.
pub(super) fn wire_messages(messages: &[ChatMessage]) -> Value {
    let call = |call: &ToolCall| -> Value {
        let mut wire: Value = call.with_arguments(Value::from(call.arguments.to_json_text()));
        if call.kind.is_none()
            && let Some(wire) = wire.as_object_mut()
        {
            wire.insert("type".to_owned(), Value::from("function"));
        }
        wire
    };
    messages
        .iter()
        .map(|message| Value::Object(message.to_object(call)))
        .collect()
}

/// The first choice of a reply.
pub(super) fn first_choice(payload: &Body) -> Option<&Value> {
    payload.get("choices")?.get(0)
}

/// The text of a reply.
pub(super) fn content(payload: &Body) -> String {
    text_or_empty(first_choice(payload).and_then(|choice| choice.pointer("/message/content")))
}

/// The error a server put in a stream already open, as compatible servers
/// do: `{"error": {"message", "type", "code"}}`.
fn reported_error(provider: &str, event: &Body) -> Option<HostedApiError> {
    let error: &Value = event.get("error").filter(|error| is_truthy(error))?;
    let kind: String = text_or_empty(error.get("type"));
    let kind: &str = if kind.is_empty() { "api_error" } else { &kind };
    let detail: String = if error.is_object() {
        text_or_empty(error.get("message"))
    } else {
        str_value(error)
    };
    Some(stream_error(provider, kind, &detail))
}

/// The `delta` of an event, or nothing for the usage chunk, whose
/// `choices` is empty.
fn delta<'a>(provider: &str, event: &'a Body) -> Result<Option<&'a Value>, HostedApiError> {
    if let Some(error) = reported_error(provider, event) {
        return Err(error);
    }
    Ok(first_choice(event).and_then(|choice| choice.get("delta")))
}

/// Reads the text of a streamed reply.
pub(super) struct TextReader {
    pub(super) provider: String,
}

impl EventReader<String> for TextReader {
    fn read(&mut self, event: Body) -> Result<Step<String>, HostedApiError> {
        let text: String =
            text_or_empty(delta(&self.provider, &event)?.and_then(|delta| delta.get("content")));
        Ok(if text.is_empty() {
            Step::Skip
        } else {
            Step::Piece(text)
        })
    }
}

/// Reads the text of a streamed reply and puts its tool calls together.
pub(super) struct ToolReader {
    pub(super) provider: String,
    pub(super) calls: BTreeMap<i64, ToolCall>,
}

impl ToolReader {
    /// Add one fragment to its call. The id comes once, the name and the
    /// arguments in pieces.
    fn merge(&mut self, fragment: &Value) {
        let index: i64 = fragment.get("index").and_then(Value::as_i64).unwrap_or(0);
        let call: &mut ToolCall = self.calls.entry(index).or_insert_with(|| ToolCall {
            kind: Some("function".to_owned()),
            arguments: ToolArguments::Text(String::new()),
            ..ToolCall::default()
        });
        let piece: ToolCall = ToolCall::from_value(fragment);
        call.id = piece.id.or_else(|| call.id.take());
        call.kind = piece.kind.or_else(|| call.kind.take());
        call.name.push_str(&piece.name);
        match fragment.pointer("/function/arguments") {
            Some(Value::String(text)) => {
                if let ToolArguments::Text(arguments) = &mut call.arguments {
                    arguments.push_str(text);
                }
            }
            Some(Value::Object(_)) => {
                call.arguments = ToolArguments::Text(piece.arguments.to_json_text());
            }
            _ => {}
        }
    }
}

impl EventReader<ChatStreamEvent> for ToolReader {
    fn read(&mut self, event: Body) -> Result<Step<ChatStreamEvent>, HostedApiError> {
        let Some(delta) = delta(&self.provider, &event)? else {
            return Ok(Step::Skip);
        };
        if let Some(Value::Array(fragments)) = delta.get("tool_calls") {
            for fragment in fragments {
                self.merge(fragment);
            }
        }
        let text: String = text_or_empty(delta.get("content"));
        Ok(if text.is_empty() {
            Step::Skip
        } else {
            Step::Piece(ChatStreamEvent::TextDelta(text))
        })
    }

    fn finish(&mut self) -> Option<ChatStreamEvent> {
        let calls: Vec<ToolCall> = std::mem::take(&mut self.calls).into_values().collect();
        (!calls.is_empty()).then_some(ChatStreamEvent::ToolCalls(calls))
    }
}

/// The `assistant` turn of a reply that may call tools.
pub(super) fn assistant_turn(payload: &Body) -> ChatMessage {
    let mut message: Map<String, Value> = first_choice(payload)
        .and_then(|choice| choice.get("message"))
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    message.insert("role".to_owned(), Value::from("assistant"));
    let text: String = text_or_empty(message.get("content"));
    message.insert("content".to_owned(), Value::from(text));
    ChatMessage::from_object(message)
}
