//! The turns of a conversation: the message dictionaries of Python's
//! `genai`, as closed types.

use std::fmt;

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::{Map, Value};

use crate::python::{dumps_ascii, is_truthy, str_value};

/// Who a turn belongs to.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum ChatRole {
    /// `system`: the instruction.
    System,
    /// `user`.
    User,
    /// `assistant`: a reply of the model.
    Assistant,
    /// `tool`: the result of a tool the model called.
    Tool,
    /// A role this list does not name (`developer`), sent as it is.
    Other(String),
}

impl ChatRole {
    /// The role as it goes in the message.
    #[must_use]
    pub fn as_str(&self) -> &str {
        match self {
            Self::System => "system",
            Self::User => "user",
            Self::Assistant => "assistant",
            Self::Tool => "tool",
            Self::Other(role) => role,
        }
    }
}

impl From<&str> for ChatRole {
    fn from(role: &str) -> Self {
        match role {
            "system" => Self::System,
            "user" => Self::User,
            "assistant" => Self::Assistant,
            "tool" => Self::Tool,
            other => Self::Other(other.to_owned()),
        }
    }
}

impl fmt::Display for ChatRole {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// What a turn says.
///
/// A part stays JSON: next to the shapes [`image_part`](super::image_part)
/// and [`document_part`](super::document_part) build, a provider's own
/// blocks go through untouched.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(untagged)]
pub enum MessageContent {
    /// Plain text.
    Text(String),
    /// Text, image and document parts.
    Parts(Vec<Value>),
}

impl From<&str> for MessageContent {
    fn from(text: &str) -> Self {
        Self::Text(text.to_owned())
    }
}

impl From<String> for MessageContent {
    fn from(text: String) -> Self {
        Self::Text(text)
    }
}

impl From<Vec<Value>> for MessageContent {
    fn from(parts: Vec<Value>) -> Self {
        Self::Parts(parts)
    }
}

/// The arguments of a [`ToolCall`], as the provider wrote them.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(untagged)]
pub enum ToolArguments {
    /// A decoded object: Ollama and Anthropic.
    Object(Map<String, Value>),
    /// JSON text, which may be malformed: the `OpenAI` wire.
    Text(String),
}

impl Default for ToolArguments {
    fn default() -> Self {
        Self::Object(Map::new())
    }
}

impl ToolArguments {
    fn from_value(value: Option<&Value>) -> Self {
        match value {
            Some(Value::Object(arguments)) => Self::Object(arguments.clone()),
            Some(Value::String(text)) => Self::Text(text.clone()),
            Some(other) if is_truthy(other) => Self::Text(dumps_ascii(other, false)),
            _ => Self::default(),
        }
    }

    /// The arguments as JSON text, the way the `OpenAI` wire carries them.
    #[must_use]
    pub fn to_json_text(&self) -> String {
        match self {
            Self::Object(arguments) => dumps_ascii(&Value::Object(arguments.clone()), false),
            Self::Text(text) => text.clone(),
        }
    }
}

/// A tool the model asked for.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ToolCall {
    /// The provider's id, which the result answers with
    /// [`ChatMessage::tool_call_id`]. Ollama sends none.
    pub id: Option<String>,
    /// `function`, when the provider says it.
    pub kind: Option<String>,
    /// The tool's name.
    pub name: String,
    /// The arguments.
    pub arguments: ToolArguments,
    /// Any other key of the call, kept. One inside `function` (Ollama's
    /// `index`) is under `function` here too.
    pub extra: Map<String, Value>,
}

impl ToolCall {
    /// A call without an id.
    #[must_use]
    pub fn new(name: impl Into<String>, arguments: ToolArguments) -> Self {
        Self {
            name: name.into(),
            arguments,
            ..Self::default()
        }
    }

    /// Read `{"id", "type", "function": {"name", "arguments"}}`. What is
    /// missing or of another type becomes the empty value: the model wrote
    /// it, and the caller answers it instead of failing.
    #[must_use]
    pub fn from_value(value: &Value) -> Self {
        let mut extra: Map<String, Value> = value.as_object().cloned().unwrap_or_default();
        let id: Option<String> = present(extra.shift_remove("id").as_ref());
        let kind: Option<String> = present(extra.shift_remove("type").as_ref());
        let mut function: Map<String, Value> = match extra.shift_remove("function") {
            Some(Value::Object(function)) => function,
            _ => Map::new(),
        };
        let name: Option<String> = present(function.shift_remove("name").as_ref());
        let arguments: ToolArguments =
            ToolArguments::from_value(function.shift_remove("arguments").as_ref());
        if !function.is_empty() {
            extra.insert("function".to_owned(), Value::Object(function));
        }
        Self {
            id,
            kind,
            name: name.unwrap_or_default(),
            arguments,
            extra,
        }
    }

    /// The call as JSON, in the shape [`from_value`](Self::from_value)
    /// reads.
    #[must_use]
    pub fn to_value(&self) -> Value {
        self.with_arguments(match &self.arguments {
            ToolArguments::Object(arguments) => Value::Object(arguments.clone()),
            ToolArguments::Text(text) => Value::from(text.as_str()),
        })
    }

    /// The call as JSON with these `arguments`.
    pub(super) fn with_arguments(&self, arguments: Value) -> Value {
        let mut call: Map<String, Value> = Map::new();
        if let Some(id) = &self.id {
            call.insert("id".to_owned(), Value::from(id.as_str()));
        }
        if let Some(kind) = &self.kind {
            call.insert("type".to_owned(), Value::from(kind.as_str()));
        }
        let mut extra: Map<String, Value> = self.extra.clone();
        let mut function: Map<String, Value> = match extra.shift_remove("function") {
            Some(Value::Object(function)) => function,
            _ => Map::new(),
        };
        function.insert("name".to_owned(), Value::from(self.name.as_str()));
        function.insert("arguments".to_owned(), arguments);
        call.insert("function".to_owned(), Value::Object(function));
        call.extend(extra);
        Value::Object(call)
    }
}

/// A truthy value as Python's `str()` writes it.
fn present(value: Option<&Value>) -> Option<String> {
    value.filter(|value| is_truthy(value)).map(str_value)
}

/// One turn of a conversation.
///
/// It serializes to the message dictionary Python passes around, and reads
/// one back without losing a key: what has no field here stays in
/// [`extra`](Self::extra).
///
/// ```
/// use tempest_rust_sdk::genai::ChatMessage;
///
/// let messages: Vec<ChatMessage> = vec![
///     ChatMessage::system("Answer in Portuguese."),
///     ChatMessage::user("What is Pix?"),
/// ];
/// assert_eq!(
///     serde_json::to_string(&messages[1]).unwrap(),
///     r#"{"role":"user","content":"What is Pix?"}"#,
/// );
/// ```
#[derive(Debug, Clone, PartialEq)]
pub struct ChatMessage {
    /// Who speaks.
    pub role: ChatRole,
    /// What it says; `None` is JSON `null`.
    pub content: Option<MessageContent>,
    /// The tools an `assistant` turn asked for.
    pub tool_calls: Vec<ToolCall>,
    /// The call a `tool` turn answers.
    pub tool_call_id: Option<String>,
    /// Any other key (`name`, Ollama's `images`, a provider's own).
    pub extra: Map<String, Value>,
}

impl ChatMessage {
    /// A turn of `role`.
    #[must_use]
    pub fn new(role: ChatRole, content: impl Into<MessageContent>) -> Self {
        Self {
            role,
            content: Some(content.into()),
            tool_calls: Vec::new(),
            tool_call_id: None,
            extra: Map::new(),
        }
    }

    /// A `system` turn.
    #[must_use]
    pub fn system(content: impl Into<MessageContent>) -> Self {
        Self::new(ChatRole::System, content)
    }

    /// A `user` turn.
    #[must_use]
    pub fn user(content: impl Into<MessageContent>) -> Self {
        Self::new(ChatRole::User, content)
    }

    /// An `assistant` turn.
    #[must_use]
    pub fn assistant(content: impl Into<MessageContent>) -> Self {
        Self::new(ChatRole::Assistant, content)
    }

    /// The result of a tool. `tool_call_id` is the id of the
    /// [`ToolCall`] it answers, when the provider gave one.
    #[must_use]
    pub fn tool(content: impl Into<MessageContent>, tool_call_id: Option<String>) -> Self {
        Self {
            tool_call_id,
            ..Self::new(ChatRole::Tool, content)
        }
    }

    /// The text of the turn, its text parts joined.
    #[must_use]
    pub fn text(&self) -> String {
        match &self.content {
            None => String::new(),
            Some(MessageContent::Text(text)) => text.clone(),
            Some(MessageContent::Parts(parts)) => parts
                .iter()
                .filter_map(|part| match part {
                    Value::String(text) => Some(text.clone()),
                    Value::Object(part) if part.get("type").is_some_and(|kind| kind == "text") => {
                        present(part.get("text"))
                    }
                    _ => None,
                })
                .collect(),
        }
    }

    /// Read a message dictionary. A missing role is `user`.
    #[must_use]
    pub fn from_object(mut message: Map<String, Value>) -> Self {
        let role: String =
            present(message.shift_remove("role").as_ref()).unwrap_or_else(|| "user".to_owned());
        let content: Option<MessageContent> = match message.shift_remove("content") {
            None | Some(Value::Null) => None,
            Some(Value::String(text)) => Some(MessageContent::Text(text)),
            Some(Value::Array(parts)) => Some(MessageContent::Parts(parts)),
            Some(other) => Some(MessageContent::Text(str_value(&other))),
        };
        let tool_calls: Vec<ToolCall> = match message.shift_remove("tool_calls") {
            Some(Value::Array(calls)) => calls.iter().map(ToolCall::from_value).collect(),
            _ => Vec::new(),
        };
        Self {
            role: ChatRole::from(role.as_str()),
            content,
            tool_calls,
            tool_call_id: present(message.shift_remove("tool_call_id").as_ref()),
            extra: message,
        }
    }

    /// The message dictionary, each tool call written by `call`.
    pub(super) fn to_object(&self, call: impl Fn(&ToolCall) -> Value) -> Map<String, Value> {
        let content: Value = match &self.content {
            None => Value::Null,
            Some(MessageContent::Text(text)) => Value::from(text.as_str()),
            Some(MessageContent::Parts(parts)) => Value::Array(parts.clone()),
        };
        let mut message: Map<String, Value> = Map::from_iter([
            ("role".to_owned(), Value::from(self.role.as_str())),
            ("content".to_owned(), content),
        ]);
        if !self.tool_calls.is_empty() {
            message.insert(
                "tool_calls".to_owned(),
                Value::Array(self.tool_calls.iter().map(call).collect()),
            );
        }
        if let Some(id) = &self.tool_call_id {
            message.insert("tool_call_id".to_owned(), Value::from(id.as_str()));
        }
        message.extend(self.extra.clone());
        message
    }
}

impl Serialize for ChatMessage {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.to_object(ToolCall::to_value).serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for ChatMessage {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Map::deserialize(deserializer).map(Self::from_object)
    }
}

impl Serialize for ToolCall {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.to_value().serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for ToolCall {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Map::deserialize(deserializer).map(|call| Self::from_value(&Value::Object(call)))
    }
}
