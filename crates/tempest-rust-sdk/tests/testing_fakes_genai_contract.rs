//! Contract of the text, structured output and web search fakes with the
//! Python SDK, recorded by `scripts/python_testing_fakes_fixtures.py`.
#![cfg(all(feature = "testing", feature = "http"))]

mod testing_support;

use std::sync::Arc;

use serde::Serialize;
use serde_json::{Map, Value, json};
use tempest_rust_sdk::Schema;
use tempest_rust_sdk::genai::rag::{SearchResult, WebSearchBackend};
use tempest_rust_sdk::genai::{
    ChatBackend, ChatMessage, ChatStreamEvent, ChatStreamingBackend, GenAiError, GenAiStream,
    GenerationOptions, ModerationBackend, StructuredTextBackend, TextBackend, ToolCall,
    ToolCallingBackend, ToolStreamingBackend,
};
use tempest_rust_sdk::testing::fakes::{
    FakeModerationBackend, FakeStructuredBackend, FakeTextBackend, FakeToolStreamingBackend,
    FakeWebSearchBackend,
};

use testing_support::{Outcome, failed, replay, section, text};

/// The queued failure, or a refusal of the fake: `failed`, with its message.
fn genai_error(error: GenAiError) -> Value {
    match error {
        GenAiError::Failed(source) => failed(source),
        GenAiError::Invalid(message) => failed(message),
        other => panic!("unexpected {other:?}"),
    }
}

fn down(message: &Value) -> GenAiError {
    GenAiError::Failed(text(message).into())
}

fn items(value: &Value) -> Vec<Value> {
    value.as_array().expect("array").clone()
}

fn object(value: &Value) -> Map<String, Value> {
    value.as_object().expect("object").clone()
}

fn messages(value: &Value) -> Vec<ChatMessage> {
    items(value)
        .iter()
        .map(|message| ChatMessage::from_object(object(message)))
        .collect()
}

fn calls(value: &Value) -> Vec<ToolCall> {
    items(value).iter().map(ToolCall::from_value).collect()
}

async fn pieces<T: Send>(
    mut stream: GenAiStream<T>,
    piece: impl Fn(T) -> Value,
) -> Result<Value, GenAiError> {
    let mut read: Vec<Value> = Vec::new();
    while let Some(item) = stream.next().await {
        read.push(piece(item?));
    }
    Ok(read.into())
}

/// The steps both text fakes take, through the traits a service holds.
async fn text_step(
    fake: &(impl TextBackend + ?Sized),
    op: &str,
    args: &Value,
) -> Result<Value, GenAiError> {
    let options = GenerationOptions::default;
    Ok(match op {
        "generate" => json!(fake.generate(&text(&args[0]), options()).await?),
        "chat" => json!(fake.chat(&messages(&args[0]), options()).await?),
        "stream" => pieces(fake.stream(&text(&args[0]), options()), Value::from).await?,
        "stream_chat" => {
            let streaming: &dyn ChatStreamingBackend = fake.chat_streaming().expect("streams");
            pieces(
                streaming.stream_chat(&messages(&args[0]), options()),
                Value::from,
            )
            .await?
        }
        other => panic!("unknown op {other}"),
    })
}

async fn text_fake(name: &str, fake: FakeTextBackend) {
    let recorded: Value = section(name);
    replay(&recorded, |op, args| {
        let fake: FakeTextBackend = fake.clone();
        async move {
            match op.as_str() {
                "fail_next" => fake.fail_next(down(&args[0])),
                "queue" => fake.queue(items(&args).iter().map(text)),
                _ => return text_step(&fake, &op, &args).await.map_err(genai_error),
            }
            Ok(Value::Null)
        }
    })
    .await;
    assert_eq!(json!(fake.calls()), recorded["calls"]);
    assert_eq!(
        json!({"prompts": fake.prompts(), "conversations": fake.conversations()}),
        recorded["state"]
    );
}

#[tokio::test]
async fn text_fakes() {
    text_fake("genai_text", FakeTextBackend::default()).await;
    text_fake("genai_text_default", FakeTextBackend::new("Sempre igual")).await;
}

async fn tool_step(fake: FakeToolStreamingBackend, op: String, args: Value) -> Outcome {
    let options = GenerationOptions::default;
    match op.as_str() {
        "fail_next" => fake.fail_next(down(&args[0])),
        "queue" => fake.queue(items(&args).iter().map(text)),
        "queue_tool_calls" => fake.queue_tool_calls(calls(&args[0]), text(&args[1])),
        "chat_with_tools" => {
            let backend: &dyn ToolCallingBackend = fake.tool_calling().expect("tools");
            let turn: ChatMessage = backend
                .chat_with_tools(&messages(&args[0]), &items(&args[1]), options())
                .await
                .map_err(genai_error)?;
            let requested: Vec<Value> = turn.tool_calls.iter().map(ToolCall::to_value).collect();
            return Ok(json!({
                "role": turn.role.as_str(),
                "content": turn.text(),
                "tool_calls": requested,
            }));
        }
        "stream_chat_with_tools" => {
            let backend: &dyn ToolStreamingBackend = fake.tool_streaming().expect("tools");
            return pieces(
                backend.stream_chat_with_tools(&messages(&args[0]), &items(&args[1]), options()),
                |event| match event {
                    ChatStreamEvent::TextDelta(delta) => delta.into(),
                    ChatStreamEvent::ToolCalls(calls) => {
                        json!({"calls": calls.iter().map(ToolCall::to_value).collect::<Vec<Value>>()})
                    }
                },
            )
            .await
            .map_err(genai_error);
        }
        _ => return text_step(&fake, &op, &args).await.map_err(genai_error),
    }
    Ok(Value::Null)
}

#[tokio::test]
async fn tool_fake() {
    let recorded: Value = section("genai_tools");
    let fake: FakeToolStreamingBackend = FakeToolStreamingBackend::default();
    replay(&recorded, |op, args| tool_step(fake.clone(), op, args)).await;
    assert_eq!(json!(fake.calls()), recorded["calls"]);
    assert_eq!(
        json!({
            "prompts": fake.prompts(),
            "conversations": fake.conversations(),
            "tool_specs": fake.tool_specs(),
        }),
        recorded["state"]
    );
}

#[derive(Debug, PartialEq, Serialize, Schema)]
struct Invoice {
    total: i64,
    note: Option<String>,
}

#[derive(Debug, PartialEq, Serialize, Schema)]
struct Ticket {
    subject: String,
}

async fn structured_step(fake: FakeStructuredBackend, op: String, args: Value) -> Outcome {
    match (op.as_str(), args[0].as_str(), args[1].as_str()) {
        ("fail_next", ..) => fake.fail_next(down(&args[0])),
        ("queue", Some("Invoice"), _) => fake.queue(&Invoice {
            total: args[1]["total"].as_i64().expect("total"),
            note: args[1]["note"].as_str().map(str::to_owned),
        }),
        ("queue", ..) => fake.queue(&Ticket {
            subject: text(&args[1]["subject"]),
        }),
        ("chat_structured", _, schema) => {
            let asked: Vec<ChatMessage> = messages(&args[0]);
            let options: GenerationOptions = GenerationOptions {
                config: None,
                overrides: object(&args[2]),
            };
            return if schema == Some("Invoice") {
                fake.chat_structured::<Invoice>(&asked, options)
                    .await
                    .map(|reply| json!(reply))
            } else {
                fake.chat_structured::<Ticket>(&asked, options)
                    .await
                    .map(|reply| json!(reply))
            }
            .map_err(genai_error);
        }
        ("generate_structured", Some(prompt), _) => {
            let options: GenerationOptions = GenerationOptions {
                config: None,
                overrides: object(&args[3]),
            };
            return fake
                .generate_structured::<Ticket>(prompt, args[2].as_str(), options)
                .await
                .map(|reply| json!(reply))
                .map_err(genai_error);
        }
        other => panic!("unknown step {other:?}"),
    }
    Ok(Value::Null)
}

#[tokio::test]
async fn structured_fake() {
    let recorded: Value = section("genai_structured");
    let fake: FakeStructuredBackend = FakeStructuredBackend::default();
    replay(&recorded, |op, args| {
        structured_step(fake.clone(), op, args)
    })
    .await;
    assert_eq!(json!(fake.calls()), recorded["calls"]);
    let requests: Vec<Value> = fake
        .requests()
        .into_iter()
        .map(|request| {
            json!({
                "method": request.method,
                "messages": request.messages,
                "schema": request.schema,
                "options": request.options.overrides,
            })
        })
        .collect();
    assert_eq!(
        json!({"prompts": fake.prompts(), "requests": requests}),
        recorded["state"]
    );
}

#[derive(Debug, Serialize, Schema)]
struct Percent {
    #[schema(ge = 0, le = 100)]
    value: i64,
}

#[tokio::test]
async fn a_queued_struct_the_schema_refuses_does_not_come_out() {
    let fake: FakeStructuredBackend = FakeStructuredBackend::default();
    fake.queue(&Percent { value: 900 });
    let refused: GenAiError = fake
        .chat_structured::<Percent>(&[], GenerationOptions::default())
        .await
        .expect_err("out of range");
    assert!(matches!(refused, GenAiError::Schema(_)), "{refused:?}");
}

async fn moderation_step(fake: FakeModerationBackend, op: String, args: Value) -> Outcome {
    match op.as_str() {
        "fail_next" => fake.fail_next(down(&args[0])),
        "flag" => fake.flag(&text(&args[0])),
        "flag_as" => fake.flag_as(&text(&args[0]), text(&args[1])),
        "check" => {
            let backend: &dyn ModerationBackend = &fake;
            return backend
                .check(&text(&args[0]))
                .await
                .map(|verdict| json!(verdict))
                .map_err(genai_error);
        }
        other => panic!("unknown op {other}"),
    }
    Ok(Value::Null)
}

#[tokio::test]
async fn moderation_fake() {
    let recorded: Value = section("genai_moderation");
    let fake: FakeModerationBackend = FakeModerationBackend::default();
    replay(&recorded, |op, args| {
        moderation_step(fake.clone(), op, args)
    })
    .await;
    assert_eq!(json!(fake.calls()), recorded["calls"]);
    assert_eq!(json!(fake.checked()), recorded["state"]);
}

async fn search_step(fake: Arc<FakeWebSearchBackend>, op: String, args: Value) -> Outcome {
    match op.as_str() {
        "fail_next" => fake.fail_next(down(&args[0])),
        "add_results" => fake.add_results(
            &text(&args[0]),
            items(&args[1]).iter().map(|title| SearchResult {
                title: text(title),
                url: format!("https://{}.test", text(title)),
                ..SearchResult::default()
            }),
        ),
        "search" => {
            let backend: Arc<dyn WebSearchBackend> = fake;
            let limit: usize = args[1]
                .as_u64()
                .and_then(|limit| usize::try_from(limit).ok())
                .expect("limit");
            return backend
                .search(&text(&args[0]), limit)
                .await
                .map(|results| json!(results))
                .map_err(genai_error);
        }
        other => panic!("unknown op {other}"),
    }
    Ok(Value::Null)
}

#[tokio::test]
async fn search_fake() {
    let recorded: Value = section("genai_search");
    let fake: Arc<FakeWebSearchBackend> = Arc::new(FakeWebSearchBackend::default());
    replay(&recorded, |op, args| {
        search_step(Arc::clone(&fake), op, args)
    })
    .await;
    assert_eq!(json!(fake.calls()), recorded["calls"]);
    assert_eq!(json!(fake.queries()), recorded["state"]);
}

#[test]
fn a_fake_shows_no_prompt_in_debug() {
    let fake: FakeTextBackend = FakeTextBackend::new("resposta secreta");
    fake.queue(["outra"]);
    let shown: String = format!("{fake:?}");
    assert!(
        !shown.contains("secreta") && !shown.contains("outra"),
        "{shown}"
    );
}
