//! A scripted model and the pieces around it, the same as in
//! `scripts/python_genai_pipeline_fixtures.py`.

#![allow(dead_code)]

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, PoisonError};

use axum::Router;
use axum::body::{Body, Bytes, to_bytes};
use axum::http::request::Parts;
use axum::http::{Request, Response};
use chrono::{TimeZone, Utc};
use serde_json::{Map, Value, json};
use tempest_rust_sdk::exceptions::{AppError, UnauthorizedException};
use tempest_rust_sdk::genai::rag::{
    MemoryHit, MemoryMessage, MemorySearch, SearchResult, SupportsChatMemory, WebSearchBackend,
};
use tempest_rust_sdk::genai::{
    AiChatCaller, ChatBackend, ChatMessage, ChatStreamEvent, ChatStreamingBackend, GenAiError,
    GenAiFuture, GenAiStream, GenerationOptions, SpeechSynthesizer, SupportsEmbed,
    SupportsGenerate, SupportsRetrieve, SynthesizeOptions, TextBackend, Tool, ToolCall,
    ToolCallingBackend, ToolError, ToolStreamingBackend,
};
use tower::ServiceExt;

/// What Python recorded.
pub fn fixtures() -> Value {
    serde_json::from_str(include_str!("../fixtures/genai_pipeline.json")).expect("fixture")
}

pub fn list(value: &Value) -> Vec<Value> {
    value.as_array().cloned().unwrap_or_default()
}

/// What a scripted model can do.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Kind {
    Prompt,
    Chat,
    Tools,
    ToolsStream,
}

impl From<&str> for Kind {
    fn from(name: &str) -> Self {
        match name {
            "prompt" => Self::Prompt,
            "chat" => Self::Chat,
            "tools" => Self::Tools,
            "tools_stream" => Self::ToolsStream,
            other => panic!("unknown backend {other}"),
        }
    }
}

/// A model that answers its script and records what it is sent.
pub struct Scripted {
    kind: Kind,
    left: Mutex<VecDeque<Value>>,
    sent: Mutex<Vec<Value>>,
}

impl Scripted {
    pub fn new(kind: Kind, script: Vec<Value>) -> Self {
        Self {
            kind,
            left: Mutex::new(script.into()),
            sent: Mutex::new(Vec::new()),
        }
    }

    pub fn sent(&self) -> Vec<Value> {
        self.sent
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    fn answer(
        &self,
        method: &str,
        asked: &Value,
        tools: Option<&[Value]>,
        options: &GenerationOptions,
    ) -> Result<Value, GenAiError> {
        assert!(options.overrides.is_empty());
        let names: Option<Vec<Value>> = tools.map(|tools| {
            tools
                .iter()
                .map(|tool| tool["function"]["name"].clone())
                .collect()
        });
        let config: Option<Map<String, Value>> = options.config.as_ref().map(|config| {
            let mut config: Map<String, Value> = json!(config).as_object().expect("config").clone();
            config.retain(|_, value| !value.is_null());
            config
        });
        self.sent
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(json!([method, asked, names, config]));
        let step: Value = self
            .left
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .pop_front()
            .expect("the script goes on");
        match step["error"].as_str() {
            Some(error) => Err(GenAiError::Failed(error.into())),
            None => Ok(step),
        }
    }
}

fn pieces(step: &Value) -> Vec<String> {
    list(&step["pieces"])
        .iter()
        .map(|piece| piece.as_str().expect("piece").to_owned())
        .collect()
}

fn calls(step: &Value) -> Vec<ToolCall> {
    list(&step["calls"])
        .iter()
        .map(|call| {
            ChatMessage::from_object(Map::from_iter([("tool_calls".to_owned(), json!([call]))]))
                .tool_calls
                .remove(0)
        })
        .collect()
}

fn text_stream(step: Result<Value, GenAiError>) -> GenAiStream<String> {
    GenAiStream::from_pieces(match step {
        Ok(step) => pieces(&step).into_iter().map(Ok).collect(),
        Err(error) => vec![Err(error)],
    })
}

impl SupportsGenerate for Scripted {
    fn generate<'a>(
        &'a self,
        prompt: &'a str,
        options: GenerationOptions,
    ) -> GenAiFuture<'a, String> {
        let step = self.answer("generate", &json!(prompt), None, &options);
        Box::pin(async move { Ok(pieces(&step?).concat()) })
    }
}

impl ChatBackend for Scripted {
    fn chat<'a>(
        &'a self,
        messages: &'a [ChatMessage],
        options: GenerationOptions,
    ) -> GenAiFuture<'a, String> {
        let step = self.answer("chat", &json!(messages), None, &options);
        Box::pin(async move { Ok(pieces(&step?).concat()) })
    }

    fn tool_calling(&self) -> Option<&dyn ToolCallingBackend> {
        (self.kind >= Kind::Tools).then_some(self)
    }
}

impl ToolCallingBackend for Scripted {
    fn chat_with_tools<'a>(
        &'a self,
        messages: &'a [ChatMessage],
        tools: &'a [Value],
        options: GenerationOptions,
    ) -> GenAiFuture<'a, ChatMessage> {
        let step = self.answer("chat_with_tools", &json!(messages), Some(tools), &options);
        Box::pin(async move {
            let step: Value = step?;
            let mut message: ChatMessage = ChatMessage::assistant(pieces(&step).concat());
            if step["null"] == json!(true) {
                message.content = None;
            }
            message.tool_calls = calls(&step);
            Ok(message)
        })
    }
}

impl TextBackend for Scripted {
    fn stream(&self, prompt: &str, options: GenerationOptions) -> GenAiStream<String> {
        text_stream(self.answer("stream", &json!(prompt), None, &options))
    }

    fn chat_streaming(&self) -> Option<&dyn ChatStreamingBackend> {
        (self.kind >= Kind::Chat).then_some(self)
    }

    fn tool_streaming(&self) -> Option<&dyn ToolStreamingBackend> {
        (self.kind == Kind::ToolsStream).then_some(self)
    }
}

impl ChatStreamingBackend for Scripted {
    fn stream_chat(
        &self,
        messages: &[ChatMessage],
        options: GenerationOptions,
    ) -> GenAiStream<String> {
        text_stream(self.answer("stream_chat", &json!(messages), None, &options))
    }
}

impl ToolStreamingBackend for Scripted {
    fn stream_chat_with_tools(
        &self,
        messages: &[ChatMessage],
        tools: &[Value],
        options: GenerationOptions,
    ) -> GenAiStream<ChatStreamEvent> {
        let step = self.answer(
            "stream_chat_with_tools",
            &json!(messages),
            Some(tools),
            &options,
        );
        GenAiStream::from_pieces(match step {
            Err(error) => vec![Err(error)],
            Ok(step) => {
                let asked: Vec<ToolCall> = calls(&step);
                pieces(&step)
                    .into_iter()
                    .map(ChatStreamEvent::TextDelta)
                    .chain((!asked.is_empty()).then_some(ChatStreamEvent::ToolCalls(asked)))
                    .map(Ok)
                    .collect()
            }
        })
    }
}

/// A memory that recalls one thing and records what it is asked.
pub struct Memory {
    fails: bool,
    calls: Mutex<Vec<Value>>,
}

impl Memory {
    pub fn new(fails: bool) -> Self {
        Self {
            fails,
            calls: Mutex::new(Vec::new()),
        }
    }

    pub fn calls(&self) -> Vec<Value> {
        self.calls
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    fn record(&self, call: Value) {
        self.calls
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(call);
    }
}

impl SupportsChatMemory for Memory {
    fn search<'a>(&'a self, search: MemorySearch<'a>) -> GenAiFuture<'a, Vec<MemoryHit>> {
        self.record(json!([
            "search",
            search.user_id,
            search.query,
            search.exclude_chat_id
        ]));
        assert_eq!((search.top_k, search.min_similarity), (None, None));
        Box::pin(async move {
            Ok(vec![MemoryHit {
                content: "Ana mora em Natal".to_owned(),
                role: "user".to_owned(),
                chat_id: "c0".to_owned(),
                created_at: Utc.with_ymd_and_hms(2026, 1, 2, 3, 4, 5).single(),
                similarity: 0.75,
                score: 0.5,
            }])
        })
    }

    fn index<'a>(&'a self, message: MemoryMessage<'a>) -> GenAiFuture<'a, bool> {
        uuid::Uuid::parse_str(message.message_id).expect("a UUID");
        self.record(json!([
            "index",
            message.user_id,
            message.chat_id,
            message.role,
            message.content
        ]));
        Box::pin(async move {
            if self.fails {
                return Err(GenAiError::Failed("the memory is down".into()));
            }
            Ok(true)
        })
    }
}

/// A web with two pages.
#[derive(Default)]
pub struct Web {
    searched: Mutex<Vec<Value>>,
}

impl Web {
    pub fn searched(&self) -> Vec<Value> {
        self.searched
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

impl WebSearchBackend for Web {
    fn search<'a>(
        &'a self,
        query: &'a str,
        max_results: usize,
    ) -> GenAiFuture<'a, Vec<SearchResult>> {
        self.searched
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(json!([query, max_results]));
        Box::pin(async move {
            Ok(vec![
                SearchResult {
                    title: "Clima".to_owned(),
                    url: "https://clima.test/natal".to_owned(),
                    snippet: "Sol em Natal".to_owned(),
                    score: Some(0.5),
                    ..SearchResult::default()
                },
                SearchResult {
                    title: "Praia".to_owned(),
                    url: "https://praia.test".to_owned(),
                    snippet: "Mar calmo".to_owned(),
                    ..SearchResult::default()
                },
            ])
        })
    }
}

/// A voice that says the text.
pub struct Speech;

impl SpeechSynthesizer for Speech {
    fn synthesize<'a>(
        &'a self,
        text: &'a str,
        _options: SynthesizeOptions,
    ) -> GenAiFuture<'a, Bytes> {
        Box::pin(async move { Ok(Bytes::from(format!("WAV:{text}"))) })
    }
}

/// Turns a text into its length.
pub struct Embedder;

impl SupportsEmbed for Embedder {
    fn embed<'a>(
        &'a self,
        texts: &'a [String],
        _batch_size: Option<usize>,
    ) -> GenAiFuture<'a, Vec<Vec<f64>>> {
        Box::pin(async move {
            Ok(texts
                .iter()
                .map(|text| {
                    let length: u32 = u32::try_from(text.chars().count()).expect("short");
                    vec![f64::from(length), 0.5]
                })
                .collect())
        })
    }
}

/// A corpus with one passage.
pub struct Retriever;

impl SupportsRetrieve for Retriever {
    fn retrieve<'a>(&'a self, query: &'a str, top_k: Option<usize>) -> GenAiFuture<'a, String> {
        Box::pin(async move { Ok(format!("\n{query} -> {}\n", top_k.expect("top_k"))) })
    }
}

/// The tools every scenario offers.
pub fn tools() -> Vec<Tool> {
    let schema: Value = json!({"type": "object", "properties": {}});
    vec![
        Tool::new(
            "add",
            "Adds",
            schema.clone(),
            |arguments: Map<String, Value>| async move {
                let sum: Option<i64> = arguments["a"]
                    .as_i64()
                    .zip(arguments["b"].as_i64())
                    .map(|(left, right)| left + right);
                Ok(sum.expect("numbers").to_string())
            },
        ),
        Tool::new(
            "shout",
            "Shouts",
            schema.clone(),
            |arguments: Map<String, Value>| async move {
                Ok(arguments["text"].as_str().expect("text").to_uppercase())
            },
        ),
        Tool::new(
            "broken",
            "Breaks",
            schema,
            |_arguments: Map<String, Value>| async move {
                Err(ToolError::new("RuntimeError", "token abc.def refused"))
            },
        ),
    ]
}

/// The caller from the `x-user` header.
pub fn who() -> AiChatCaller {
    Arc::new(|parts: &Parts| {
        let user: Option<String> = parts
            .headers
            .get("x-user")
            .map(|user| user.to_str().expect("ASCII").to_owned());
        Box::pin(async move {
            match user {
                None => Err(AppError::from(UnauthorizedException::default())),
                Some(user) => Ok((user != "nobody").then_some(user)),
            }
        })
    })
}

/// An answer as the client got it.
pub struct Answer {
    pub status: u16,
    pub content_type: String,
    pub text: String,
}

/// The `[path, headers, body]` of a recorded request.
pub fn request_of(recorded: &Value) -> Request<Body> {
    let mut request = Request::post(recorded[0].as_str().expect("path"))
        .header("content-type", "application/json");
    for (name, value) in recorded[1].as_object().expect("headers") {
        request = request.header(name, value.as_str().expect("value"));
    }
    request
        .body(Body::from(recorded[2].to_string()))
        .expect("request")
}

pub async fn post(router: &Router, recorded: &Value) -> Answer {
    let response: Response<Body> = router
        .clone()
        .oneshot(request_of(recorded))
        .await
        .expect("infallible");
    let status: u16 = response.status().as_u16();
    let content_type: String = response.headers()["content-type"]
        .to_str()
        .expect("ASCII")
        .to_owned();
    let body: Bytes = to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("body");
    Answer {
        status,
        content_type,
        text: String::from_utf8(body.to_vec()).expect("UTF-8"),
    }
}

/// The body as the fixture keeps it: JSON, or the text of a stream.
pub fn body_of(answer: &Answer) -> Value {
    if answer.content_type.starts_with("text/event-stream") {
        Value::from(answer.text.as_str())
    } else {
        serde_json::from_str(&answer.text).expect("JSON")
    }
}
