//! The tool loops of the pipeline.

use std::sync::Arc;

use serde_json::Value;

use super::produce::Yielder;
use super::{AiChatToolError, Pipeline};
use crate::agents::tool_calls::{parse_arguments, parse_text_tool_calls};
use crate::genai::{
    ChatMessage, ChatStreamEvent, GenAiError, GenAiStream, GenerationOptions, Tool, ToolCall,
    ToolCallingBackend,
};
use crate::python::is_python_whitespace;

/// The text of one streamed step, held back while it may still be a tool
/// call written as JSON.
struct Held {
    text: String,
    waiting: String,
    holding: bool,
}

impl Held {
    /// Take a piece in and answer what can go out now.
    fn push(&mut self, piece: String) -> Option<String> {
        self.text.push_str(&piece);
        if !self.holding {
            return Some(piece);
        }
        self.waiting.push_str(&piece);
        match self
            .waiting
            .trim_start_matches(is_python_whitespace)
            .chars()
            .next()
        {
            None | Some('{' | '`') => None,
            Some(_) => {
                self.holding = false;
                Some(std::mem::take(&mut self.waiting))
            }
        }
    }
}

impl Pipeline {
    fn specs(&self) -> Vec<Value> {
        self.options.tools.iter().map(Tool::to_spec).collect()
    }

    /// The calls a model wrote as JSON in its reply, when they are read.
    fn text_calls(&self, reply: &str) -> Vec<ToolCall> {
        if !self.options.parse_text_tool_calls {
            return Vec::new();
        }
        let names: Vec<&str> = self
            .options
            .tools
            .iter()
            .map(|tool| tool.name.as_str())
            .collect();
        parse_text_tool_calls(reply, &names)
    }

    /// Ask and run tools until the model answers or the iterations end.
    /// Returns the last text and the tools called.
    pub(super) async fn run_tool_loop(
        &self,
        backend: &dyn ToolCallingBackend,
        messages: &mut Vec<ChatMessage>,
    ) -> Result<(String, Vec<String>), GenAiError> {
        let specs: Vec<Value> = self.specs();
        let mut reply: String = String::new();
        let mut names: Vec<String> = Vec::new();
        for _ in 0..self.options.max_tool_iterations {
            let message: ChatMessage = backend
                .chat_with_tools(messages, &specs, GenerationOptions::default())
                .await?;
            reply = message.text();
            let mut calls: Vec<ToolCall> = message.tool_calls;
            let mut said: String = reply.clone();
            if calls.is_empty() {
                calls = self.text_calls(&reply);
                said.clear();
            }
            if calls.is_empty() {
                break;
            }
            self.dispatch(messages, said, calls, &mut names).await?;
        }
        Ok((reply, names))
    }

    /// Run the calls of one step and write them, with their results, into
    /// the conversation.
    async fn dispatch(
        &self,
        messages: &mut Vec<ChatMessage>,
        said: String,
        calls: Vec<ToolCall>,
        names: &mut Vec<String>,
    ) -> Result<(), GenAiError> {
        let mut asked: ChatMessage = ChatMessage::assistant(said);
        asked.tool_calls.clone_from(&calls);
        messages.push(asked);
        for call in calls {
            let result: String = self.run_tool(&call).await?;
            messages.push(ChatMessage::tool(result, call.id));
            names.push(call.name);
        }
        Ok(())
    }

    async fn run_tool(&self, call: &ToolCall) -> Result<String, GenAiError> {
        let name: &str = &call.name;
        let Some(tool) = self
            .options
            .tools
            .iter()
            .rev()
            .find(|tool| tool.name == name)
        else {
            return Ok(format!("Error: unknown tool '{name}'."));
        };
        match parse_arguments(&call.arguments) {
            Err(problem) => Ok(format!(
                "Error: invalid arguments for tool '{name}': {problem}."
            )),
            Ok(arguments) => tool.invoke(arguments).await.map_err(|error| {
                GenAiError::Failed(Box::new(AiChatToolError {
                    tool: tool.name.clone(),
                    error,
                }))
            }),
        }
    }
}

/// Stream every step, running the tools in between. After the last
/// iteration the model answers once more, without tools.
pub(super) async fn stream_with_tools(
    pipeline: Arc<Pipeline>,
    mut messages: Vec<ChatMessage>,
    out: Yielder<String>,
) -> Result<(), GenAiError> {
    let Some(backend) = pipeline.generator.tool_streaming() else {
        return Ok(());
    };
    let specs: Vec<Value> = pipeline.specs();
    for _ in 0..pipeline.options.max_tool_iterations {
        let mut calls: Vec<ToolCall> = Vec::new();
        let mut step: Held = Held {
            text: String::new(),
            waiting: String::new(),
            holding: pipeline.options.parse_text_tool_calls,
        };
        let mut events: GenAiStream<ChatStreamEvent> =
            backend.stream_chat_with_tools(&messages, &specs, GenerationOptions::default());
        while let Some(event) = events.next().await {
            match event? {
                ChatStreamEvent::ToolCalls(more) => calls.extend(more),
                ChatStreamEvent::TextDelta(piece) => {
                    if let Some(ready) = step.push(piece) {
                        out.send(ready).await;
                    }
                }
            }
        }
        drop(events);
        if calls.is_empty() && !step.waiting.is_empty() {
            calls = pipeline.text_calls(&step.waiting);
            if calls.is_empty() {
                out.send(step.waiting).await;
            } else {
                step.text.clear();
            }
        }
        if calls.is_empty() {
            return Ok(());
        }
        pipeline
            .dispatch(&mut messages, step.text, calls, &mut Vec::new())
            .await?;
    }
    if let Some(backend) = pipeline.generator.chat_streaming() {
        let mut pieces: GenAiStream<String> =
            backend.stream_chat(&messages, GenerationOptions::default());
        while let Some(piece) = pieces.next().await {
            out.send(piece?).await;
        }
    }
    Ok(())
}
