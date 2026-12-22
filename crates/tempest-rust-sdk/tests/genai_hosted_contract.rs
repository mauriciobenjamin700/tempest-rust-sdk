//! Contract tests: the hosted generation providers match Python v1.0.0.
//!
//! `tests/fixtures/genai_hosted.json` is recorded by
//! `scripts/python_genai_hosted_fixtures.py` against a scripted transport.
//! Here the same replies come from a local server, and the requests it
//! receives must be the ones Python sent, byte for byte. What a transport of
//! Python's cannot show (a stream cut at any byte, a dropped one, a silent
//! server, what an error hides) has Rust tests of its own.

#![cfg(all(feature = "genai-hosted", feature = "settings"))]

#[path = "http/scripted_server.rs"]
mod scripted_server;

use std::collections::{BTreeMap, BTreeSet};
use std::num::NonZeroU32;
use std::time::Duration;

use scripted_server::{Act, Server};
use serde::Serialize;
use serde_json::{Map, Value, json};
use tempest_rust_sdk::Schema;
use tempest_rust_sdk::genai::{
    ANTHROPIC_PROVIDER, ANTHROPIC_STOP_REASONS, ANTHROPIC_VERSION, AnthropicGenerator,
    AnthropicGeneratorOptions, ChatBackend, ChatMessage, ChatStreamEvent,
    CompleteStructuredOptions, DEFAULT_ANTHROPIC_MAX_TOKENS, DEFAULT_ANTHROPIC_MODEL,
    DEFAULT_ANTHROPIC_URL, DEFAULT_DEEPSEEK_MODEL, DEFAULT_DEEPSEEK_URL, DEFAULT_GOOGLE_OPENAI_URL,
    DEFAULT_OPENAI_URL, Effort, GOOGLE_EFFORT_VALUES, GenAiError, GenAiStream,
    GenerateWithUsageOptions, GenerationConfig, GenerationOptions, HOSTED_PROVIDERS,
    HostedApiError, HostedErrorKind, HostedGenerator, HostedGeneratorOptions, HostedProvider,
    MODEL_PREFIXES, OPENAI_FINISH_REASONS, OPENAI_MAX_TOKENS_FIELD, OpenAiCompatEmbedder,
    OpenAiCompatEmbedderOptions, OpenAiCompatGenerator, OpenAiCompatGeneratorOptions,
    StructuredCompletion, StructuredCompletionBackend, StructuredOutputMode, StructuredTextBackend,
    SupportsEmbed, SupportsGenerate, TextBackend, anthropic_usage, hosted_generator,
    resolve_provider, supports_documents, to_anthropic_messages, to_anthropic_tools,
};
use tempest_rust_sdk::retry::RetryPolicy;
use tempest_rust_sdk::settings::{BaseAppSettings, HostedGenAiSettings, SettingsSources};

const FIXTURES: &str = include_str!("fixtures/genai_hosted.json");
const KEY: &str = "test-key";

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

fn whole(value: &Value) -> u32 {
    u32::try_from(value.as_u64().expect("integer")).expect("u32")
}

fn messages(value: &Value) -> Vec<ChatMessage> {
    serde_json::from_value(value.clone()).expect("messages")
}

fn config(value: &Value) -> GenerationConfig {
    GenerationConfig::model_validate(value).expect("config")
}

fn pairs(value: &Value) -> Vec<(String, String)> {
    object(value)
        .iter()
        .map(|(name, value)| (name.clone(), text(value).to_owned()))
        .collect()
}

/// One line.
#[derive(Debug, Schema, Serialize)]
struct Line {
    #[schema(min_length = 2, max_length = 8)]
    sku: String,
    #[schema(gt = 0, le = 10.5)]
    amount: f64,
}

/// A schema whose name the wire does not take.
#[derive(Debug, Schema, Serialize)]
struct Ação {
    #[schema(description = "O nome, com acento: é")]
    nome: String,
}

fn policy(attempts: u32, anthropic: bool) -> RetryPolicy {
    let mut statuses: BTreeSet<u16> = RetryPolicy::default().retry_statuses;
    if anthropic {
        statuses.insert(529);
    }
    RetryPolicy {
        max_attempts: NonZeroU32::new(attempts).expect("positive"),
        backoff_initial_seconds: 0.0,
        retry_statuses: statuses,
        retry_on_read_timeout: false,
        ..RetryPolicy::default()
    }
}

fn case_policy(case: &Value, anthropic: bool) -> RetryPolicy {
    let attempts: u32 = case["retry"]
        .get("max_attempts")
        .map_or(RetryPolicy::default().max_attempts.get(), whole);
    policy(attempts, anthropic)
}

fn effort(name: &str) -> Effort {
    match name {
        "low" => Effort::Low,
        "medium" => Effort::Medium,
        "high" => Effort::High,
        "xhigh" => Effort::Xhigh,
        _ => Effort::Max,
    }
}

fn anthropic(case: &Value, url: &str) -> HostedGenerator {
    let given: &Value = &case["options"];
    let mut options: AnthropicGeneratorOptions = AnthropicGeneratorOptions {
        model: "claude-x".to_owned(),
        base_url: format!("{url}/"),
        retry_policy: Some(case_policy(case, true)),
        config: given.get("config").map(config),
        extra_body: object(&given["extra_body"]),
        extra_headers: pairs(&given["extra_headers"]),
        ..AnthropicGeneratorOptions::new(KEY)
    };
    if let Some(max_tokens) = given.get("max_tokens") {
        options.max_tokens = NonZeroU32::new(whole(max_tokens)).expect("positive");
    }
    if let Some(version) = given.get("anthropic_version") {
        text(version).clone_into(&mut options.anthropic_version);
    }
    HostedGenerator::Anthropic(AnthropicGenerator::new(options).expect("generator"))
}

fn openai(case: &Value, url: &str) -> HostedGenerator {
    let given: &Value = &case["options"];
    let mut options: OpenAiCompatGeneratorOptions = OpenAiCompatGeneratorOptions {
        base_url: format!("{url}/v1/"),
        retry_policy: Some(case_policy(case, false)),
        extra_body: object(&given["extra_body"]),
        extra_headers: pairs(&given["extra_headers"]),
        effort_values: pairs(&given["effort_values"])
            .into_iter()
            .map(|(name, value)| (effort(&name), value))
            .collect(),
        ..OpenAiCompatGeneratorOptions::new("gpt-x", KEY)
    };
    if let Some(names) = given.get("forward_params") {
        options.forward_params = list(names)
            .iter()
            .map(|name| text(name).to_owned())
            .collect();
    }
    if let Some(field) = given.get("max_tokens_field") {
        text(field).clone_into(&mut options.max_tokens_field);
    }
    if let Some(provider) = given.get("provider") {
        text(provider).clone_into(&mut options.provider);
    }
    if let Some(accepts) = given.get("accepts_documents") {
        options.accepts_documents = accepts == true;
    }
    if given.get("structured_output").is_some() {
        options.structured_output = StructuredOutputMode::JsonObject;
    }
    if given.get("effort_field").is_some() {
        options.effort_field = None;
    }
    HostedGenerator::OpenAiCompat(OpenAiCompatGenerator::new(options).expect("generator"))
}

fn outcome<T: Serialize>(built: &StructuredCompletion<T>) -> Value {
    json!({
        "text": built.text,
        "output": built.output,
        "error": built.error.is_some(),
        "usage": built.usage,
        "stop_reason": built.stop_reason.as_str(),
        "provider_stop_reason": built.provider_stop_reason,
    })
}

async fn drain<T>(
    mut stream: GenAiStream<T>,
    pieces: &mut Vec<Value>,
    plain: impl Fn(T) -> Value,
) -> Result<Value, GenAiError>
where
    T: Send,
{
    while let Some(piece) = stream.next().await {
        pieces.push(plain(piece?));
    }
    assert!(stream.next().await.is_none());
    Ok(Value::Null)
}

async fn structured<T: Schema + Serialize + Send>(
    generator: &HostedGenerator,
    case: &Value,
    turns: &[ChatMessage],
    options: GenerationOptions,
) -> Result<Value, GenAiError> {
    if case["call"] == "chat_structured" {
        let value: T = generator.chat_structured(turns, options).await?;
        return Ok(json!(value));
    }
    let built: StructuredCompletion<T> = generator
        .complete_structured(
            turns,
            CompleteStructuredOptions {
                effort: case.get("effort").map(|name| effort(text(name))),
                cache_system: case["cache_system"] == true,
                max_tokens: case.get("max_tokens").map(whole),
                config: options.config,
                overrides: options.overrides,
            },
        )
        .await?;
    Ok(outcome(&built))
}

async fn answer(
    generator: &HostedGenerator,
    case: &Value,
    pieces: &mut Vec<Value>,
) -> Result<Value, GenAiError> {
    let options: GenerationOptions = GenerationOptions {
        config: case.get("config").map(config),
        overrides: object(&case["kwargs"]),
    };
    let prompt: &str = case["prompt"].as_str().unwrap_or_default();
    let turns: Vec<ChatMessage> = case.get("messages").map(messages).unwrap_or_default();
    let tools: Vec<Value> = case["tools"].as_array().cloned().unwrap_or_default();
    match text(&case["call"]) {
        "chat" => generator.chat(&turns, options).await.map(Value::from),
        "generate" => generator.generate(prompt, options).await.map(Value::from),
        "chat_with_usage" => Ok(json!(generator.chat_with_usage(&turns, options).await?)),
        "generate_with_usage" => {
            let options: GenerateWithUsageOptions = GenerateWithUsageOptions {
                system: case["system"].as_str().map(str::to_owned),
                generation: options,
            };
            Ok(json!(generator.generate_with_usage(prompt, options).await?))
        }
        "chat_with_tools" => {
            let backend = generator.tool_calling().expect("calls tools");
            Ok(json!(
                backend.chat_with_tools(&turns, &tools, options).await?
            ))
        }
        "stream" => drain(generator.stream(prompt, options), pieces, Value::from).await,
        "stream_chat" => {
            let backend = generator.chat_streaming().expect("streams a chat");
            drain(backend.stream_chat(&turns, options), pieces, Value::from).await
        }
        "stream_chat_with_tools" => {
            let backend = generator.tool_streaming().expect("streams tools");
            let stream: GenAiStream<ChatStreamEvent> =
                backend.stream_chat_with_tools(&turns, &tools, options);
            drain(stream, pieces, |event| match event {
                ChatStreamEvent::TextDelta(text) => json!({"text": text}),
                ChatStreamEvent::ToolCalls(calls) => json!({"tool_calls": calls}),
            })
            .await
        }
        _ if case["schema"] == "Line" => structured::<Line>(generator, case, &turns, options).await,
        _ => structured::<Ação>(generator, case, &turns, options).await,
    }
}

fn check_error(error: &GenAiError, expected: &Value, name: &str) {
    match error {
        GenAiError::Hosted(error) => {
            let error: &HostedApiError = error;
            let class: &str = match error.kind {
                HostedErrorKind::Authentication => "HostedAuthenticationError",
                HostedErrorKind::RateLimit => "HostedRateLimitError",
                HostedErrorKind::Server => "HostedServerError",
                HostedErrorKind::Other => "HostedAPIError",
            };
            let got: Value = json!({
                "class": class,
                "message": error.to_string(),
                "provider": error.provider,
                "status_code": error.status_code,
                "error_type": error.error_type,
                "detail": error.detail,
                "request_id": error.request_id,
                "retry_after": error.retry_after,
            });
            assert_eq!(&got, expected, "{name}");
        }
        GenAiError::Invalid(message) => assert_eq!(expected["message"], *message, "{name}"),
        other => panic!("{name}: {other}"),
    }
}

/// Python's answer, without the empty `tool_calls` the port leaves out.
fn without_empty_calls(expected: &Value) -> Value {
    let mut expected: Value = expected.clone();
    if expected["tool_calls"] == json!([])
        && let Some(message) = expected.as_object_mut()
    {
        message.remove("tool_calls");
    }
    expected
}

/// Builds the generator of a case against a server.
type Build = fn(&Value, &str) -> HostedGenerator;

async fn check_calls(calls: &Value, build: Build) {
    for case in list(calls) {
        let splits: &[usize] = if text(&case["call"]).starts_with("stream") {
            &[usize::MAX, 1, 2, 7]
        } else {
            &[usize::MAX]
        };
        for split in splits {
            let name: String = format!("{} / {split}", case["name"]);
            let server: Server = Server::replies(case, *split).await;
            let mut pieces: Vec<Value> = Vec::new();
            let got: Result<Value, GenAiError> =
                answer(&build(case, &server.url), case, &mut pieces).await;
            let expected: &Value = &case["outcome"];
            match got {
                Ok(value) => {
                    assert_eq!(value, without_empty_calls(&expected["ok"]), "{name}");
                    assert!(expected.get("error").is_none(), "{name}");
                }
                Err(error) => check_error(&error, &expected["error"], &name),
            }
            assert_eq!(json!(pieces), expected["pieces"], "{name}");
            assert_eq!(&server.sent(), list(&case["sent"]), "{name}");
        }
    }
}

#[tokio::test]
async fn anthropic_calls_match() {
    check_calls(&fixtures()["calls"]["anthropic"], anthropic).await;
}

#[tokio::test]
async fn openai_calls_match() {
    check_calls(&fixtures()["calls"]["openai"], openai).await;
}

#[tokio::test]
async fn embedder_calls_match() {
    for case in list(&fixtures()["calls"]["embedder"]) {
        let server: Server = Server::replies(case, usize::MAX).await;
        let given: &Value = &case["options"];
        let prefix = |name: &str| given[name].as_str().unwrap_or_default().to_owned();
        let embedder: OpenAiCompatEmbedder =
            OpenAiCompatEmbedder::new(OpenAiCompatEmbedderOptions {
                base_url: format!("{}/v1/", server.url),
                retry_policy: Some(case_policy(case, false)),
                dimensions: given.get("dimensions").map(whole),
                extra_headers: pairs(&given["extra_headers"]),
                query_prefix: prefix("query_prefix"),
                passage_prefix: prefix("passage_prefix"),
                ..OpenAiCompatEmbedderOptions::new("embed-x", KEY)
            })
            .expect("embedder");
        let texts: Vec<String> = serde_json::from_value(case["texts"].clone()).expect("texts");
        let batch: Option<usize> = case
            .get("batch_size")
            .map(|size| whole(size).try_into().expect("usize"));
        let seam: &dyn SupportsEmbed = &embedder;
        let got: Result<Vec<Vec<f64>>, GenAiError> = match text(&case["call"]) {
            "embed" => seam.embed(&texts, batch).await,
            "embed_query" => seam.embed_query(&texts, batch).await,
            _ => seam.embed_passages(&texts, batch).await,
        };
        match got {
            Ok(vectors) => assert_eq!(json!(vectors), case["outcome"]["ok"], "{}", case["name"]),
            Err(error) => check_error(&error, &case["outcome"]["error"], text(&case["name"])),
        }
        assert_eq!(&server.sent(), list(&case["sent"]), "{}", case["name"]);
    }
}

#[test]
fn constants_and_tables_match() {
    let fixture: Value = fixtures();
    let constants: Value = json!({
        "urls": [
            DEFAULT_ANTHROPIC_URL, DEFAULT_OPENAI_URL, DEFAULT_DEEPSEEK_URL,
            DEFAULT_GOOGLE_OPENAI_URL,
        ],
        "models": [DEFAULT_ANTHROPIC_MODEL, DEFAULT_DEEPSEEK_MODEL],
        "anthropic": [ANTHROPIC_PROVIDER, ANTHROPIC_VERSION, DEFAULT_ANTHROPIC_MAX_TOKENS],
        "stop_reasons": [
            ANTHROPIC_STOP_REASONS.map(|(name, stop)| json!([name, stop.as_str()])),
            OPENAI_FINISH_REASONS.map(|(name, stop)| json!([name, stop.as_str()])),
        ],
        "providers": HOSTED_PROVIDERS,
        "prefixes": MODEL_PREFIXES,
        "google_effort": GOOGLE_EFFORT_VALUES,
        "openai_max_tokens_field": OPENAI_MAX_TOKENS_FIELD,
    });
    assert_eq!(constants, fixture["constants"]);
    for case in list(&fixture["resolved"]) {
        match resolve_provider(text(&case[0])) {
            Ok(provider) => assert_eq!(case[1]["ok"], provider.as_str()),
            Err(error) => assert_eq!(case[1]["error"], error.to_string()),
        }
    }
    for case in list(&fixture["documents"]) {
        assert_eq!(case[1], supports_documents(text(&case[0])), "{}", case[0]);
    }
}

#[test]
fn the_anthropic_translation_matches() {
    let translated: Value = fixtures()["translated"].clone();
    for case in list(&translated["messages"]) {
        match to_anthropic_messages(&messages(&case[0])) {
            Ok(built) => assert_eq!(json!(built).to_string(), case[1]["ok"].to_string()),
            Err(error) => assert_eq!(case[1]["error"], error.to_string()),
        }
    }
    let tools: &Value = &translated["tools"];
    assert_eq!(json!(to_anthropic_tools(list(&tools[0]))), tools[1]);
    for case in list(&translated["usage"]) {
        assert_eq!(
            json!(anthropic_usage(Some(&case[0]))),
            case[1],
            "{}",
            case[0]
        );
    }
    assert!(anthropic_usage(None).is_none());
}

/// The options shown by `Debug`, which name what was configured.
fn shown(generator: &HostedGenerator) -> String {
    format!("{generator:?}")
}

fn check_described(generator: &HostedGenerator, expected: &Value) {
    let shown: String = shown(generator);
    assert!(!shown.contains(KEY));
    let has = |name: &str, value: &str| {
        assert!(
            shown.contains(&format!("{name}: {value}")),
            "{name}: {value} in {shown}"
        );
    };
    has("model", &format!("{:?}", text(&expected["model"])));
    has(
        "timeout",
        &format!("{:?}", expected["timeout"].as_f64().expect("number")),
    );
    let base_url: &str = text(&expected["base_url"]);
    assert!(
        shown.contains(&format!("base_url: \"{base_url}")),
        "{shown}"
    );
    match generator {
        HostedGenerator::Anthropic(_) => {
            assert_eq!(expected["class"], "AnthropicGenerator");
            has("max_tokens", &expected["max_tokens"].to_string());
        }
        HostedGenerator::OpenAiCompat(_) => {
            assert_eq!(expected["class"], "OpenAICompatGenerator");
            has("provider", &expected["provider"].to_string());
            has(
                "max_tokens_field",
                &expected["max_tokens_field"].to_string(),
            );
            has(
                "structured_output",
                if expected["structured_output"] == "json_object" {
                    "JsonObject"
                } else {
                    "JsonSchema"
                },
            );
            has(
                "effort_field",
                &format!("{:?}", expected["effort_field"].as_str()),
            );
            let efforts: BTreeMap<Effort, String> = pairs(&expected["effort_values"])
                .into_iter()
                .map(|(name, value)| (effort(&name), value))
                .collect();
            has("effort_values", &format!("{efforts:?}"));
            has(
                "accepts_documents",
                &expected["accepts_documents"].to_string(),
            );
        }
    }
}

#[test]
fn each_provider_is_built_as_in_python() {
    let fixture: Value = fixtures();
    for case in list(&fixture["built"]) {
        let given: &Value = &case[0];
        let mut options: HostedGeneratorOptions = HostedGeneratorOptions {
            provider: given["provider"]
                .as_str()
                .and_then(HostedProvider::from_name),
            base_url: given["base_url"].as_str().map(str::to_owned),
            ..HostedGeneratorOptions::new(
                text(&given["model"]),
                given["api_key"].as_str().unwrap_or(KEY),
            )
        };
        if let Some(timeout) = given["timeout"].as_f64() {
            options.timeout = timeout;
        }
        assert!(!format!("{options:?}").contains(KEY));
        match hosted_generator(options) {
            Ok(generator) => check_described(&generator, &case[1]["ok"]),
            Err(error) => assert_eq!(case[1]["error"], error.to_string()),
        }
    }
    let error: GenAiError =
        OpenAiCompatEmbedder::new(OpenAiCompatEmbedderOptions::new("m", "")).expect_err("no key");
    assert_eq!(fixture["embedder_without_key"]["error"], error.to_string());
}

#[test]
fn the_settings_build_the_same_generators() {
    let expected: Value = fixtures()["settings"].clone();
    let settings: HostedGenAiSettings =
        HostedGenAiSettings::load_from(SettingsSources::new().with_envs([
            ("ANTHROPIC_API_KEY", KEY),
            ("OPENAI_API_KEY", KEY),
            ("OPENAI_MODEL", "gpt-x"),
            ("DEEPSEEK_API_KEY", KEY),
            ("GOOGLE_API_KEY", KEY),
            ("GOOGLE_MODEL", "gemini-x"),
        ]))
        .expect("settings");
    let compatible = |options: OpenAiCompatGeneratorOptions| {
        HostedGenerator::OpenAiCompat(OpenAiCompatGenerator::new(options).expect("generator"))
    };
    let openai = settings.openai_kwargs().expect("model");
    let gemini = settings.gemini_kwargs().expect("model");
    let hosted = settings.hosted_kwargs("gemini-x", None).expect("provider");
    for shown in [
        format!("{:?}", settings.anthropic_kwargs()),
        format!("{openai:?}"),
        format!("{:?}", settings.deepseek_kwargs()),
        format!("{gemini:?}"),
        format!("{hosted:?}"),
    ] {
        assert!(shown.contains("api_key: \"***\""), "{shown}");
        assert!(!shown.contains(KEY), "{shown}");
    }
    let anthropic: AnthropicGenerator =
        AnthropicGenerator::new(settings.anthropic_kwargs().into()).expect("generator");
    check_described(
        &HostedGenerator::Anthropic(anthropic),
        &expected["anthropic"],
    );
    check_described(&compatible(openai.into()), &expected["openai"]);
    check_described(
        &compatible(settings.deepseek_kwargs().into()),
        &expected["deepseek"],
    );
    check_described(&compatible(gemini.into()), &expected["google"]);
    let hosted: HostedGenerator = hosted_generator(hosted.into()).expect("generator");
    check_described(&hosted, &expected["hosted"]);
}

fn chunk(text: &str) -> String {
    format!(
        "data: {}\n\n",
        json!({"choices": [{"delta": {"content": text}}]})
    )
}

fn failed(error: Option<Result<String, GenAiError>>) -> GenAiError {
    match error {
        Some(Err(error)) => error,
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn an_error_inside_an_openai_stream_is_not_the_end_of_the_reply() {
    for (event, message) in [
        (
            json!({"error": {"message": "CUDA out of memory", "type": "server_error"}}),
            "openai-compatible failed mid-stream (server_error: CUDA out of memory)",
        ),
        (
            json!({"error": {"message": "bad test-key"}}),
            "openai-compatible failed mid-stream (api_error: bad ***)",
        ),
        (
            json!({"error": "boom"}),
            "openai-compatible failed mid-stream (api_error: boom)",
        ),
    ] {
        let body: String = format!("{}data: {event}\n\n{}", chunk("Par"), chunk("tial"));
        let reply: Value = json!({"status": 200, "headers": {}, "body": body});
        let server: Server = Server::start(vec![Act::Reply { reply, split: 3 }]).await;
        let mut stream: GenAiStream<String> =
            openai(&json!({}), &server.url).stream("x", GenerationOptions::default());
        assert_eq!(stream.next().await.expect("piece").expect("text"), "Par");
        assert_eq!(failed(stream.next().await).to_string(), message);
        assert!(stream.next().await.is_none());
    }
}

#[tokio::test]
async fn a_connection_cut_in_the_middle_is_an_error() {
    let server: Server = Server::start(vec![Act::Cut(chunk("Par"))]).await;
    let mut stream: GenAiStream<String> =
        openai(&json!({}), &server.url).stream("x", GenerationOptions::default());
    assert_eq!(stream.next().await.expect("piece").expect("text"), "Par");
    assert!(matches!(failed(stream.next().await), GenAiError::Failed(_)));
    assert!(stream.next().await.is_none());
    assert_eq!(server.sent().len(), 1);
}

#[tokio::test]
async fn dropping_a_stream_closes_its_connection() {
    let event: String = format!(
        "data: {}\n\n",
        json!({"type": "content_block_delta", "delta": {"type": "text_delta", "text": "Par"}})
    );
    let builders: [(Build, String); 2] = [(openai, chunk("Par")), (anthropic, event)];
    for (build, body) in builders {
        let mut server: Server = Server::start(vec![Act::Hold(body)]).await;
        let generator: HostedGenerator = build(&json!({}), &server.url);
        let mut stream: GenAiStream<String> = generator.stream("x", GenerationOptions::default());
        tokio::time::sleep(Duration::from_millis(30)).await;
        assert!(server.sent().is_empty(), "nothing goes out before next()");
        assert_eq!(stream.next().await.expect("piece").expect("text"), "Par");
        assert!(server.left.try_recv().is_err());
        drop(stream);
        tokio::time::timeout(Duration::from_secs(5), server.left.recv())
            .await
            .expect("the connection was closed");
    }
}

#[tokio::test]
async fn a_cancelled_first_piece_can_be_asked_again() {
    let reply: Value = json!({"status": 200, "headers": {}, "body": chunk("a")});
    let server: Server = Server::start(vec![
        Act::Hang,
        Act::Reply {
            reply,
            split: usize::MAX,
        },
    ])
    .await;
    let mut stream: GenAiStream<String> =
        openai(&json!({}), &server.url).stream("x", GenerationOptions::default());
    let wait: Duration = Duration::from_millis(200);
    assert!(tokio::time::timeout(wait, stream.next()).await.is_err());
    assert_eq!(stream.collect().await.expect("pieces"), ["a"]);
}

#[tokio::test]
async fn a_generation_that_timed_out_is_not_repeated_and_an_embedding_is() {
    let server: Server = Server::start(vec![Act::Hang, Act::Hang]).await;
    let generator: OpenAiCompatGenerator =
        OpenAiCompatGenerator::new(OpenAiCompatGeneratorOptions {
            base_url: server.url.clone(),
            timeout: 0.1,
            ..OpenAiCompatGeneratorOptions::new("m", KEY)
        })
        .expect("generator");
    let error: GenAiError = generator
        .generate("the prompt", GenerationOptions::default())
        .await
        .expect_err("timeout");
    assert!(matches!(error, GenAiError::Failed(_)));
    assert!(!format!("{error} {error:?}").contains("the prompt"));
    assert_eq!(server.sent().len(), 1);

    let reply: Value =
        json!({"status": 200, "headers": {}, "body": r#"{"data":[{"embedding":[1]}]}"#});
    let server: Server = Server::start(vec![
        Act::Hang,
        Act::Reply {
            reply,
            split: usize::MAX,
        },
    ])
    .await;
    let embedder: OpenAiCompatEmbedder = OpenAiCompatEmbedder::new(OpenAiCompatEmbedderOptions {
        base_url: server.url.clone(),
        timeout: 0.3,
        ..OpenAiCompatEmbedderOptions::new("m", KEY)
    })
    .expect("embedder");
    let vectors: Vec<Vec<f64>> = embedder
        .embed(&["a".to_owned()], None)
        .await
        .expect("vectors");
    assert_eq!(vectors, [[1.0]]);
    assert_eq!(server.sent().len(), 2);
}

#[tokio::test]
async fn only_anthropic_repeats_an_overloaded_reply_by_default() {
    let reply = |status: u16, body: &str| Act::Reply {
        reply: json!({"status": status, "headers": {}, "body": body}),
        split: usize::MAX,
    };
    let server: Server = Server::start(vec![reply(529, "{}"), reply(200, "{}")]).await;
    let generator: AnthropicGenerator = AnthropicGenerator::new(AnthropicGeneratorOptions {
        base_url: server.url.clone(),
        ..AnthropicGeneratorOptions::new(KEY)
    })
    .expect("generator");
    let options: GenerationOptions = GenerationOptions::default();
    assert_eq!(
        generator.generate("x", options.clone()).await.expect("ok"),
        ""
    );
    assert_eq!(server.sent().len(), 2);

    let server: Server = Server::start(vec![reply(529, "{}"), reply(200, "{}")]).await;
    let generator: OpenAiCompatGenerator =
        OpenAiCompatGenerator::new(OpenAiCompatGeneratorOptions {
            base_url: server.url.clone(),
            ..OpenAiCompatGeneratorOptions::new("m", KEY)
        })
        .expect("generator");
    assert!(generator.generate("x", options).await.is_err());
    assert_eq!(server.sent().len(), 1);
}

#[tokio::test]
async fn an_extra_header_never_joins_the_key() {
    let mut case: Value = fixtures()["calls"]["anthropic"][0].clone();
    case["options"] = json!({"extra_headers": {"X-API-KEY": "other"}});
    let server: Server = Server::replies(&case, usize::MAX).await;
    let generator: HostedGenerator = anthropic(&case, &server.url);
    answer(&generator, &case, &mut Vec::new())
        .await
        .expect("answer");
    assert_eq!(server.sent()[0][2]["x-api-key"], KEY);
}

#[tokio::test]
async fn errors_hide_the_key_and_the_raw_body() {
    let secret: &str = "sk-very-secret";
    for (status, body, detail) in [
        (
            401,
            r#"{"error": {"message": "Incorrect API key: sk-very-secret"}}"#,
            "Incorrect API key: ***",
        ),
        (400, "you sent sk-very-secret", "you sent ***"),
        (302, "", ""),
    ] {
        let reply: Value = json!({"status": status, "headers": {"location": "/x"}, "body": body});
        let act: Act = Act::Reply {
            reply,
            split: usize::MAX,
        };
        let server: Server = Server::start(vec![act.clone(), act]).await;
        let generator: AnthropicGenerator = AnthropicGenerator::new(AnthropicGeneratorOptions {
            base_url: server.url.clone(),
            ..AnthropicGeneratorOptions::new(secret)
        })
        .expect("generator");
        assert!(!format!("{generator:?}").contains(secret));
        let error: GenAiError = generator
            .generate("x", GenerationOptions::default())
            .await
            .expect_err("refused");
        assert!(!format!("{error} {error:?}").contains(secret));
        let GenAiError::Hosted(hosted) = error else {
            panic!("{error}");
        };
        assert_eq!(
            (hosted.status_code, hosted.detail.as_str()),
            (status, detail)
        );
        let streamed: GenAiError = generator
            .stream("x", GenerationOptions::default())
            .collect()
            .await
            .expect_err("refused");
        assert!(!format!("{streamed} {streamed:?}").contains(secret));
        assert!(matches!(streamed, GenAiError::Hosted(_)));
    }
}

#[tokio::test]
async fn an_answer_that_is_not_an_object_is_an_error() {
    for body in ["", "<html>", "[1]"] {
        let reply: Value = json!({"status": 200, "headers": {}, "body": body});
        let act: Act = Act::Reply {
            reply,
            split: usize::MAX,
        };
        let server: Server = Server::start(vec![act]).await;
        let error: GenAiError = openai(&json!({}), &server.url)
            .generate("x", GenerationOptions::default())
            .await
            .expect_err("not JSON");
        assert_eq!(
            error.to_string(),
            "the provider's answer is not a JSON object"
        );
    }
}

#[cfg(feature = "otel")]
#[tokio::test(flavor = "current_thread")]
async fn only_the_anthropic_calls_open_a_span() {
    use opentelemetry::trace::Status;
    use opentelemetry::{Value as OtelValue, global};
    use opentelemetry_sdk::trace::{InMemorySpanExporter, SdkTracerProvider, SpanData};

    let exporter: InMemorySpanExporter = InMemorySpanExporter::default();
    global::set_tracer_provider(
        SdkTracerProvider::builder()
            .with_simple_exporter(exporter.clone())
            .build(),
    );
    let fixture: Value = fixtures();
    let calls: &Value = &fixture["calls"];
    let refused: &Value = list(&calls["anthropic"])
        .iter()
        .find(|case| case["name"] == "refused key")
        .expect("case");
    let builders: [(&Value, Build); 3] = [
        (&calls["anthropic"][0], anthropic),
        (refused, anthropic),
        (&calls["openai"][0], openai),
    ];
    exporter.reset();
    let mark: &str = "claude-spans";
    for (case, build) in builders {
        let server: Server = Server::replies(case, usize::MAX).await;
        let generator: HostedGenerator = match build(case, &server.url) {
            HostedGenerator::Anthropic(_) => HostedGenerator::Anthropic(
                AnthropicGenerator::new(AnthropicGeneratorOptions {
                    model: mark.to_owned(),
                    base_url: server.url.clone(),
                    ..AnthropicGeneratorOptions::new(KEY)
                })
                .expect("generator"),
            ),
            other @ HostedGenerator::OpenAiCompat(_) => other,
        };
        let _ = answer(&generator, case, &mut Vec::new()).await;
    }
    let spans: Vec<SpanData> = exporter
        .get_finished_spans()
        .expect("spans")
        .into_iter()
        .filter(|span| span.instrumentation_scope.name() == "tempest.genai")
        .filter(|span| span.name.contains(mark) || span.name.contains("gpt-x"))
        .collect();
    let expected: &Vec<Value> = list(&fixture["spans"]);
    assert_eq!(spans.len(), expected.len());
    for (span, expected) in spans.iter().zip(expected) {
        let attributes: Map<String, Value> = span
            .attributes
            .iter()
            .map(|attribute| {
                let value: Value = match &attribute.value {
                    OtelValue::I64(number) => Value::from(*number),
                    other => Value::from(other.as_str().replace(mark, "claude-x")),
                };
                (attribute.key.to_string(), value)
            })
            .collect();
        assert_eq!(expected["name"], span.name.replace(mark, "claude-x"));
        assert_eq!(Value::Object(attributes), expected["attributes"]);
        assert_eq!(
            expected["error"],
            matches!(span.status, Status::Error { .. })
        );
    }
}
