//! What the agent contract tests share: the fixture, the scripted model and
//! the tools `scripts/python_agents_fixtures.py` builds in Python.
#![allow(dead_code)]

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::body::Bytes;
use serde_json::{Map, Value, json};
use tempest_rust_sdk::Schema;
use tempest_rust_sdk::agents::{
    AgentArtifact, AgentContext, AgentRun, AgentTool, AgentToolError, SaveArtifactToolOptions,
    ToolError, ToolResult, save_artifact_tool, text_tool, typed_tool,
};
use tempest_rust_sdk::genai::{
    ChatBackend, ChatMessage, GenAiFuture, GenerationOptions, ToolCallingBackend,
};

pub fn text(value: &Value) -> &str {
    value.as_str().expect("string")
}

pub fn list(value: &Value) -> &Vec<Value> {
    value.as_array().expect("array")
}

pub fn object(value: &Value) -> Map<String, Value> {
    value.as_object().expect("object").clone()
}

/// The model of a scenario: `None` in the script hangs for ever.
#[derive(Default)]
pub struct Script {
    replies: Mutex<VecDeque<Option<ChatMessage>>>,
    seen: Mutex<Vec<(Value, Vec<String>)>>,
}

impl Script {
    pub fn new(replies: &Value) -> Arc<Self> {
        Arc::new(Self {
            replies: Mutex::new(
                list(replies)
                    .iter()
                    .map(|reply| {
                        (!reply.is_null()).then(|| ChatMessage::from_object(object(reply)))
                    })
                    .collect(),
            ),
            seen: Mutex::default(),
        })
    }

    /// `{"messages", "specs"}`, as the recorder writes it.
    pub fn seen(&self) -> Value {
        let seen = self.seen.lock().expect("lock");
        json!({
            "messages": seen.iter().map(|(messages, _)| messages).collect::<Vec<_>>(),
            "specs": seen.iter().map(|(_, specs)| specs).collect::<Vec<_>>(),
        })
    }

    async fn answer(&self, messages: &[ChatMessage], tools: &[Value]) -> ChatMessage {
        self.seen.lock().expect("lock").push((
            serde_json::to_value(messages).expect("JSON"),
            tools
                .iter()
                .map(|tool| text(&tool["function"]["name"]).to_owned())
                .collect(),
        ));
        let reply: Option<Option<ChatMessage>> = self.replies.lock().expect("lock").pop_front();
        match reply {
            None => ChatMessage::assistant("done"),
            Some(Some(reply)) => reply,
            Some(None) => std::future::pending().await,
        }
    }
}

impl ChatBackend for Script {
    fn chat<'a>(
        &'a self,
        messages: &'a [ChatMessage],
        _options: GenerationOptions,
    ) -> GenAiFuture<'a, String> {
        Box::pin(async move { Ok(self.answer(messages, &[]).await.text()) })
    }

    fn tool_calling(&self) -> Option<&dyn ToolCallingBackend> {
        Some(self)
    }
}

impl ToolCallingBackend for Script {
    fn chat_with_tools<'a>(
        &'a self,
        messages: &'a [ChatMessage],
        tools: &'a [Value],
        _options: GenerationOptions,
    ) -> GenAiFuture<'a, ChatMessage> {
        Box::pin(async move { Ok(self.answer(messages, tools).await) })
    }
}

/// `{"content", "tool_calls": [{"function": {"name", "arguments"}}]}`.
pub fn says(content: &str, calls: &[(&str, Value)]) -> Value {
    let calls: Vec<Value> = calls
        .iter()
        .map(|(name, arguments)| json!({"function": {"name": name, "arguments": arguments}}))
        .collect();
    json!({"content": content, "tool_calls": calls})
}

/// Add two numbers.
#[derive(Debug, Clone, Schema)]
pub struct Add {
    #[schema(description = "The first.")]
    pub a: i64,
    #[schema(default = 1, ge = 0, le = 10)]
    pub b: i64,
}

fn no_parameters() -> Value {
    json!({"type": "object", "properties": {}})
}

fn fail(arguments: &Map<String, Value>) -> Result<String, ToolError> {
    if arguments.contains_key("curated") {
        return Err(AgentToolError::new("the ledger is closed").into());
    }
    let message: &str = arguments
        .get("message")
        .and_then(Value::as_str)
        .unwrap_or("boom");
    Err(ToolError::new("ValueError", message))
}

/// The tool a scenario names.
pub fn tool(name: &str) -> AgentTool {
    match name {
        "echo" => text_tool(
            "echo",
            "Give the text back.",
            |text: String, _context| async move { Ok(text) },
        ),
        "add" => typed_tool(
            "add",
            "Add two numbers.",
            |args: Add, _context| async move { Ok((args.a + args.b).to_string()) },
        ),
        "fail" => AgentTool::new("fail", "Fail.", no_parameters(), |arguments, _context| {
            std::future::ready(fail(&arguments))
        }),
        "draw" => AgentTool::new(
            "draw",
            "Draw a chart.",
            no_parameters(),
            |_arguments, _context| async move {
                let chart: AgentArtifact =
                    AgentArtifact::new("chart.png", "image/png", vec![0x89, b'P', b'N', b'G'])
                        .with_description("A chart");
                Ok(ToolResult::new(" Drew chart.png. ").with_artifact(chart))
            },
        ),
        "submit" => AgentTool::new(
            "submit",
            "Submit.",
            no_parameters(),
            |arguments, _context| async move {
                Ok(ToolResult::new(text(&arguments["answer"])).into_final())
            },
        ),
        "hang" => AgentTool::new(
            "hang",
            "Never end.",
            no_parameters(),
            |_arguments, _context: AgentContext| async move {
                tokio::time::sleep(Duration::from_secs(3600)).await;
                Ok("late")
            },
        ),
        "save_text" => save_artifact_tool(SaveArtifactToolOptions::default()),
        other => panic!("the recorder has no tool {other}"),
    }
}

pub fn latin1(data: &Bytes) -> String {
    data.iter().map(|byte| char::from(*byte)).collect()
}

pub fn artifact_values(artifacts: &[AgentArtifact]) -> Value {
    artifacts
        .iter()
        .map(|artifact| {
            json!([
                artifact.name,
                artifact.media_type,
                latin1(&artifact.data),
                artifact.description
            ])
        })
        .collect()
}

pub fn without_seconds(step: Value) -> Value {
    let Value::Object(mut step) = step else {
        return step;
    };
    step.shift_remove("seconds");
    if let Some(Value::Array(children)) = step.get_mut("children") {
        for child in children {
            *child = without_seconds(child.take());
        }
    }
    Value::Object(step)
}

/// What the recorder keeps of a run.
pub fn run_value(run: &AgentRun) -> Value {
    json!({
        "goal": run.goal,
        "output": run.output,
        "stop_reason": run.stop_reason,
        "agent": run.agent,
        "owner": run.owner,
        "tool_calls": run.tool_calls(),
        "steps": run
            .steps
            .iter()
            .map(|step| without_seconds(serde_json::to_value(step).expect("JSON")))
            .collect::<Vec<Value>>(),
        "artifacts": artifact_values(&run.artifacts),
    })
}
