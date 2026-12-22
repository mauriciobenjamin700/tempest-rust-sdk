//! Contract tests: the generation contracts match Python v1.0.0.
//!
//! `tests/fixtures/genai.json` is recorded by
//! `scripts/python_genai_fixtures.py`. What Python cannot show (the batch
//! scheduler's guarantees, what an error hides) has Rust tests of its own.

use std::num::NonZeroUsize;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::{DateTime, NaiveDate, Utc};
use serde::Serialize;
use serde_json::{Map, Value, json};
use tempest_rust_sdk::Schema;
use tempest_rust_sdk::exceptions::AppError;
use tempest_rust_sdk::genai::{
    ANTHROPIC_STREAM_ERROR_STATUS, BatchError, BatchScheduler, BatchSchedulerOptions,
    BuildStructuredCompletionOptions, CachedGenerateOptions, ChatBackend, ChatMessage, ChatRole,
    ChatStreamEvent, DEFAULT_DOCUMENT_FILENAME, DEFAULT_PER_MESSAGE_OVERHEAD, DOCUMENT_MEDIA_TYPES,
    DocumentPartOptions, Effort, GenAiError, GenAiFuture, GenAiStream,
    GenerateStructuredListOptions, GenerationCache, GenerationConfig, GenerationOptions,
    HostedApiError, HostedErrorKind, InMemoryGenerationCache, MessageContent, PDF_MEDIA_TYPE,
    StopReason, StructuredCompletion, SupportsEmbed, SupportsGenerate, TokenUsage, ToolArguments,
    ToolCall, ToolCallingBackend, TruncateMessagesOptions, build_structured_completion,
    cached_generate, count_message_tokens, count_tokens, document_part, extract_json_list,
    extract_json_object, generate_structured_list, image_part, is_deterministic, is_document_part,
    make_generation_key, parse_structured, parse_structured_list, sse_data, stream_error,
    strict_json_schema, truncate_messages,
};
use tempest_rust_sdk::schemas::ValidateError;
use tempest_rust_sdk::schemas::input::{FromInput, InputErrors, JsonSchemaGenerator};
use uuid::Uuid;

const FIXTURES: &str = include_str!("fixtures/genai.json");

fn fixtures() -> Value {
    serde_json::from_str(FIXTURES).expect("fixture is valid JSON")
}

fn text(value: &Value) -> &str {
    value.as_str().expect("string")
}

fn list(value: &Value) -> &Vec<Value> {
    value.as_array().expect("array")
}

fn object(value: &Value) -> &Map<String, Value> {
    value.as_object().expect("object")
}

fn whole(value: &Value) -> usize {
    usize::try_from(value.as_u64().expect("integer")).expect("usize")
}

fn messages(value: &Value) -> Vec<ChatMessage> {
    serde_json::from_value(value.clone()).expect("messages")
}

fn words(text: &str) -> Vec<u32> {
    text.split(' ').map(|_| 0).collect()
}

#[derive(Clone, Copy)]
enum Color {
    Red,
    Blue,
}

impl FromInput for Color {
    fn from_input(
        input: &Value,
        loc: &[tempest_rust_sdk::Loc],
        errors: &mut InputErrors,
    ) -> Option<Self> {
        match input.as_str() {
            Some("red") => Some(Self::Red),
            Some("blue") => Some(Self::Blue),
            _ => {
                errors.push(loc, "enum", "Input should be 'red' or 'blue'", input, None);
                None
            }
        }
    }

    fn json_schema(generator: &mut JsonSchemaGenerator) -> Map<String, Value> {
        generator.string_enum::<Self>("Color", &["red", "blue"])
    }

    fn json_default(&self) -> Option<Value> {
        Some(Value::from(match self {
            Self::Red => "red",
            Self::Blue => "blue",
        }))
    }
}

/// One line.
#[derive(Schema)]
#[expect(dead_code, reason = "only its schema is read")]
struct Line {
    #[schema(min_length = 2, max_length = 8)]
    sku: String,
    #[schema(gt = 0, le = 10.5)]
    amount: f64,
}

/// An invoice.
///
/// With two paragraphs.
#[derive(Schema)]
#[expect(dead_code, reason = "only its schema is read")]
struct Invoice {
    #[schema(title = "Invoice no.", description = "As printed.")]
    number: String,
    issued_on: NaiveDate,
    paid_at: Option<DateTime<Utc>>,
    owner_id: Uuid,
    #[schema(min_length = 2, max_length = 5)]
    lines: Vec<Line>,
    first_line: Line,
    extra_line: Option<Line>,
    #[schema(default)]
    tags: Vec<String>,
    #[schema(default = 3, ge = 1, lt = 100)]
    quantity: i64,
    #[schema(default)]
    paid: bool,
    #[schema(max_length = 20)]
    note: Option<String>,
    #[schema(default = Color::Red)]
    color: Color,
    #[schema(default = "é")]
    label: String,
}

/// An item.
#[derive(Debug, Clone, PartialEq, Serialize, Schema)]
struct Item {
    name: String,
    #[schema(default)]
    score: i64,
}

/// A tree.
#[derive(Schema)]
#[expect(dead_code, reason = "only its schema is read")]
struct Node {
    name: String,
    #[schema(default)]
    children: Vec<Node>,
}

/// What a refused value reports, in the fixture's shape.
fn failure(error: &GenAiError) -> Value {
    match error {
        GenAiError::Schema(ValidateError::Fields(items)) => json!({ "items": items }),
        GenAiError::Invalid(_) | GenAiError::NoJson(_) => json!({ "message": error.to_string() }),
        other => panic!("unexpected error: {other:?}"),
    }
}

fn outcome<T: Serialize>(result: Result<T, GenAiError>) -> Value {
    match result {
        Ok(value) => json!({ "ok": value }),
        Err(error) => failure(&error),
    }
}

#[test]
fn defaults_match() {
    let defaults: Value = fixtures()["defaults"].take();
    assert_eq!(whole(&defaults["overhead"]), DEFAULT_PER_MESSAGE_OVERHEAD);
    let listing: GenerateStructuredListOptions = GenerateStructuredListOptions::default();
    assert_eq!(defaults["list"]["max_attempts"], listing.max_attempts);
    assert_eq!(
        defaults["list"]["temperature_step"],
        listing.temperature_step
    );
    assert_eq!(defaults["list"]["skip_invalid"], listing.skip_invalid);
    let batch: BatchSchedulerOptions = BatchSchedulerOptions::default();
    assert_eq!(
        whole(&defaults["batch"]["max_batch"]),
        batch.max_batch.get()
    );
    assert_eq!(
        defaults["batch"]["max_wait_ms"],
        batch.max_wait.as_secs_f64() * 1000.0
    );
    assert!(
        format!("{:?}", InMemoryGenerationCache::default())
            .contains(&format!("Some({})", defaults["max_entries"]))
    );
    assert_eq!(
        defaults["keep_system"],
        TruncateMessagesOptions::default().keep_system
    );
    assert_eq!(
        defaults["document"],
        json!([
            PDF_MEDIA_TYPE,
            DOCUMENT_MEDIA_TYPES,
            DEFAULT_DOCUMENT_FILENAME
        ])
    );
    let efforts: [Effort; 5] = [
        Effort::Low,
        Effort::Medium,
        Effort::High,
        Effort::Xhigh,
        Effort::Max,
    ];
    assert_eq!(defaults["effort"], json!(efforts));
    assert_eq!(defaults["effort"], json!(efforts.map(Effort::as_str)));
    let stops: [StopReason; 5] = STOPS;
    assert_eq!(defaults["stop"], json!(stops));
    assert_eq!(defaults["stop"], json!(stops.map(StopReason::as_str)));
}

const STOPS: [StopReason; 5] = [
    StopReason::End,
    StopReason::MaxTokens,
    StopReason::Refusal,
    StopReason::ToolUse,
    StopReason::Other,
];

#[cfg(feature = "cache")]
#[test]
fn redis_defaults_match() {
    use tempest_rust_sdk::genai::RedisGenerationCacheOptions;

    let options: RedisGenerationCacheOptions = RedisGenerationCacheOptions::default();
    assert_eq!(
        fixtures()["defaults"]["redis"],
        json!({"namespace": options.namespace, "ttl_seconds": options.ttl_seconds})
    );
}

#[test]
fn configs_validate_and_forward_the_same() {
    let fixture: Value = fixtures();
    for case in list(&fixture["config"]["validated"]) {
        let parsed: Result<GenerationConfig, GenAiError> =
            GenerationConfig::model_validate(&case[0]).map_err(GenAiError::Schema);
        if let Ok(config) = &parsed {
            assert_eq!(Value::Object(config.to_generate_kwargs()), case[2]);
        }
        assert_eq!(outcome(parsed), case[1], "{}", case[0]);
    }
    for case in list(&fixture["config"]["layered"]) {
        let read = |value: &Value| GenerationConfig::model_validate(value).expect("valid");
        let layered: GenerationConfig = read(&case[1]).layered_over(&read(&case[0]));
        assert_eq!(json!(layered), case[2]);
    }
}

#[test]
fn json_schemas_match_pydantic() {
    fn check<T: Schema>(fixture: &Value) {
        let recorded: &Value = &fixture["schemas"][T::schema_name()];
        let drop_enum_docs = |schema: &Value| -> String {
            let mut schema: Value = schema.clone();
            if let Some(color) = schema.pointer_mut("/$defs/Color") {
                color
                    .as_object_mut()
                    .expect("object")
                    .shift_remove("description");
            }
            schema.to_string()
        };
        let read = |index: usize| -> Value {
            serde_json::from_str(text(&recorded[index])).expect("schema")
        };
        let schema: Value = T::model_json_schema();
        assert_eq!(schema.to_string(), drop_enum_docs(&read(0)));
        assert_eq!(
            strict_json_schema(&schema).to_string(),
            drop_enum_docs(&read(1))
        );
    }
    let fixture: Value = fixtures();
    check::<Item>(&fixture);
    check::<Line>(&fixture);
    check::<Invoice>(&fixture);
    check::<Node>(&fixture);
}

#[test]
fn replies_are_read_the_same() {
    let fixture: Value = fixtures();
    let cases: &Vec<Value> = list(&fixture["structured"]);
    assert_eq!(cases.len(), 29);
    for case in cases {
        let reply: &str = text(&case["text"]);
        assert_eq!(
            outcome(parse_structured::<Item>(reply)),
            case["parsed"],
            "{reply}"
        );
        assert_eq!(json!(extract_json_list(reply)), case["list"], "{reply}");
        assert_eq!(json!(extract_json_object(reply)), case["object"], "{reply}");
        assert_eq!(
            outcome(parse_structured_list::<Item>(reply, false)),
            case["items"],
            "{reply}"
        );
        assert_eq!(
            outcome(parse_structured_list::<Item>(reply, true)),
            case["valid_items"],
            "{reply}"
        );
    }
}

struct Scripted {
    replies: Mutex<Vec<String>>,
    configs: Mutex<Vec<GenerationConfig>>,
}

impl SupportsGenerate for Scripted {
    fn generate<'a>(
        &'a self,
        _prompt: &'a str,
        options: GenerationOptions,
    ) -> GenAiFuture<'a, String> {
        Box::pin(async move {
            self.configs
                .lock()
                .expect("lock")
                .push(options.config.unwrap_or_default());
            Ok(self.replies.lock().expect("lock").remove(0))
        })
    }
}

#[tokio::test]
async fn lists_are_generated_the_same() {
    for case in list(&fixtures()["lists"]) {
        let given: &Map<String, Value> = object(&case["options"]);
        let mut options: GenerateStructuredListOptions = GenerateStructuredListOptions::default();
        if let Some(attempts) = given.get("max_attempts") {
            options.max_attempts = u32::try_from(whole(attempts)).expect("u32");
        }
        if let Some(step) = given.get("temperature_step") {
            options.temperature_step = step.as_f64().expect("float");
        }
        if let Some(skip) = given.get("skip_invalid") {
            options.skip_invalid = skip.as_bool().expect("bool");
        }
        if let Some(config) = given.get("config") {
            options.config = Some(GenerationConfig::model_validate(config).expect("config"));
        }
        let backend: Scripted = Scripted {
            replies: Mutex::new(
                list(&case["replies"])
                    .iter()
                    .map(|reply| text(reply).to_owned())
                    .collect(),
            ),
            configs: Mutex::default(),
        };
        let result: Result<Vec<Item>, GenAiError> =
            generate_structured_list(&backend, "p", options).await;
        match result {
            Ok(items) => assert_eq!(json!(items), case["ok"]),
            Err(GenAiError::Format(error)) => {
                assert_eq!(case["format"]["attempts"], error.attempts);
                assert_eq!(case["format"]["last_output"], error.last_output);
                assert!(!format!("{error} {error:?}").contains("xxx"));
            }
            Err(error) => {
                for (key, value) in object(&failure(&error)) {
                    assert_eq!(&case[key], value, "{}", case["name"]);
                }
            }
        }
        let configs = backend.configs.lock().expect("lock");
        let temperatures: Vec<Option<f64>> =
            configs.iter().map(|config| config.temperature).collect();
        let budgets: Vec<Option<i64>> =
            configs.iter().map(|config| config.max_new_tokens).collect();
        assert_eq!(json!(temperatures), case["temperatures"]);
        assert_eq!(json!(budgets), case["budgets"]);
    }
}

#[test]
fn completions_and_parts_match() {
    let fixture: Value = fixtures();
    for case in list(&fixture["completions"]) {
        let stop: StopReason = STOPS
            .into_iter()
            .find(|stop| case["stop"] == stop.as_str())
            .expect("stop reason");
        let built: StructuredCompletion<Item> = build_structured_completion(
            text(&case["text"]).to_owned(),
            BuildStructuredCompletionOptions {
                usage: None,
                stop_reason: stop,
                provider_stop_reason: None,
            },
        );
        assert_eq!(case["ok"], built.ok());
        assert_eq!(case["output"], json!(built.output));
        assert_eq!(case["error"], json!(built.error.as_ref().map(failure)));
        assert!(!format!("{built:?}").contains("sorry"));
    }
    let parts: &Value = &fixture["parts"];
    let named = |filename: &str| DocumentPartOptions {
        filename: Some(filename.to_owned()),
        ..DocumentPartOptions::default()
    };
    let plain: DocumentPartOptions = DocumentPartOptions {
        media_type: "text/plain".to_owned(),
        filename: None,
    };
    let default: DocumentPartOptions = DocumentPartOptions::default();
    assert_eq!(image_part(b"\x89PNG\xff\x00", "image/png"), parts["image"]);
    for (options, name) in [
        (default.clone(), "document"),
        (named("agenda.pdf"), "named"),
        (named(""), "unnamed"),
    ] {
        let part: Value = document_part(b"%PDF-1.7", &options).expect("part");
        assert_eq!(part, parts[name]);
        assert!(is_document_part(&part));
    }
    assert!(!is_document_part(&parts["image"]));
    assert_eq!(outcome(document_part(b"x", &plain)), parts["refused"]);
    assert_eq!(outcome(document_part(b"", &default)), parts["empty"]);
}

#[test]
fn tokens_are_counted_the_same() {
    let fixture: Value = fixtures();
    for case in list(&fixture["usage"]) {
        assert_eq!(json!(TokenUsage::from_payload(Some(&case[0]))), case[1]);
    }
    assert_eq!(TokenUsage::from_payload(None), None);
    for case in list(&fixture["counts"]) {
        assert_eq!(
            count_message_tokens(&messages(&case[0]), &words, DEFAULT_PER_MESSAGE_OVERHEAD),
            whole(&case[1])
        );
    }
    for case in list(&fixture["truncated"]) {
        let history: Vec<ChatMessage> = messages(&case["messages"]);
        let kept: Vec<ChatMessage> = truncate_messages(
            &history,
            whole(&case["budget"]),
            &words,
            TruncateMessagesOptions {
                keep_system: case["keep_system"].as_bool().expect("bool"),
                ..TruncateMessagesOptions::default()
            },
        );
        let expected: Vec<ChatMessage> = list(&case["kept"])
            .iter()
            .map(|index| history[whole(index)].clone())
            .collect();
        assert_eq!(kept, expected, "{case}");
    }
    assert_eq!(count_tokens("a b", &words), 2);
    let mut usage: TokenUsage = TokenUsage {
        input_tokens: 1,
        output_tokens: 2,
        total_tokens: 3,
        cache_hit_tokens: 1,
        cache_write_tokens: u64::MAX,
    };
    usage += usage;
    assert_eq!(
        json!(usage),
        json!({"input_tokens": 2, "output_tokens": 4, "total_tokens": 6,
            "cache_hit_tokens": 2, "cache_write_tokens": u64::MAX})
    );
}

fn check_hosted(error: &HostedApiError, expected: &Value) {
    let class: &str = match error.kind {
        HostedErrorKind::Authentication => "HostedAuthenticationError",
        HostedErrorKind::RateLimit => "HostedRateLimitError",
        HostedErrorKind::Server => "HostedServerError",
        HostedErrorKind::Other => "HostedAPIError",
    };
    assert_eq!(expected["class"], class);
    assert_eq!(expected["provider"], error.provider);
    assert_eq!(expected["status_code"], error.status_code);
    assert_eq!(expected["error_type"], json!(error.error_type));
    assert_eq!(expected["detail"], error.detail);
    assert_eq!(expected["request_id"], json!(error.request_id));
    assert_eq!(expected["retry_after"], json!(error.retry_after));
}

#[test]
fn stream_errors_and_lines_match() {
    let hosted: Value = fixtures()["hosted"].take();
    for case in list(&hosted["stream"]) {
        let error: HostedApiError = stream_error("anthropic", text(&case[0]), "why");
        check_hosted(&error, &case[1]);
        assert_eq!(case[1]["message"], error.to_string());
        assert!(error.mid_stream);
    }
    assert_eq!(hosted["table"], json!(ANTHROPIC_STREAM_ERROR_STATUS));
    for case in list(&hosted["lines"]) {
        assert_eq!(json!(sse_data(text(&case[0]))), case[1], "{}", case[0]);
    }
}

#[cfg(feature = "http")]
#[test]
fn error_replies_match_and_hide_a_raw_body() {
    use axum::http::{HeaderMap, HeaderName, HeaderValue};
    use tempest_rust_sdk::genai::{hosted_error, raise_for_hosted_status};
    use tempest_rust_sdk::http_client::HttpResponse;

    let answer = |status: u16, headers: &Map<String, Value>, body: &str| -> HttpResponse {
        let headers: HeaderMap = headers
            .iter()
            .map(|(name, value)| {
                (
                    HeaderName::from_bytes(name.as_bytes()).expect("name"),
                    HeaderValue::from_str(text(value)).expect("value"),
                )
            })
            .collect();
        HttpResponse {
            status,
            headers,
            content: body.to_owned().into(),
            url: "http://provider.local/v1".parse().expect("url"),
        }
    };
    for case in list(&fixtures()["hosted"]["errors"]) {
        let status: u16 = u16::try_from(whole(&case[1])).expect("status");
        let body: &str = text(&case[3]);
        let error: HostedApiError =
            hosted_error(text(&case[0]), &answer(status, object(&case[2]), body));
        check_hosted(&error, &case[4]);
        assert!(!error.mid_stream);
        if error.detail == body {
            assert!(body.is_empty() || !format!("{error} {error:?}").contains(body));
            assert!(
                text(&case[4]["message"])
                    .starts_with(&format!("{} answered {status}", error.provider))
            );
        } else {
            assert_eq!(case[4]["message"], error.to_string());
        }
    }
    assert!(raise_for_hosted_status("openai", &answer(204, &Map::new(), "")).is_ok());
    assert!(raise_for_hosted_status("openai", &answer(302, &Map::new(), "")).is_err());
}

#[tokio::test]
async fn the_cache_matches() {
    let cache: Value = fixtures()["cache"].take();
    for case in list(&cache["keys"]) {
        let options: &Map<String, Value> = object(&case[3]);
        let identity: Map<String, Value> = options
            .get("identity")
            .map(|identity| object(identity).clone())
            .unwrap_or_default();
        let key: String = make_generation_key(
            text(&case[0]),
            text(&case[1]),
            object(&case[2]),
            options.get("operation").map_or("generate", text),
            &identity,
        );
        assert_eq!(case[4], key);
    }
    for case in list(&cache["determinism"]) {
        assert_eq!(case[1], is_deterministic(object(&case[0])), "{}", case[0]);
    }
    let store: InMemoryGenerationCache = InMemoryGenerationCache::new(NonZeroUsize::new(2));
    assert!(store.is_empty());
    for case in list(&cache["operations"]) {
        let key: &str = text(&case[1]);
        if case[0] == "set" {
            store.set(key, text(&case[2])).await.expect("set");
            assert_eq!(store.len(), whole(&case[4]));
        } else {
            assert_eq!(json!(store.get(key).await.expect("get")), case[2]);
        }
    }
    let memory: InMemoryGenerationCache = InMemoryGenerationCache::default();
    let count: AtomicUsize = AtomicUsize::new(0);
    for case in list(&cache["calls"]) {
        let reply: String = cached_generate(
            Some(&memory),
            "m",
            "p",
            object(&case[0]),
            || async { Ok((count.fetch_add(1, Ordering::SeqCst) + 1).to_string()) },
            CachedGenerateOptions::default(),
        )
        .await
        .expect("reply");
        assert_eq!(case[1], reply, "{}", case[0]);
    }
}

#[tokio::test]
async fn a_failed_generation_is_not_cached() {
    let memory: InMemoryGenerationCache = InMemoryGenerationCache::new(None);
    let params: Map<String, Value> = object(&json!({"temperature": 0})).clone();
    let failed: Result<String, GenAiError> = cached_generate(
        Some(&memory),
        "m",
        "p",
        &params,
        || async { Err(GenAiError::NoJson("x")) },
        CachedGenerateOptions::default(),
    )
    .await;
    assert!(failed.is_err());
    assert!(memory.is_empty());
}

type Batches = Arc<Mutex<Vec<Vec<usize>>>>;

fn recording(
    options: BatchSchedulerOptions,
) -> (BatchScheduler<usize, usize, GenAiError>, Batches) {
    let batches: Batches = Arc::default();
    let seen: Batches = Arc::clone(&batches);
    let scheduler: BatchScheduler<usize, usize, GenAiError> = BatchScheduler::new(
        move |items: Vec<usize>| {
            seen.lock().expect("lock").push(items.clone());
            async move {
                match items[0] {
                    900 => Err(GenAiError::Invalid("refused".to_owned())),
                    901 => Ok(Vec::new()),
                    902 => panic!("handler bug"),
                    _ => Ok(items.iter().map(|item| item * 10).collect()),
                }
            }
        },
        options,
    );
    (scheduler, batches)
}

#[tokio::test(start_paused = true)]
async fn concurrent_items_share_a_batch() {
    let (scheduler, batches) = recording(BatchSchedulerOptions {
        max_batch: NonZeroUsize::new(3).expect("positive"),
        ..BatchSchedulerOptions::default()
    });
    let submit = |item: usize| scheduler.submit(item);
    let answers = tokio::join!(submit(1), submit(2), submit(3), submit(4), submit(5));
    assert_eq!(answers.0.expect("answer"), 10);
    assert_eq!(answers.4.expect("answer"), 50);
    assert_eq!(
        *batches.lock().expect("lock"),
        vec![vec![1, 2, 3], vec![4, 5]]
    );
    let late = async {
        tokio::time::sleep(Duration::from_millis(9)).await;
        scheduler.submit(7).await
    };
    let (first, second) = tokio::join!(submit(6), late);
    assert_eq!(first.expect("answer"), 60);
    assert_eq!(second.expect("answer"), 70);
    assert_eq!(batches.lock().expect("lock").last(), Some(&vec![6, 7]));
}

#[tokio::test(start_paused = true)]
async fn every_caller_is_answered_when_a_batch_fails() {
    let (scheduler, _) = recording(BatchSchedulerOptions {
        max_batch: NonZeroUsize::new(2).expect("positive"),
        ..BatchSchedulerOptions::default()
    });
    let refused = tokio::join!(scheduler.submit(900), scheduler.submit(1));
    for answer in [refused.0, refused.1] {
        assert_eq!(answer.expect_err("fails").to_string(), "refused");
    }
    let short = tokio::join!(scheduler.submit(901), scheduler.submit(1));
    assert_eq!(
        short.0.expect_err("fails").to_string(),
        "handler returned 0 results for 2 items"
    );
    assert!(short.1.is_err());
    let panicked = tokio::join!(
        scheduler.submit(902),
        scheduler.submit(1),
        scheduler.submit(2)
    );
    for answer in [panicked.0, panicked.1, panicked.2] {
        assert!(matches!(answer, Err(BatchError::Cancelled)));
    }
    assert_eq!(scheduler.submit(3).await.expect("still works"), 30);
}

#[tokio::test(start_paused = true)]
async fn closing_waits_for_what_was_submitted() {
    let (scheduler, batches) = recording(BatchSchedulerOptions::default());
    let other: BatchScheduler<usize, usize, GenAiError> = scheduler.clone();
    let pending = tokio::spawn(async move { other.submit(4).await });
    tokio::task::yield_now().await;
    scheduler.aclose().await;
    assert_eq!(batches.lock().expect("lock").len(), 1);
    assert_eq!(pending.await.expect("joined").expect("answer"), 40);
    let refused: BatchError<GenAiError> = scheduler.submit(5).await.expect_err("closed");
    assert_eq!(refused.to_string(), "BatchScheduler is closed");
    scheduler.aclose().await;
}

#[test]
fn messages_round_trip_without_losing_a_key() {
    let original: Value = json!([
        {"role": "system", "content": "s"},
        {"role": "user", "content": [{"type": "text", "text": "a", "cache_control": {"type": "x"}}], "images": ["aGk="]},
        {"role": "assistant", "content": null, "reasoning_content": "r", "tool_calls": [
            {"id": "c1", "type": "function", "function": {"name": "f", "arguments": "{\"a\": 1}"}, "index": 0},
            {"function": {"name": "g", "arguments": {"b": [1, 2]}}},
        ]},
        {"role": "tool", "content": "ok", "tool_call_id": "c1"},
        {"role": "developer", "content": "d", "name": "n"},
    ]);
    let read: Vec<ChatMessage> = messages(&original);
    assert_eq!(json!(read), original);
    assert_eq!(read[1].text(), "a");
    assert_eq!(read[2].content, None);
    assert_eq!(read[4].role, ChatRole::Other("developer".to_owned()));
    assert_eq!(read[4].role.to_string(), "developer");
    assert_eq!(
        read[2].tool_calls[1].arguments.to_json_text(),
        r#"{"b": [1, 2]}"#
    );
    let odd: Vec<ChatMessage> = messages(&json!([
        {"content": 5, "tool_calls": [{"function": null}, {"function": {"name": "f", "arguments": [1]}}]},
    ]));
    assert_eq!(odd[0].role, ChatRole::User);
    assert_eq!(odd[0].content, Some(MessageContent::from("5")));
    assert_eq!(odd[0].tool_calls[0], ToolCall::default());
    assert_eq!(
        odd[0].tool_calls[1],
        ToolCall::new("f", ToolArguments::Text("[1]".to_owned()))
    );
}

#[tokio::test]
async fn streams_end_after_an_error() {
    let mut stream: GenAiStream<ChatStreamEvent> = GenAiStream::from_pieces(vec![
        Ok(ChatStreamEvent::TextDelta("a".to_owned())),
        Err(GenAiError::NoJson("x")),
        Ok(ChatStreamEvent::TextDelta("b".to_owned())),
    ]);
    assert!(matches!(stream.next().await, Some(Ok(_))));
    assert!(matches!(stream.next().await, Some(Err(_))));
    assert!(stream.next().await.is_none());
    let whole: Vec<&str> = GenAiStream::from_pieces(vec![Ok("a"), Ok("b")])
        .collect()
        .await
        .expect("pieces");
    assert_eq!(whole, ["a", "b"]);
}

struct Agent;

impl ChatBackend for Agent {
    fn chat<'a>(
        &'a self,
        _messages: &'a [ChatMessage],
        _options: GenerationOptions,
    ) -> GenAiFuture<'a, String> {
        Box::pin(async { Ok("plain".to_owned()) })
    }

    fn tool_calling(&self) -> Option<&dyn ToolCallingBackend> {
        Some(self)
    }
}

impl ToolCallingBackend for Agent {
    fn chat_with_tools<'a>(
        &'a self,
        _messages: &'a [ChatMessage],
        tools: &'a [Value],
        _options: GenerationOptions,
    ) -> GenAiFuture<'a, ChatMessage> {
        Box::pin(async move {
            let mut turn: ChatMessage = ChatMessage::assistant("");
            turn.tool_calls = tools
                .iter()
                .map(|tool| ToolCall::new(text(&tool["name"]), ToolArguments::default()))
                .collect();
            Ok(turn)
        })
    }
}

impl SupportsEmbed for Agent {
    fn embed<'a>(
        &'a self,
        texts: &'a [String],
        _batch_size: Option<usize>,
    ) -> GenAiFuture<'a, Vec<Vec<f64>>> {
        Box::pin(async move { Ok(texts.iter().map(|_| vec![1.0]).collect()) })
    }
}

#[tokio::test]
async fn one_object_answers_whether_it_calls_tools() {
    let backend: Arc<dyn ChatBackend> = Arc::new(Agent);
    let tools: &dyn ToolCallingBackend = backend.tool_calling().expect("calls tools");
    let turn: ChatMessage = tools
        .chat_with_tools(&[], &[json!({"name": "f"})], GenerationOptions::default())
        .await
        .expect("turn");
    assert_eq!(turn.tool_calls[0].name, "f");
    let texts: [String; 2] = ["a".to_owned(), "b".to_owned()];
    let embedder: &dyn SupportsEmbed = &Agent;
    assert_eq!(
        embedder.embed_query(&texts, None).await.expect("ok").len(),
        2
    );
    assert_eq!(
        embedder
            .embed_passages(&texts, None)
            .await
            .expect("ok")
            .len(),
        2
    );
}

#[test]
fn errors_never_show_the_reply() {
    let error: GenAiError =
        parse_structured::<Item>(r#"{"name": ["the secret reply"]}"#).expect_err("refused");
    let shown: String = format!("{error} {error:?}");
    assert!(shown.contains("name (string_type)"), "{shown}");
    assert!(!shown.contains("secret"), "{shown}");
    let answered: AppError = AppError::from(error);
    assert_eq!(answered.status_code, 500);
    let hosted: GenAiError = stream_error("anthropic", "api_error", "why").into();
    assert_eq!(AppError::from(hosted).status_code, 500);
}

#[cfg(feature = "otel")]
#[tokio::test]
async fn spans_match() {
    use opentelemetry::{Value as OtelValue, global};
    use opentelemetry_sdk::trace::{InMemorySpanExporter, SdkTracerProvider, SpanData};
    use tempest_rust_sdk::genai::GenAiSpan;

    #[derive(Debug)]
    struct ValueError;

    impl std::fmt::Display for ValueError {
        fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            formatter.write_str("boom")
        }
    }

    let exporter: InMemorySpanExporter = InMemorySpanExporter::default();
    let provider: SdkTracerProvider = SdkTracerProvider::builder()
        .with_simple_exporter(exporter.clone())
        .build();
    global::set_tracer_provider(provider);
    let span: GenAiSpan = GenAiSpan::new("chat", "m1");
    let usage: TokenUsage = TokenUsage {
        input_tokens: 12,
        output_tokens: 3,
        ..TokenUsage::default()
    };
    span.run(async {
        span.set_usage(&usage);
        Ok::<(), ValueError>(())
    })
    .await
    .expect("ok");
    GenAiSpan::new("embed", "m2")
        .attribute("gen_ai.request.note", "x")
        .run(async { Ok::<(), ValueError>(()) })
        .await
        .expect("ok");
    let failed: Result<(), ValueError> = GenAiSpan::new("chat", "m3")
        .run(async { Err(ValueError) })
        .await;
    assert!(failed.is_err());
    let fixture: Value = fixtures();
    let spans: Vec<SpanData> = exporter.get_finished_spans().expect("spans");
    assert_eq!(spans.len(), 3);
    for (span, expected) in spans.iter().zip(list(&fixture["spans"])) {
        assert_eq!(expected["name"], span.name.as_ref());
        assert_eq!(expected["scope"], span.instrumentation_scope.name());
        let attributes: Map<String, Value> = span
            .attributes
            .iter()
            .map(|attribute| {
                let value: Value = match &attribute.value {
                    OtelValue::I64(number) => Value::from(*number),
                    other => Value::from(other.as_str()),
                };
                (attribute.key.to_string(), value)
            })
            .collect();
        assert_eq!(Value::Object(attributes), expected["attributes"]);
        match &span.status {
            opentelemetry::trace::Status::Error { description } => {
                assert_eq!(expected["description"], description.as_ref());
                assert_eq!(span.events.len(), 1);
            }
            _ => assert_eq!(expected["status"], "UNSET"),
        }
    }
}
