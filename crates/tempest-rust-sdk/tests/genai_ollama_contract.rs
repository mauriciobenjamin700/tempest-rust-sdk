//! Contract tests: the Ollama backend matches Python v1.0.0.
//!
//! `tests/fixtures/genai_ollama.json` is recorded by
//! `scripts/python_genai_ollama_fixtures.py` against a scripted transport.
//! Here the same replies come from a local server, a few bytes at a time,
//! and the requests it receives must be the ones Python sent, byte for byte.

#![cfg(all(feature = "genai-ollama", feature = "api"))]

mod ollama_support;

use std::sync::{Arc, Mutex, PoisonError};

use ollama_support::{Daemon, Warnings, policy};
use serde::Serialize;
use serde_json::{Map, Value, json};
use tempest_rust_sdk::Schema;
use tempest_rust_sdk::genai::ollama::{
    DEFAULT_OLLAMA_URL, KeepAlive, OllamaEmbedder, OllamaEmbedderOptions, OllamaError,
    OllamaErrorKind, OllamaGenerator, OllamaGeneratorOptions, ThinkLevel,
};
use tempest_rust_sdk::genai::{
    ChatBackend, ChatMessage, ChatStreamEvent, ChatStreamingBackend, GenAiError, GenAiFuture,
    GenAiStream, GenerationCache, GenerationConfig, GenerationOptions, StructuredTextBackend,
    SupportsEmbed, SupportsGenerate, TextBackend, ToolCallingBackend, ToolStreamingBackend,
};
use tempest_rust_sdk::retry::RetryPolicy;
use tempest_rust_sdk::schemas::{Loc, ValidateError};

const FIXTURES: &str = include_str!("fixtures/genai_ollama.json");

fn fixtures() -> Value {
    serde_json::from_str(FIXTURES).expect("fixture is valid JSON")
}

fn text(value: &Value) -> &str {
    value.as_str().expect("string")
}

fn list(value: &Value) -> &Vec<Value> {
    value.as_array().expect("array")
}

fn object(value: &Value) -> Map<String, Value> {
    value.as_object().cloned().unwrap_or_default()
}

fn count(value: &Value) -> u32 {
    u32::try_from(value.as_u64().expect("integer")).expect("u32")
}

/// One line.
#[derive(Debug, Serialize, Schema)]
struct Line {
    sku: String,
    #[schema(default = 1.5)]
    amount: f64,
}

/// An invoice.
#[derive(Debug, Serialize, Schema)]
struct Invoice {
    number: String,
    #[schema(default = 0, ge = 0)]
    total_cents: i64,
    note: Option<String>,
    #[schema(default)]
    tags: Vec<String>,
    #[schema(default)]
    lines: Vec<Line>,
    main: Option<Line>,
}

fn config(value: &Value) -> Option<GenerationConfig> {
    (!value.is_null()).then(|| GenerationConfig::model_validate(value).expect("config"))
}

fn think(value: &Value) -> Option<ThinkLevel> {
    match value {
        Value::Bool(think) => Some(ThinkLevel::from(*think)),
        Value::String(level) if level == "low" => Some(ThinkLevel::Low),
        Value::String(level) if level == "medium" => Some(ThinkLevel::Medium),
        Value::String(_) => Some(ThinkLevel::High),
        _ => None,
    }
}

fn keep_alive(value: &Value) -> Option<KeepAlive> {
    match value {
        Value::String(duration) => Some(KeepAlive::from(duration.as_str())),
        other => other.as_f64().map(KeepAlive::from),
    }
}

fn generator(
    case: &Value,
    daemon: &Daemon,
    cache: Option<Arc<dyn GenerationCache>>,
) -> Result<OllamaGenerator, GenAiError> {
    let given: &Value = &case["options"];
    OllamaGenerator::new(OllamaGeneratorOptions {
        base_url: format!(
            "{}{}",
            daemon.url,
            given["slashes"].as_str().unwrap_or_default()
        ),
        keep_alive: keep_alive(&given["keep_alive"]),
        http_client: Some(daemon.client.clone()),
        generation_cache: cache,
        config: config(&given["config"]),
        num_ctx: given["num_ctx"]
            .as_u64()
            .and_then(|_| count(&given["num_ctx"]).try_into().ok()),
        options: object(&given["options"]),
        think: think(&given["think"]),
        truncate: given["truncate"].as_bool(),
        ..OllamaGeneratorOptions::new("m")
    })
}

fn embedder(case: &Value, daemon: &Daemon) -> OllamaEmbedder {
    let given: &Value = &case["options"];
    let prefix = |name: &str| given[name].as_str().unwrap_or_default().to_owned();
    OllamaEmbedder::new(OllamaEmbedderOptions {
        base_url: daemon.url.clone(),
        keep_alive: keep_alive(&given["keep_alive"]),
        http_client: Some(daemon.client.clone()),
        query_prefix: prefix("query_prefix"),
        passage_prefix: prefix("passage_prefix"),
        ..OllamaEmbedderOptions::new("m")
    })
    .expect("embedder")
}

fn messages(case: &Value) -> Vec<ChatMessage> {
    serde_json::from_value(case["messages"].clone()).unwrap_or_default()
}

/// Read a stream to its end, the pieces kept as JSON.
async fn drain<T: Send>(
    mut stream: GenAiStream<T>,
    pieces: &mut Vec<Value>,
    write: impl Fn(T) -> Value,
) -> Result<Value, GenAiError> {
    while let Some(piece) = stream.next().await {
        pieces.push(write(piece?));
    }
    assert!(stream.next().await.is_none());
    Ok(Value::Null)
}

fn event(event: ChatStreamEvent) -> Value {
    match event {
        ChatStreamEvent::TextDelta(text) => json!({ "text": text }),
        ChatStreamEvent::ToolCalls(calls) => json!({ "calls": calls }),
    }
}

async fn embed(case: &Value, daemon: &Daemon) -> Result<Value, GenAiError> {
    let backend: OllamaEmbedder = embedder(case, daemon);
    let texts: Vec<String> = serde_json::from_value(case["texts"].clone()).expect("texts");
    let batch: Option<usize> = case["kwargs"]
        .get("batch_size")
        .map(|size| usize::try_from(count(size)).expect("usize"));
    let vectors: Vec<Vec<f64>> = match text(&case["call"]) {
        "embed" => backend.embed(&texts, batch).await?,
        "embed_query" => backend.embed_query(&texts, batch).await?,
        _ => backend.embed_passages(&texts, batch).await?,
    };
    Ok(json!(vectors))
}

async fn answer(
    backend: &OllamaGenerator,
    case: &Value,
    pieces: &mut Vec<Value>,
) -> Result<Value, GenAiError> {
    let options: GenerationOptions = GenerationOptions {
        config: config(&case["config"]),
        overrides: object(&case["kwargs"]),
    };
    let prompt: &str = case["prompt"].as_str().unwrap_or_default();
    let messages: Vec<ChatMessage> = messages(case);
    let tools: Vec<Value> = case["tools"].as_array().cloned().unwrap_or_default();
    Ok(match text(&case["call"]) {
        "generate" => json!(backend.generate(prompt, options).await?),
        "chat" => json!(backend.chat(&messages, options).await?),
        "chat_with_tools" => json!(backend.chat_with_tools(&messages, &tools, options).await?),
        "chat_structured" => {
            let invoice: Invoice = backend.chat_structured(&messages, options).await?;
            json!(invoice)
        }
        "generate_structured" => {
            let system: Option<&str> = case["system"].as_str();
            let invoice: Invoice = backend.generate_structured(prompt, system, options).await?;
            json!(invoice)
        }
        "stream" => drain(backend.stream(prompt, options), pieces, Value::from).await?,
        "stream_chat" => {
            drain(backend.stream_chat(&messages, options), pieces, Value::from).await?
        }
        "stream_chat_with_tools" => {
            drain(
                backend.stream_chat_with_tools(&messages, &tools, options),
                pieces,
                event,
            )
            .await?
        }
        other => panic!("unknown call {other}"),
    })
}

/// Compare an error of the daemon with the one Python raised.
fn same_ollama_error(name: &str, found: &OllamaError, expected: &Value) {
    assert_eq!(found.model, "m", "{name}");
    let message: String = found.to_string();
    let kind: &str = text(&expected["type"]);
    match (&found.kind, kind) {
        (OllamaErrorKind::Status(status), "HTTPStatusError") => {
            assert_eq!(json!(status), expected["status"], "{name}");
            assert!(!message.contains("secret"), "{name}: {message}");
            return;
        }
        (OllamaErrorKind::Malformed, "JSONDecodeError") => return,
        (OllamaErrorKind::NoContent, "ValueError") => {
            assert_eq!(message, text(&expected["message"]), "{name}");
            return;
        }
        (OllamaErrorKind::Daemon, "OllamaError")
        | (OllamaErrorKind::ThinkingUnsupported, "OllamaThinkingUnsupportedError") => {}
        (
            OllamaErrorKind::ContextExceeded {
                prompt_tokens,
                context_window,
            },
            "OllamaContextExceededError",
        ) => {
            assert_eq!(json!(prompt_tokens), expected["prompt_tokens"], "{name}");
            let window: &Value = &expected["context_window"];
            assert_eq!(json!(context_window), *window, "{name}");
        }
        (OllamaErrorKind::FormatIgnored { think }, "OllamaFormatIgnoredError") => {
            assert_eq!(json!(found.content), expected["content"], "{name}");
            assert_eq!(json!(think.map(Value::from)), expected["think"], "{name}");
        }
        _ => panic!("{name}: {found:?} is not {expected}"),
    }
    assert_eq!(found.detail, text(&expected["detail"]), "{name}");
    let expected: &str = text(&expected["message"]);
    let shown: &str = expected
        .split_once(": raw=")
        .map_or(expected, |(before, _)| before);
    assert_eq!(message, shown, "{name}");
}

fn same_error(name: &str, found: &GenAiError, expected: &Value) {
    match found {
        GenAiError::Ollama(error) => same_ollama_error(name, error, expected),
        GenAiError::Invalid(message) => {
            assert!(["ValueError", "TypeError"].contains(&text(&expected["type"])));
            assert_eq!(message, text(&expected["message"]), "{name}");
        }
        GenAiError::Schema(ValidateError::Fields(items)) => {
            let items: Vec<Value> = items
                .iter()
                .map(|item| {
                    let loc: Vec<Value> = item
                        .loc
                        .iter()
                        .map(|step| match step {
                            Loc::Key(key) => json!(key),
                            Loc::Index(index) => json!(index),
                        })
                        .collect();
                    json!([loc, item.error_type])
                })
                .collect();
            assert_eq!(json!(items), expected["errors"], "{name}");
        }
        other => panic!("{name}: {other:?} is not {expected}"),
    }
}

/// What this port answers where Python v1.0.0 has a defect.
fn check_fixed(name: &str, found: &Result<Value, GenAiError>, pieces: &[Value]) {
    let failed = |kind: OllamaErrorKind, detail: &str| -> bool {
        matches!(found, Err(GenAiError::Ollama(error))
            if error.kind == kind && error.detail == detail)
    };
    match name {
        "null response" | "null content" => {
            assert_eq!(*found.as_ref().expect("answered"), "", "{name}");
        }
        "ended without done" => {
            assert_eq!(pieces, [json!("a")]);
            assert!(failed(
                OllamaErrorKind::Interrupted,
                "the stream ended before the daemon said the reply was done"
            ));
        }
        "next line character" => {
            assert!(found.is_ok());
            assert_eq!(pieces, [json!("a\u{85}b")]);
        }
        "embed too few" => assert!(failed(OllamaErrorKind::Malformed, "1 vectors for 3 texts")),
        "embed null" => assert!(failed(OllamaErrorKind::Malformed, "0 vectors for 3 texts")),
        other => panic!("undecided defect: {other}"),
    }
}

/// Run every call of the fixture, the replies cut in pieces of `chunk`
/// bytes.
async fn run_calls(chunk: usize) {
    let daemon: Daemon = Daemon::start(&Value::Null).await;
    for case in list(&fixtures()["calls"]) {
        let name: &str = text(&case["name"]);
        daemon.expect(&case["replies"], chunk);
        let warnings: Warnings = Warnings::default();
        let mut pieces: Vec<Value> = Vec::new();
        let found: Result<Value, GenAiError> = {
            let _guard = warnings.capture();
            if text(&case["call"]).starts_with("embed") {
                embed(case, &daemon).await
            } else {
                let backend: OllamaGenerator = generator(case, &daemon, None).expect("generator");
                answer(&backend, case, &mut pieces).await
            }
        };
        assert_eq!(json!(daemon.sent()), case["sent"], "{name}");
        if case.get("python_bug").is_some() {
            check_fixed(name, &found, &pieces);
            continue;
        }
        if let Some(expected) = case.get("pieces") {
            assert_eq!(json!(pieces), *expected, "{name}");
        }
        match (&found, case.get("error")) {
            (Err(error), Some(expected)) => same_error(name, error, expected),
            (Ok(found), None) if name == "tools without a message" => {
                assert_eq!(*found, json!({"role": "assistant", "content": null}));
            }
            (Ok(found), None) => assert_eq!(*found, case["ok"], "{name}"),
            _ => panic!("{name}: {found:?}, Python {:?}", case.get("error")),
        }
        let expected: Vec<Value> = case
            .get("warnings")
            .map_or_else(Vec::new, |kept| list(kept).clone());
        assert_eq!(warnings.kept(), expected, "{name}");
    }
}

#[tokio::test]
async fn calls_match_python() {
    run_calls(usize::MAX).await;
}

#[tokio::test]
async fn calls_match_python_whatever_the_chunks() {
    run_calls(1).await;
    run_calls(7).await;
}

#[test]
fn defaults_match_python() {
    let defaults: Value = fixtures()["defaults"].clone();
    let generator: OllamaGeneratorOptions = OllamaGeneratorOptions::new("m");
    let embedder: OllamaEmbedderOptions = OllamaEmbedderOptions::new("m");
    assert_eq!(DEFAULT_OLLAMA_URL, text(&defaults["url"]));
    assert_eq!(generator.base_url, DEFAULT_OLLAMA_URL);
    assert_eq!(embedder.base_url, DEFAULT_OLLAMA_URL);
    assert_eq!(json!(generator.timeout), defaults["generator"]["timeout"]);
    assert_eq!(json!(embedder.timeout), defaults["embedder"]["timeout"]);
    assert!(generator.keep_alive.is_none() && embedder.keep_alive.is_none());
    assert!(generator.config.is_none() && generator.num_ctx.is_none());
    assert!(generator.options.is_empty() && generator.generation_cache.is_none());
    assert!(generator.think.is_none() && generator.truncate.is_none());
    assert_eq!(
        embedder.query_prefix,
        text(&defaults["embedder"]["query_prefix"])
    );
    assert_eq!(
        embedder.passage_prefix,
        text(&defaults["embedder"]["passage_prefix"])
    );
}

#[tokio::test]
async fn constructor_refusals_match_python() {
    let daemon: Daemon = Daemon::silent().await;
    for refused in list(&fixtures()["refused"]) {
        let found: GenAiError =
            generator(&json!({ "options": refused[0] }), &daemon, None).expect_err("refused");
        assert!(matches!(&found, GenAiError::Invalid(message) if *message == text(&refused[1])));
    }
}

#[tokio::test]
async fn truncation_band_matches_python() {
    let daemon: Daemon = Daemon::start(&Value::Null).await;
    for band in list(&fixtures()["bands"]) {
        let reply: Value = json!({"message": {"content": "ok"}, "prompt_eval_count": band[1]});
        daemon.expect(
            &json!([{"status": 200, "body": reply.to_string()}]),
            usize::MAX,
        );
        let case: Value = json!({"options": {"num_ctx": band[0]}});
        let backend: OllamaGenerator = generator(&case, &daemon, None).expect("generator");
        let warnings: Warnings = Warnings::default();
        let guard = warnings.capture();
        backend
            .chat(&[ChatMessage::user("x")], GenerationOptions::default())
            .await
            .expect("answered");
        drop(guard);
        assert_eq!(json!(!warnings.kept().is_empty()), band[2], "{band}");
    }
}

/// A cache that shows its entries.
#[derive(Default)]
struct Shown(Mutex<Map<String, Value>>);

impl GenerationCache for Shown {
    fn get<'a>(&'a self, key: &'a str) -> GenAiFuture<'a, Option<String>> {
        Box::pin(async move {
            let entries = self.0.lock().unwrap_or_else(PoisonError::into_inner);
            Ok(entries.get(key).map(|value| text(value).to_owned()))
        })
    }

    fn set<'a>(&'a self, key: &'a str, value: &'a str) -> GenAiFuture<'a, ()> {
        Box::pin(async move {
            let mut entries = self.0.lock().unwrap_or_else(PoisonError::into_inner);
            entries.insert(key.to_owned(), Value::from(value));
            Ok(())
        })
    }
}

#[tokio::test]
async fn cache_keys_match_python() {
    let daemon: Daemon = Daemon::start(&Value::Null).await;
    for case in list(&fixtures()["cache"]) {
        let name: &str = text(&case["name"]);
        daemon.expect(&json!([case["reply"], case["reply"]]), usize::MAX);
        let cache: Arc<Shown> = Arc::default();
        let kept: Arc<dyn GenerationCache> = Arc::<Shown>::clone(&cache);
        let backend: OllamaGenerator = generator(case, &daemon, Some(kept)).expect("generator");
        for expected in list(&case["answers"]) {
            let found: Value = answer(&backend, case, &mut Vec::new())
                .await
                .expect("answered");
            assert_eq!(found, *expected, "{name}");
        }
        let stored: Map<String, Value> = cache
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        assert_eq!(Value::Object(stored), case["stored"], "{name}");
        assert_eq!(json!(daemon.sent().len()), case["requests"], "{name}");
    }
}

#[tokio::test]
async fn read_timeout_costs_the_attempts_python_makes() {
    let attempts: Value = fixtures()["attempts"].clone();
    for (name, retrying) in [("generate", false), ("embed", false), ("retrying", true)] {
        let daemon: Daemon = Daemon::silent().await;
        let retry_policy: Option<RetryPolicy> = retrying.then(|| RetryPolicy {
            retry_on_read_timeout: true,
            ..policy()
        });
        let failed: bool = if name == "embed" {
            let backend: OllamaEmbedder = OllamaEmbedder::new(OllamaEmbedderOptions {
                base_url: daemon.url.clone(),
                timeout: 0.2,
                retry_policy,
                ..OllamaEmbedderOptions::new("m")
            })
            .expect("embedder");
            backend.embed(&["x".to_owned()], None).await.is_err()
        } else {
            let backend: OllamaGenerator = OllamaGenerator::new(OllamaGeneratorOptions {
                base_url: daemon.url.clone(),
                timeout: 0.2,
                retry_policy,
                ..OllamaGeneratorOptions::new("m")
            })
            .expect("generator");
            let found = backend.generate("x", GenerationOptions::default()).await;
            matches!(found, Err(GenAiError::Failed(_)))
        };
        assert!(failed, "{name}");
        assert_eq!(json!(daemon.sent().len()), attempts[name], "{name}");
    }
}
