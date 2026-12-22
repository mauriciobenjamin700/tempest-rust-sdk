//! The Messages API: conversations, parts and tools translated to it.

use std::collections::VecDeque;

use serde_json::{Map, Value, json};

use super::http::{Body, EventReader, Step};
use super::openai_wire::text_or_empty;
use crate::genai::tokens::token_count;
use crate::genai::{
    ChatMessage, ChatRole, GenAiError, HostedApiError, MessageContent, TokenUsage, ToolArguments,
    is_document_part, stream_error,
};
use crate::python::is_truthy;

/// Split a `data:<media_type>;base64,<data>` URL, or `None` when it is not
/// base64.
fn base64_source(url: &str) -> Option<Value> {
    let (header, data) = url.strip_prefix("data:")?.split_once(',')?;
    let media_type: &str = header.strip_suffix(";base64")?;
    (!media_type.contains(';') && !data.is_empty())
        .then(|| json!({"type": "base64", "media_type": media_type, "data": data}))
}

/// The `image` block of an [`image_part`](crate::genai::image_part), or of
/// an `image_url` part with a web address.
///
/// # Errors
///
/// [`GenAiError::Invalid`] without a URL, or with a `data:` one that is not
/// base64.
pub fn to_anthropic_image(part: &Value) -> Result<Value, GenAiError> {
    let raw: Option<&Value> = part.get("image_url");
    let url: String = text_or_empty(match raw {
        Some(Value::Object(image)) => image.get("url"),
        other => other,
    });
    if url.is_empty() {
        return Err(GenAiError::Invalid(
            "image_url part without a url".to_owned(),
        ));
    }
    if !url.starts_with("data:") {
        return Ok(json!({"type": "image", "source": {"type": "url", "url": url}}));
    }
    let source: Value = base64_source(&url)
        .ok_or_else(|| GenAiError::Invalid("image data URL must be base64-encoded".to_owned()))?;
    Ok(json!({"type": "image", "source": source}))
}

/// The `document` block of a [`document_part`](crate::genai::document_part),
/// its file name as the title.
///
/// # Errors
///
/// [`GenAiError::Invalid`] without the bytes: Anthropic cannot read an
/// `OpenAI` file id.
pub fn to_anthropic_document(part: &Value) -> Result<Value, GenAiError> {
    let url: String = text_or_empty(part.pointer("/file/file_data"));
    if url.is_empty() {
        return Err(GenAiError::Invalid(
            "file part without file_data; Anthropic cannot read an OpenAI file_id. Build the \
             part with document_part(bytes)."
                .to_owned(),
        ));
    }
    if !url.starts_with("data:") {
        return Err(GenAiError::Invalid(
            "file_data must be a data:<media_type>;base64 URL".to_owned(),
        ));
    }
    let source: Value = base64_source(&url)
        .ok_or_else(|| GenAiError::Invalid("file_data URL must be base64-encoded".to_owned()))?;
    let mut block: Value = json!({"type": "document", "source": source});
    let filename: String = text_or_empty(part.pointer("/file/filename"));
    if !filename.is_empty() {
        block["title"] = Value::from(filename);
    }
    Ok(block)
}

fn is_image(part: &Value) -> bool {
    part.get("type").is_some_and(|kind| kind == "image_url")
}

/// The content of a turn: parts translated, blocks of the API kept.
fn translate_content(message: &ChatMessage) -> Result<Value, GenAiError> {
    let Some(MessageContent::Parts(parts)) = &message.content else {
        return Ok(Value::from(message.text()));
    };
    if parts
        .iter()
        .any(|part| is_image(part) || is_document_part(part))
    {
        let mut blocks: Vec<Value> = Vec::with_capacity(parts.len());
        for part in parts {
            match part {
                Value::String(text) => blocks.push(json!({"type": "text", "text": text})),
                part if is_image(part) => blocks.push(to_anthropic_image(part)?),
                part if is_document_part(part) => blocks.push(to_anthropic_document(part)?),
                Value::Object(_) => blocks.push(part.clone()),
                _ => {}
            }
        }
        return Ok(Value::Array(blocks));
    }
    Ok(if parts.iter().all(|part| part.get("type").is_some()) {
        Value::Array(parts.clone())
    } else {
        Value::from(message.text())
    })
}

/// The arguments of a call as an object; what cannot be read is empty.
pub(super) fn arguments(raw: &ToolArguments) -> Map<String, Value> {
    match raw {
        ToolArguments::Object(arguments) => arguments.clone(),
        ToolArguments::Text(text) => match serde_json::from_str(text) {
            Ok(Value::Object(arguments)) => arguments,
            _ => Map::new(),
        },
    }
}

/// Ids for calls whose provider sent none, and the calls still without a
/// result. An empty id is no id.
#[derive(Default)]
struct CallIds {
    pending: VecDeque<String>,
    counter: usize,
}

impl CallIds {
    fn invent(&mut self) -> String {
        self.counter += 1;
        format!("call_{}", self.counter)
    }

    fn asked(&mut self, id: Option<&String>) -> String {
        let id: String = match id.filter(|id| !id.is_empty()) {
            Some(id) => id.clone(),
            None => self.invent(),
        };
        self.pending.push_back(id.clone());
        id
    }

    fn answered(&mut self, id: Option<&String>) -> String {
        if let Some(id) = id.filter(|id| !id.is_empty()) {
            if let Some(position) = self.pending.iter().position(|pending| pending == id) {
                self.pending.remove(position);
            }
            return id.clone();
        }
        self.pending.pop_front().unwrap_or_else(|| self.invent())
    }
}

/// Whether the last turn is a run of tool results, which the next result
/// joins: the API wants them in one `user` turn.
fn open_results(turns: &mut [Value]) -> Option<&mut Vec<Value>> {
    let last: &mut Value = turns.last_mut()?;
    if last["role"] != "user" {
        return None;
    }
    last["content"].as_array_mut().filter(|blocks| {
        !blocks.is_empty() && blocks.iter().all(|block| block["type"] == "tool_result")
    })
}

/// The `system` text and the `messages` of the Messages API.
///
/// The `system` turns become one text; a `tool` turn becomes a
/// `tool_result` block paired with its call, by id or by order when the
/// history has no ids.
///
/// # Errors
///
/// [`GenAiError::Invalid`] for an image or a document that cannot be
/// translated.
pub fn to_anthropic_messages(
    messages: &[ChatMessage],
) -> Result<(Option<String>, Vec<Value>), GenAiError> {
    let mut system: Vec<String> = Vec::new();
    let mut turns: Vec<Value> = Vec::new();
    let mut ids: CallIds = CallIds::default();
    for message in messages {
        match &message.role {
            ChatRole::System => {
                let text: String = message.text();
                if !text.is_empty() {
                    system.push(text);
                }
            }
            ChatRole::Tool => {
                let block: Value = json!({
                    "type": "tool_result",
                    "tool_use_id": ids.answered(message.tool_call_id.as_ref()),
                    "content": message.text(),
                });
                if let Some(blocks) = open_results(&mut turns) {
                    blocks.push(block);
                } else {
                    turns.push(json!({"role": "user", "content": [block]}));
                }
            }
            ChatRole::Assistant if !message.tool_calls.is_empty() => {
                let text: String = message.text();
                let mut blocks: Vec<Value> = Vec::new();
                if !text.is_empty() {
                    blocks.push(json!({"type": "text", "text": text}));
                }
                for call in &message.tool_calls {
                    blocks.push(json!({
                        "type": "tool_use",
                        "id": ids.asked(call.id.as_ref()),
                        "name": call.name,
                        "input": arguments(&call.arguments),
                    }));
                }
                turns.push(json!({"role": "assistant", "content": blocks}));
            }
            role => turns.push(json!({
                "role": role.as_str(),
                "content": translate_content(message)?,
            })),
        }
    }
    let system: Option<String> = (!system.is_empty()).then(|| system.join("\n\n"));
    Ok((system, turns))
}

/// Tools in the `OpenAI` shape as the Messages API declares them. One that
/// already has an `input_schema` is kept.
#[must_use]
pub fn to_anthropic_tools(tools: &[Value]) -> Vec<Value> {
    tools
        .iter()
        .map(|spec| {
            if spec.get("input_schema").is_some() {
                return spec.clone();
            }
            let filled = |value: &&Value| is_truthy(value);
            let function: &Value = spec.get("function").filter(filled).unwrap_or(spec);
            let mut tool: Value = json!({
                "name": text_or_empty(function.get("name")),
                "input_schema": function
                    .get("parameters")
                    .filter(filled)
                    .cloned()
                    .unwrap_or_else(|| json!({"type": "object", "properties": {}})),
            });
            let description: String = text_or_empty(function.get("description"));
            if !description.is_empty() {
                tool["description"] = Value::from(description);
            }
            tool
        })
        .collect()
}

/// Read the `usage` of the Messages API. Its `input_tokens` leaves the
/// cached ones out; here they are counted in, as everywhere else.
#[must_use]
pub fn anthropic_usage(payload: Option<&Value>) -> Option<TokenUsage> {
    let payload: &Map<String, Value> = payload?.as_object()?;
    let cache_write_tokens: u64 = token_count(payload.get("cache_creation_input_tokens"));
    let cache_hit_tokens: u64 = token_count(payload.get("cache_read_input_tokens"));
    let output_tokens: u64 = token_count(payload.get("output_tokens"));
    let input_tokens: u64 = token_count(payload.get("input_tokens"))
        .saturating_add(cache_write_tokens)
        .saturating_add(cache_hit_tokens);
    Some(TokenUsage {
        input_tokens,
        output_tokens,
        total_tokens: input_tokens.saturating_add(output_tokens),
        cache_hit_tokens,
        cache_write_tokens,
    })
}

/// Reads the text of a streamed reply.
pub(super) struct AnthropicReader;

impl EventReader<String> for AnthropicReader {
    fn read(&mut self, event: Body) -> Result<Step<String>, HostedApiError> {
        let kind: &str = event.get("type").and_then(Value::as_str).unwrap_or("");
        let field = |name: &str| -> String {
            text_or_empty(event.get("error").and_then(|error| error.get(name)))
        };
        match kind {
            "error" => {
                let error_type: String = field("type");
                let error_type: &str = if error_type.is_empty() {
                    "api_error"
                } else {
                    &error_type
                };
                Err(stream_error(
                    super::ANTHROPIC_PROVIDER,
                    error_type,
                    &field("message"),
                ))
            }
            "message_stop" => Ok(Step::Stop),
            "content_block_delta" => {
                let delta: Option<&Value> = event
                    .get("delta")
                    .filter(|delta| delta["type"] == "text_delta");
                let text: String = text_or_empty(delta.and_then(|delta| delta.get("text")));
                Ok(if text.is_empty() {
                    Step::Skip
                } else {
                    Step::Piece(text)
                })
            }
            _ => Ok(Step::Skip),
        }
    }
}
