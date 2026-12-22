//! What goes in and out of the pipeline: Python's `_pipeline_types`.

use std::fmt;

use serde::Serialize;
use serde_json::{Map, Value, json};

use crate::genai::rag::{MemoryHit, SearchResult};
use crate::genai::{ChatMessage, ChatRole, ToolError};
use crate::schemas::Loc;
use crate::schemas::input::{FromInput, InputErrors, JsonSchemaGenerator, literal};

/// When a streamed reply is moderated.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum StreamModeration {
    /// Check the text so far before each piece goes out. The pieces before
    /// the flagged one were already sent.
    #[default]
    Incremental,
    /// Hold the reply, check it once and send it whole: nothing flagged
    /// ever leaves, and nothing arrives before the end.
    Buffered,
}

/// Who wrote a turn of the history a caller sends. There is no `system`:
/// the instructions are the service's.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum HistoryRole {
    /// The person.
    User,
    /// The model.
    Assistant,
}

impl HistoryRole {
    /// The role as messages and memories spell it.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Assistant => "assistant",
        }
    }
}

impl From<HistoryRole> for ChatRole {
    fn from(role: HistoryRole) -> Self {
        match role {
            HistoryRole::User => Self::User,
            HistoryRole::Assistant => Self::Assistant,
        }
    }
}

impl FromInput for HistoryRole {
    fn from_input(input: &Value, loc: &[Loc], errors: &mut InputErrors) -> Option<Self> {
        let choices: [(&str, Self); 2] = [
            (Self::User.as_str(), Self::User),
            (Self::Assistant.as_str(), Self::Assistant),
        ];
        literal(input, &choices, loc, errors)
    }

    fn json_schema(_generator: &mut JsonSchemaGenerator) -> Map<String, Value> {
        Map::from_iter([
            ("enum".to_owned(), json!(["user", "assistant"])),
            ("type".to_owned(), json!("string")),
        ])
    }
}

/// One turn for the pipeline to answer: the keyword arguments of Python's
/// `respond` and `stream`.
#[derive(Debug, Clone, PartialEq)]
pub struct AiChatRequest {
    /// Whose memory to read and write. `None` touches no memory. Take it
    /// from the session, never from the body of the request.
    pub user_id: Option<String>,
    /// The open conversation: its own turns are not recalled, and the new
    /// ones are remembered under it.
    pub chat_id: String,
    /// What the person said.
    pub content: String,
    /// The turns before it, oldest first.
    pub history: Vec<ChatMessage>,
    /// Images of the turn, base64, for a model that sees.
    pub images: Vec<String>,
    /// Search the web for `content` first. Nothing happens without
    /// [`web_search`](super::AiChatPipelineOptions).
    pub use_web_search: bool,
    /// Speak the reply. Only [`respond`](super::AiChatPipeline::respond)
    /// does, and only with a [`tts`](super::AiChatPipelineOptions::tts).
    pub speak: bool,
}

impl AiChatRequest {
    /// `content` in `chat_id`, from nobody in particular.
    #[must_use]
    pub fn new(chat_id: impl Into<String>, content: impl Into<String>) -> Self {
        Self {
            user_id: None,
            chat_id: chat_id.into(),
            content: content.into(),
            history: Vec::new(),
            images: Vec::new(),
            use_web_search: false,
            speak: false,
        }
    }
}

/// The answer to one turn.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct AiChatResult {
    /// What the assistant says.
    pub reply: String,
    /// The pages the web context came from.
    pub sources: Vec<SearchResult>,
    /// What was recalled from other conversations of the same person.
    pub memory_hits: Vec<MemoryHit>,
    /// The tools the model called, in order.
    pub tool_calls_made: Vec<String>,
    /// The reply as a WAV file, base64.
    pub audio_base64: Option<String>,
}

/// A tool of the pipeline failed, which ends the turn.
///
/// `Display` and `Debug` show the type of the failure and not its text,
/// which may carry a secret; that is in [`error`](Self::error).
#[derive(Debug)]
pub struct AiChatToolError {
    /// The name of the tool.
    pub tool: String,
    /// What it failed with.
    pub error: ToolError,
}

impl fmt::Display for AiChatToolError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "the tool '{}' failed with {}",
            self.tool,
            self.error.kind()
        )
    }
}

impl std::error::Error for AiChatToolError {}
