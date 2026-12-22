//! The tool calls a model hands back, native or written as JSON in the
//! reply: Python's `agents._tool_calls`.

use serde_json::{Map, Value};

use super::json_text::{JsonText, loads};
use crate::genai::{ToolArguments, ToolCall};
use crate::python::{is_python_whitespace, strip};

/// The arguments of a call as an object. Anything else is an error for the
/// model to read, never an empty object: a tool run with no arguments fails
/// far from the cause.
pub(super) fn parse_arguments(raw: &ToolArguments) -> Result<Map<String, Value>, String> {
    match raw {
        ToolArguments::Object(arguments) => Ok(arguments.clone()),
        ToolArguments::Text(text) if text.is_empty() => Ok(Map::new()),
        ToolArguments::Text(text) => match loads(text) {
            Ok(Value::Object(arguments)) => Ok(arguments),
            Ok(_) => Err("arguments must be a JSON object".to_owned()),
            Err(error) => Err(format!("arguments are not valid JSON: {error}")),
        },
    }
}

/// The content of a reply that is one Markdown fence and nothing else.
fn unfence(text: &str) -> Option<&str> {
    let (info, body) = text.strip_prefix("```")?.split_once('\n')?;
    let info: &str = info.strip_suffix('\r').unwrap_or(info);
    let language: &str = info.trim_end_matches([' ', '\t']);
    language
        .chars()
        .all(|character| character.is_ascii_alphanumeric() || matches!(character, '_' | '-'))
        .then(|| body.strip_suffix("```"))
        .flatten()
}

/// The JSON values of `text`, separated by whitespace, the top-level lists
/// flattened; `None` when anything else is there.
fn decode_values(text: &str) -> Option<Vec<Value>> {
    let source: JsonText = JsonText::new(text);
    let mut entries: Vec<Value> = Vec::new();
    let mut position: usize = 0;
    while let Some(character) = source.get(position) {
        if !matches!(character, '{' | '[') {
            return None;
        }
        let (value, end) = source.raw_decode(position).ok()?;
        match value {
            Value::Array(items) => entries.extend(items),
            other => entries.push(other),
        }
        position = end;
        while source.get(position).is_some_and(is_python_whitespace) {
            position += 1;
        }
    }
    Some(entries)
}

/// Read tool calls a model wrote as JSON in its reply.
///
/// The whole reply, or the content of its single fence, must be calls to
/// tools in `tool_names`: one `{"name", "arguments"}`, a list of them, or
/// several one after the other. One entry that is not makes the whole reply
/// plain text.
pub(super) fn parse_text_tool_calls(content: &str, tool_names: &[&str]) -> Vec<ToolCall> {
    let text: &str = strip(content);
    if text.is_empty() || tool_names.is_empty() {
        return Vec::new();
    }
    let text: &str = unfence(text).map_or(text, strip);
    decode_values(text)
        .and_then(|entries| {
            entries
                .into_iter()
                .map(|entry| text_call(entry, tool_names))
                .collect::<Option<Vec<ToolCall>>>()
        })
        .unwrap_or_default()
}

fn text_call(entry: Value, tool_names: &[&str]) -> Option<ToolCall> {
    let Value::Object(mut entry) = entry else {
        return None;
    };
    let arguments: ToolArguments = match entry.shift_remove("arguments")? {
        Value::Object(arguments) => ToolArguments::Object(arguments),
        Value::String(text) => ToolArguments::Text(text),
        _ => return None,
    };
    let name: &str = entry.get("name")?.as_str()?;
    if !tool_names.contains(&name) {
        return None;
    }
    let arguments: Map<String, Value> = parse_arguments(&arguments).ok()?;
    Some(ToolCall::new(name, ToolArguments::Object(arguments)))
}
