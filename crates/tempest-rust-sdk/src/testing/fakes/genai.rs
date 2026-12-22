//! Text generation and structured output without a model: the port of
//! `testing/fakes/genai.py`.

use std::collections::VecDeque;

use serde::Serialize;
use serde_json::Value;

use super::control::{Shared, Steering, steerable};
use crate::genai::{
    ChatBackend, ChatMessage, ChatStreamEvent, ChatStreamingBackend, GenAiError, GenAiFuture,
    GenAiStream, GenerationOptions, StructuredTextBackend, SupportsGenerate, TextBackend, ToolCall,
    ToolCallingBackend, ToolStreamingBackend,
};
use crate::python::is_python_whitespace;
use crate::schemas::input::Schema;

/// One scripted answer.
enum Turn {
    Text(String),
    ToolCalls {
        preface: String,
        calls: Vec<ToolCall>,
    },
}

/// What a text fake was told and what it saw.
#[derive(Default)]
struct TextState {
    steering: Steering<GenAiError>,
    turns: VecDeque<Turn>,
    default: Option<String>,
    prompts: Vec<String>,
    conversations: Vec<Vec<ChatMessage>>,
    tool_specs: Vec<Vec<Value>>,
}

impl TextState {
    fn with_default(default: Option<String>) -> Self {
        Self {
            default,
            ..Self::default()
        }
    }

    fn queue(&mut self, replies: impl IntoIterator<Item = impl Into<String>>) {
        self.turns
            .extend(replies.into_iter().map(|reply| Turn::Text(reply.into())));
    }

    /// The next scripted text, or the default. A turn asking for tools
    /// waits for a call that has them.
    fn reply(&mut self, prompt: &str) -> String {
        match self.turns.pop_front() {
            Some(Turn::Text(text)) => return text,
            Some(turn) => self.turns.push_front(turn),
            None => {}
        }
        self.default
            .clone()
            .unwrap_or_else(|| format!("[fake] {prompt}"))
    }

    /// Take the reply to `prompt` and keep the prompt.
    fn reply_to(&mut self, prompt: String) -> String {
        let reply: String = self.reply(&prompt);
        self.prompts.push(prompt);
        reply
    }

    /// Log `method` and answer `prompt`.
    fn answer(&mut self, method: &str, prompt: String) -> Result<String, GenAiError> {
        self.steering.record(method)?;
        Ok(self.reply_to(prompt))
    }

    /// Log `stream_chat` and answer `messages`.
    fn answer_chat(&mut self, messages: &[ChatMessage]) -> Result<String, GenAiError> {
        self.steering.record("stream_chat")?;
        self.conversations.push(messages.to_vec());
        Ok(self.reply_to(last_text(messages)))
    }

    /// Log `method` and take the next scripted turn, whichever its kind.
    fn turn(
        &mut self,
        method: &str,
        messages: &[ChatMessage],
        tools: &[Value],
    ) -> Result<(String, Vec<ToolCall>), GenAiError> {
        self.steering.record(method)?;
        self.tool_specs.push(tools.to_vec());
        self.conversations.push(messages.to_vec());
        let prompt: String = last_text(messages);
        let turn: (String, Vec<ToolCall>) = match self.turns.pop_front() {
            Some(Turn::Text(text)) => (text, Vec::new()),
            Some(Turn::ToolCalls { preface, calls }) => (preface, calls),
            None => (self.reply(&prompt), Vec::new()),
        };
        self.prompts.push(prompt);
        Ok(turn)
    }
}

/// The text of the last message, empty without one.
fn last_text(messages: &[ChatMessage]) -> String {
    messages.last().map(ChatMessage::text).unwrap_or_default()
}

/// The pieces a reply streams in: its words, each but the first with the
/// space before it.
fn words(reply: &str) -> impl Iterator<Item = String> + '_ {
    reply
        .split(is_python_whitespace)
        .filter(|word| !word.is_empty())
        .enumerate()
        .map(|(index, word)| {
            if index == 0 {
                word.to_owned()
            } else {
                format!(" {word}")
            }
        })
}

/// A reply in pieces, or its failure as the only one.
fn streamed(reply: Result<String, GenAiError>) -> GenAiStream<String> {
    GenAiStream::from_pieces(match reply {
        Ok(reply) => words(&reply).map(Ok).collect(),
        Err(error) => vec![Err(error)],
    })
}

/// The methods both text fakes share.
macro_rules! text_fake {
    ($fake:ident) => {
        steerable!($fake, GenAiError);

        impl $fake {
            /// A backend that answers `reply` once its queue is empty. The
            /// default one answers `"[fake] {prompt}"`.
            #[must_use]
            pub fn new(reply: impl Into<String>) -> Self {
                Self {
                    state: Shared::new(TextState::with_default(Some(reply.into()))),
                }
            }

            /// Queue replies, handed out one per call, in order.
            pub fn queue(&self, replies: impl IntoIterator<Item = impl Into<String>>) {
                self.state.lock().queue(replies);
            }

            /// Every prompt, in order. For a conversation it is the text of
            /// its last message.
            #[must_use]
            pub fn prompts(&self) -> Vec<String> {
                self.state.lock().prompts.clone()
            }

            /// Every conversation that was streamed or had tools, in order.
            /// `chat` leaves only its prompt.
            #[must_use]
            pub fn conversations(&self) -> Vec<Vec<ChatMessage>> {
                self.state.lock().conversations.clone()
            }
        }

        impl SupportsGenerate for $fake {
            fn generate<'a>(
                &'a self,
                prompt: &'a str,
                _options: GenerationOptions,
            ) -> GenAiFuture<'a, String> {
                Box::pin(async move { self.state.lock().answer("generate", prompt.to_owned()) })
            }
        }

        impl ChatStreamingBackend for $fake {
            fn stream_chat(
                &self,
                messages: &[ChatMessage],
                _options: GenerationOptions,
            ) -> GenAiStream<String> {
                streamed(self.state.lock().answer_chat(messages))
            }
        }
    };
}

/// A [`TextBackend`] that answers from a queue.
///
/// Its streams hand the reply out word by word, so an incremental screen is
/// exercised. The generation parameters are ignored: there is no model.
///
/// ```
/// use tempest_rust_sdk::genai::{GenerationOptions, SupportsGenerate};
/// use tempest_rust_sdk::testing::fakes::FakeTextBackend;
///
/// # tokio::runtime::Runtime::new().unwrap().block_on(async {
/// let backend = FakeTextBackend::default();
/// backend.queue(["Bom dia!"]);
/// let options = GenerationOptions::default;
/// assert_eq!(backend.generate("Cumprimente", options()).await?, "Bom dia!");
/// assert_eq!(backend.generate("Despeça-se", options()).await?, "[fake] Despeça-se");
/// assert_eq!(backend.prompts(), ["Cumprimente", "Despeça-se"]);
/// # Ok::<(), tempest_rust_sdk::genai::GenAiError>(())
/// # }).unwrap();
/// ```
#[derive(Debug, Clone, Default)]
pub struct FakeTextBackend {
    state: Shared<TextState>,
}

text_fake!(FakeTextBackend);

impl ChatBackend for FakeTextBackend {
    fn chat<'a>(
        &'a self,
        messages: &'a [ChatMessage],
        _options: GenerationOptions,
    ) -> GenAiFuture<'a, String> {
        Box::pin(async move { self.state.lock().answer("chat", last_text(messages)) })
    }
}

impl TextBackend for FakeTextBackend {
    fn stream(&self, prompt: &str, _options: GenerationOptions) -> GenAiStream<String> {
        streamed(self.state.lock().answer("stream", prompt.to_owned()))
    }

    fn chat_streaming(&self) -> Option<&dyn ChatStreamingBackend> {
        Some(self)
    }
}

/// A backend with tools, driven by a script of turns: text queued with
/// [`queue`](Self::queue), or a request for tools queued with
/// [`queue_tool_calls`](Self::queue_tool_calls).
///
/// A call without tools (`chat`, `stream`) takes the next turn only when it
/// is text.
///
/// ```
/// use serde_json::json;
/// use tempest_rust_sdk::genai::{
///     ChatMessage, GenerationOptions, ToolCall, ToolCallingBackend,
/// };
/// use tempest_rust_sdk::testing::fakes::FakeToolStreamingBackend;
///
/// # tokio::runtime::Runtime::new().unwrap().block_on(async {
/// let backend = FakeToolStreamingBackend::default();
/// let call = ToolCall::from_value(&json!({"function": {"name": "hora", "arguments": {}}}));
/// backend.queue_tool_calls([call], "Vou ver.");
/// backend.queue(["São 10h."]);
///
/// let messages = [ChatMessage::user("Que horas são?")];
/// let turn = backend.chat_with_tools(&messages, &[], GenerationOptions::default()).await?;
/// assert_eq!(turn.tool_calls[0].name, "hora");
/// let turn = backend.chat_with_tools(&messages, &[], GenerationOptions::default()).await?;
/// assert_eq!(turn.text(), "São 10h.");
/// # Ok::<(), tempest_rust_sdk::genai::GenAiError>(())
/// # }).unwrap();
/// ```
#[derive(Debug, Clone, Default)]
pub struct FakeToolStreamingBackend {
    state: Shared<TextState>,
}

text_fake!(FakeToolStreamingBackend);

impl FakeToolStreamingBackend {
    /// Queue one turn in which the model asks for `calls`, after writing
    /// `preface` (empty for none).
    pub fn queue_tool_calls(
        &self,
        calls: impl IntoIterator<Item = ToolCall>,
        preface: impl Into<String>,
    ) {
        self.state.lock().turns.push_back(Turn::ToolCalls {
            preface: preface.into(),
            calls: calls.into_iter().collect(),
        });
    }

    /// The `tools` of each call that takes them, in order.
    #[must_use]
    pub fn tool_specs(&self) -> Vec<Vec<Value>> {
        self.state.lock().tool_specs.clone()
    }
}

impl ChatBackend for FakeToolStreamingBackend {
    fn chat<'a>(
        &'a self,
        messages: &'a [ChatMessage],
        _options: GenerationOptions,
    ) -> GenAiFuture<'a, String> {
        Box::pin(async move { self.state.lock().answer("chat", last_text(messages)) })
    }

    fn tool_calling(&self) -> Option<&dyn ToolCallingBackend> {
        Some(self)
    }
}

impl ToolCallingBackend for FakeToolStreamingBackend {
    fn chat_with_tools<'a>(
        &'a self,
        messages: &'a [ChatMessage],
        tools: &'a [Value],
        _options: GenerationOptions,
    ) -> GenAiFuture<'a, ChatMessage> {
        Box::pin(async move {
            let (text, tool_calls): (String, Vec<ToolCall>) =
                self.state.lock().turn("chat_with_tools", messages, tools)?;
            Ok(ChatMessage {
                tool_calls,
                ..ChatMessage::assistant(text)
            })
        })
    }
}

impl TextBackend for FakeToolStreamingBackend {
    fn stream(&self, prompt: &str, _options: GenerationOptions) -> GenAiStream<String> {
        streamed(self.state.lock().answer("stream", prompt.to_owned()))
    }

    fn chat_streaming(&self) -> Option<&dyn ChatStreamingBackend> {
        Some(self)
    }

    fn tool_streaming(&self) -> Option<&dyn ToolStreamingBackend> {
        Some(self)
    }
}

impl ToolStreamingBackend for FakeToolStreamingBackend {
    fn stream_chat_with_tools(
        &self,
        messages: &[ChatMessage],
        tools: &[Value],
        _options: GenerationOptions,
    ) -> GenAiStream<ChatStreamEvent> {
        let turn: Result<(String, Vec<ToolCall>), GenAiError> =
            self.state
                .lock()
                .turn("stream_chat_with_tools", messages, tools);
        GenAiStream::from_pieces(match turn {
            Ok((text, calls)) => words(&text)
                .map(ChatStreamEvent::TextDelta)
                .chain((!calls.is_empty()).then_some(ChatStreamEvent::ToolCalls(calls)))
                .map(Ok)
                .collect(),
            Err(error) => vec![Err(error)],
        })
    }
}

/// One call a [`FakeStructuredBackend`] received.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct StructuredRequest {
    /// The method: `"chat_structured"` or `"generate_structured"`.
    pub method: &'static str,
    /// The conversation. For `generate_structured`, the `system` turn, when
    /// there is one, and the prompt.
    pub messages: Vec<ChatMessage>,
    /// The name of the struct the caller asked for.
    pub schema: &'static str,
    /// The parameters of the call; Ollama's `think` and `truncate` are
    /// among the `overrides`.
    pub options: GenerationOptions,
}

/// A queued struct, as the model would have written it.
struct QueuedReply {
    schema: &'static str,
    body: Result<Value, serde_json::Error>,
}

#[derive(Default)]
struct StructuredState {
    steering: Steering<GenAiError>,
    queued: VecDeque<QueuedReply>,
    requests: Vec<StructuredRequest>,
}

/// A [`StructuredTextBackend`] that answers with the structs you queue.
///
/// There is no default reply: a fake that made up a struct would let a test
/// pass over data nobody chose. A reply goes through JSON, as a model's
/// does, so it is validated on the way out.
///
/// ```
/// use serde::Serialize;
/// use tempest_rust_sdk::Schema;
/// use tempest_rust_sdk::genai::{ChatMessage, GenerationOptions, StructuredTextBackend};
/// use tempest_rust_sdk::testing::fakes::FakeStructuredBackend;
///
/// #[derive(Debug, PartialEq, Serialize, Schema)]
/// struct Invoice {
///     total: i64,
/// }
///
/// # tokio::runtime::Runtime::new().unwrap().block_on(async {
/// let backend = FakeStructuredBackend::default();
/// backend.queue(&Invoice { total: 90 });
/// let messages = [ChatMessage::user("Total: R$ 90")];
/// let invoice: Invoice = backend.chat_structured(&messages, GenerationOptions::default()).await?;
/// assert_eq!(invoice, Invoice { total: 90 });
/// assert_eq!(backend.requests()[0].schema, "Invoice");
/// # Ok::<(), tempest_rust_sdk::genai::GenAiError>(())
/// # }).unwrap();
/// ```
#[derive(Debug, Clone, Default)]
pub struct FakeStructuredBackend {
    state: Shared<StructuredState>,
}

steerable!(FakeStructuredBackend, GenAiError);

impl FakeStructuredBackend {
    /// Queue a reply. Queue several, of the same struct or not, to answer
    /// several calls in that order.
    pub fn queue<T: Schema + Serialize>(&self, reply: &T) {
        self.state.lock().queued.push_back(QueuedReply {
            schema: T::schema_name(),
            body: serde_json::to_value(reply),
        });
    }

    /// The calls received, in order.
    #[must_use]
    pub fn requests(&self) -> Vec<StructuredRequest> {
        self.state.lock().requests.clone()
    }

    /// The text of the last message of each call, in order.
    #[must_use]
    pub fn prompts(&self) -> Vec<String> {
        self.state
            .lock()
            .requests
            .iter()
            .map(|request| last_text(&request.messages))
            .collect()
    }

    /// The reply to `prompt`, as `OllamaGenerator::generate_structured`.
    ///
    /// # Errors
    ///
    /// The queued failure, and [`GenAiError::Invalid`] when the queue is
    /// empty or its next reply is another struct.
    #[expect(
        clippy::unused_async,
        reason = "awaited as the generator it stands in for"
    )]
    pub async fn generate_structured<T: Schema + Send>(
        &self,
        prompt: &str,
        system: Option<&str>,
        options: GenerationOptions,
    ) -> Result<T, GenAiError> {
        let messages: Vec<ChatMessage> = system
            .filter(|system| !system.is_empty())
            .map(ChatMessage::system)
            .into_iter()
            .chain([ChatMessage::user(prompt)])
            .collect();
        self.answer("generate_structured", messages, options)
    }

    /// Log the call and read the reply it gets.
    fn answer<T: Schema>(
        &self,
        method: &'static str,
        messages: Vec<ChatMessage>,
        options: GenerationOptions,
    ) -> Result<T, GenAiError> {
        let body: Value = self.take(method, T::schema_name(), messages, options)?;
        T::model_validate(&body).map_err(GenAiError::Schema)
    }

    fn take(
        &self,
        method: &'static str,
        asked: &'static str,
        messages: Vec<ChatMessage>,
        options: GenerationOptions,
    ) -> Result<Value, GenAiError> {
        let mut state = self.state.lock();
        state.steering.record(method)?;
        state.requests.push(StructuredRequest {
            method,
            messages,
            schema: asked,
            options,
        });
        let queued: Option<QueuedReply> = state.queued.pop_front();
        drop(state);
        let Some(reply) = queued else {
            return Err(GenAiError::Invalid(format!(
                "FakeStructuredBackend has no reply queued for {asked}; call queue({asked}(...)) \
                 first"
            )));
        };
        if reply.schema != asked {
            return Err(GenAiError::Invalid(format!(
                "FakeStructuredBackend queued a {} but the call asked for {asked}",
                reply.schema
            )));
        }
        reply
            .body
            .map_err(|error| GenAiError::Failed(Box::new(error)))
    }
}

impl StructuredTextBackend for FakeStructuredBackend {
    async fn chat_structured<T: Schema + Send>(
        &self,
        messages: &[ChatMessage],
        options: GenerationOptions,
    ) -> Result<T, GenAiError> {
        self.answer("chat_structured", messages.to_vec(), options)
    }
}
