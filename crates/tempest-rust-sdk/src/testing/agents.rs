//! A model that says what you wrote, and checks on the run it drove:
//! Python's `agents.testing`.
//!
//! The script tests your tools and the wiring of the agent, without a
//! model. Whether a real model picks the right tool is another test, run
//! apart.

use std::collections::VecDeque;
use std::sync::{Mutex, MutexGuard, PoisonError};

use serde_json::{Map, Value};

use crate::agents::{AgentRun, AgentStep, StepKindEnum};
use crate::genai::{
    ChatBackend, ChatMessage, GenAiError, GenAiFuture, GenerationOptions, ToolArguments, ToolCall,
    ToolCallingBackend,
};

/// The model answers `content` and is done.
#[must_use]
pub fn replies(content: &str) -> ChatMessage {
    ChatMessage::assistant(content)
}

/// One call to the tool `name`. `arguments` that are not an object count
/// as none.
#[must_use]
pub fn tool_call(name: &str, arguments: Value) -> ToolCall {
    let arguments: Map<String, Value> = match arguments {
        Value::Object(arguments) => arguments,
        _ => Map::new(),
    };
    ToolCall::new(name, ToolArguments::Object(arguments))
}

/// The model asks for one tool.
#[must_use]
pub fn replies_with_tool(name: &str, arguments: Value) -> ChatMessage {
    replies_with_tools(vec![tool_call(name, arguments)], "")
}

/// The model asks for several tools in one turn, with `content` next to
/// them.
#[must_use]
pub fn replies_with_tools(calls: Vec<ToolCall>, content: &str) -> ChatMessage {
    ChatMessage {
        tool_calls: calls,
        ..ChatMessage::assistant(content)
    }
}

#[derive(Debug, Default)]
struct Seen {
    script: VecDeque<ChatMessage>,
    messages: Vec<Vec<ChatMessage>>,
    specs: Vec<Vec<String>>,
}

/// A backend that replays a script and keeps what it was sent.
///
/// ```
/// # tokio::runtime::Builder::new_current_thread().enable_time().build().unwrap().block_on(async {
/// use std::sync::Arc;
///
/// use serde_json::json;
/// use tempest_rust_sdk::agents::{
///     Agent, AgentContext, AgentOptions, AgentRun, SaveArtifactToolOptions, save_artifact_tool,
/// };
/// use tempest_rust_sdk::testing::{
///     ScriptedBackend, assert_artifact, assert_completed, assert_used_tools, replies,
///     replies_with_tool,
/// };
///
/// let model: Arc<ScriptedBackend> = Arc::new(ScriptedBackend::new(vec![
///     replies_with_tool("save_text", json!({"content": "Oi", "filename": "oi.txt"})),
///     replies("Saved."),
/// ]));
/// let agent: Agent = Agent::new(
///     model.clone(),
///     AgentOptions {
///         tools: vec![save_artifact_tool(SaveArtifactToolOptions::default())],
///         ..AgentOptions::default()
///     },
/// );
/// let run: AgentRun = agent.run("Say hi in a file.", AgentContext::default()).await;
/// assert_completed(&run);
/// assert_used_tools(&run, &["save_text"]);
/// assert_artifact(&run, "oi.txt", None);
/// assert!(model.exhausted());
/// # });
/// ```
#[derive(Debug, Default)]
pub struct ScriptedBackend {
    repeat_last: bool,
    seen: Mutex<Seen>,
}

impl ScriptedBackend {
    /// A backend answering with `script`, in order, and then with `done`.
    #[must_use]
    pub fn new(script: Vec<ChatMessage>) -> Self {
        Self {
            repeat_last: false,
            seen: Mutex::new(Seen {
                script: script.into(),
                ..Seen::default()
            }),
        }
    }

    /// A backend that repeats the last reply for ever: a model that never
    /// stops asking for tools, to test a budget.
    #[must_use]
    pub fn repeating(script: Vec<ChatMessage>) -> Self {
        Self {
            repeat_last: true,
            ..Self::new(script)
        }
    }

    fn locked(&self) -> MutexGuard<'_, Seen> {
        self.seen.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The conversation received on each call.
    #[must_use]
    pub fn messages_seen(&self) -> Vec<Vec<ChatMessage>> {
        self.locked().messages.clone()
    }

    /// The tools offered on each call.
    #[must_use]
    pub fn specs_seen(&self) -> Vec<Vec<String>> {
        self.locked().specs.clone()
    }

    fn turn(&self, index: usize) -> Vec<String> {
        self.locked()
            .messages
            .iter()
            .filter_map(|messages| messages.get(index))
            .map(ChatMessage::text)
            .collect()
    }

    /// The goal received on each call.
    #[must_use]
    pub fn prompts(&self) -> Vec<String> {
        self.turn(1)
    }

    /// The instruction received on each call.
    #[must_use]
    pub fn system_prompts(&self) -> Vec<String> {
        self.turn(0)
    }

    /// How many times it was asked.
    #[must_use]
    pub fn calls(&self) -> usize {
        self.locked().messages.len()
    }

    /// Whether the whole script was used. A test that leaves part of it
    /// asserts less than it looks.
    #[must_use]
    pub fn exhausted(&self) -> bool {
        self.locked().script.is_empty()
    }

    fn answer(&self, messages: &[ChatMessage], tools: &[Value]) -> ChatMessage {
        let mut seen: MutexGuard<'_, Seen> = self.locked();
        seen.messages.push(messages.to_vec());
        seen.specs.push(
            tools
                .iter()
                .filter_map(|tool| tool["function"]["name"].as_str())
                .map(str::to_owned)
                .collect(),
        );
        if self.repeat_last && seen.script.len() == 1 {
            return seen.script[0].clone();
        }
        seen.script.pop_front().unwrap_or_else(|| replies("done"))
    }
}

impl ChatBackend for ScriptedBackend {
    fn chat<'a>(
        &'a self,
        messages: &'a [ChatMessage],
        _options: GenerationOptions,
    ) -> GenAiFuture<'a, String> {
        Box::pin(async move { Ok(self.answer(messages, &[]).text()) })
    }

    fn tool_calling(&self) -> Option<&dyn ToolCallingBackend> {
        Some(self)
    }
}

impl ToolCallingBackend for ScriptedBackend {
    fn chat_with_tools<'a>(
        &'a self,
        messages: &'a [ChatMessage],
        tools: &'a [Value],
        _options: GenerationOptions,
    ) -> GenAiFuture<'a, ChatMessage> {
        Box::pin(async move { Ok(self.answer(messages, tools)) })
    }
}

/// A backend that always fails, for the error path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FailingBackend {
    /// The text of the error.
    pub message: String,
}

impl Default for FailingBackend {
    fn default() -> Self {
        Self {
            message: "backend is down".to_owned(),
        }
    }
}

impl FailingBackend {
    fn failure(&self) -> GenAiError {
        GenAiError::Failed(self.message.as_str().into())
    }
}

impl ChatBackend for FailingBackend {
    fn chat<'a>(
        &'a self,
        _messages: &'a [ChatMessage],
        _options: GenerationOptions,
    ) -> GenAiFuture<'a, String> {
        Box::pin(async move { Err(self.failure()) })
    }

    fn tool_calling(&self) -> Option<&dyn ToolCallingBackend> {
        Some(self)
    }
}

impl ToolCallingBackend for FailingBackend {
    fn chat_with_tools<'a>(
        &'a self,
        _messages: &'a [ChatMessage],
        _tools: &'a [Value],
        _options: GenerationOptions,
    ) -> GenAiFuture<'a, ChatMessage> {
        Box::pin(async move { Err(self.failure()) })
    }
}

/// The tool steps of a run, the failed ones too. A delegation is not one.
#[must_use]
pub fn tool_steps(run: &AgentRun) -> Vec<&AgentStep> {
    run.steps
        .iter()
        .filter(|step| step.kind == StepKindEnum::Tool)
        .collect()
}

/// The steps that failed. A run can succeed and have some: the model read
/// the error and went on.
#[must_use]
pub fn failed_steps(run: &AgentRun) -> Vec<&AgentStep> {
    run.steps
        .iter()
        .filter(|step| step.error.is_some())
        .collect()
}

/// Check that the run called exactly these tools, in this order.
///
/// # Panics
///
/// When it did not.
#[track_caller]
pub fn assert_used_tools(run: &AgentRun, names: &[&str]) {
    let called: Vec<&str> = run.tool_calls();
    assert!(called == names, "expected tools {names:?}, got {called:?}");
}

/// Check that the model finished on its own terms. The output alone does
/// not show it: a run cut by a budget has text too.
///
/// # Panics
///
/// When it did not, with the reason.
#[track_caller]
pub fn assert_completed(run: &AgentRun) {
    let output: String = run.output.chars().take(120).collect();
    assert!(
        run.succeeded(),
        "run did not complete: stop_reason={}, output={output:?}",
        run.stop_reason
    );
}

/// Check that the run holds an artifact called `name`, of `media_type`
/// when given.
///
/// # Panics
///
/// When it does not.
#[track_caller]
pub fn assert_artifact(run: &AgentRun, name: &str, media_type: Option<&str>) {
    let produced: Vec<&str> = run
        .artifacts
        .iter()
        .map(|artifact| artifact.name.as_str())
        .collect();
    let found = run.artifact(name);
    assert!(
        found.is_some(),
        "no artifact named {name:?}; produced: {produced:?}"
    );
    if let (Some(found), Some(media_type)) = (found, media_type) {
        assert!(
            found.media_type == media_type,
            "artifact {name:?} is {}, expected {media_type}",
            found.media_type
        );
    }
}
