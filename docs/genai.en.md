# Generative AI: text, tools and embeddings

Generate text, typed JSON and vectors through Anthropic, OpenAI, Gemini,
DeepSeek or any server that speaks the OpenAI API (vLLM, TGI). It is the port of
`tempest_fastapi_sdk.genai`, compared with Python v1.0.0 in
`tests/genai_contract.rs` and `tests/genai_hosted_contract.rs`.

```toml
[dependencies]
tempest-rust-sdk = { version = "0.1.0", features = ["genai-hosted", "settings"] }
```

The contracts (traits, messages, token accounting, JSON reading, cache,
batching) are always compiled. `genai-hosted` brings the providers, `cache`
brings `RedisGenerationCache` and `otel` exports the spans.

!!! tip "A whole chat"
    Moderation, memory, web, tools and the ready-made routes are in
    [A whole chat](genai-chat.md).

## First generation

`hosted_generator` picks the provider by the model id. Changing provider is
changing the id:

```rust
use tempest_rust_sdk::genai::{
    GenAiError, GenerationConfig, HostedGenerator, HostedGeneratorOptions, SupportsGenerate,
    hosted_generator,
};

async fn summarize(text: &str, api_key: &str) -> Result<String, GenAiError> {
    let generator: HostedGenerator =
        hosted_generator(HostedGeneratorOptions::new("claude-opus-5-5", api_key))?;
    let config = GenerationConfig {
        max_new_tokens: Some(300),
        ..GenerationConfig::default()
    };
    generator.generate(text, config.into()).await
}
```

The id does not tell the provider? Pass `provider` in the options.

## Keys from the settings

`HostedGenAiSettings` reads the key, URL and model of each provider from the
environment, and each `*_kwargs()` becomes the generator's options with
`.into()`. The key never shows in `Debug`, an error or a log.

```rust
use tempest_rust_sdk::genai::{HostedGenerator, hosted_generator};
use tempest_rust_sdk::settings::{BaseAppSettings, HostedGenAiSettings, SettingsSources};

let settings = HostedGenAiSettings::load_from(SettingsSources::new().with_envs([
    ("GOOGLE_API_KEY", "a-key"),
    ("GOOGLE_MODEL", "gemini-pro"),
]))
.unwrap();
let kwargs = settings.hosted_kwargs("gemini-pro", None).unwrap();
let generator: HostedGenerator = hosted_generator(kwargs.into()).unwrap();
assert!(matches!(generator, HostedGenerator::OpenAiCompat(_)));
assert!(!format!("{generator:?}").contains("a-key"));
```

## A reply in pieces

Nothing goes out before the first `next()`. Dropping the stream closes the
connection, and the provider stops generating:

```rust
use tempest_rust_sdk::genai::{ChatMessage, GenAiError, GenAiStream, GenerationOptions, TextBackend};

async fn answer(backend: &dyn TextBackend, question: &str) -> Result<String, GenAiError> {
    let messages = [ChatMessage::system("Be brief."), ChatMessage::user(question)];
    let Some(chat) = backend.chat_streaming() else {
        return backend.chat(&messages, GenerationOptions::default()).await;
    };
    let mut stream: GenAiStream<String> = chat.stream_chat(&messages, GenerationOptions::default());
    let mut reply = String::new();
    while let Some(piece) = stream.next().await {
        reply.push_str(&piece?);
    }
    Ok(reply)
}
```

An error that arrives in the middle of the stream is an `Err`, never a silent
end.

## Typed JSON

`derive(Schema)` generates the struct's JSON Schema, the same as Pydantic's, and
the provider answers in it. `complete_structured` returns the value with why the
model stopped and what it cost; `chat_structured` returns only the value, or the
error.

```rust
use tempest_rust_sdk::Schema;
use tempest_rust_sdk::genai::{
    ChatMessage, CompleteStructuredOptions, Effort, GenAiError, StopReason,
    StructuredCompletionBackend,
};

/// An invoice.
#[derive(Schema)]
struct Invoice {
    #[schema(description = "As printed", min_length = 1)]
    number: String,
    #[schema(gt = 0)]
    total: f64,
}

async fn read_invoice(
    backend: &impl StructuredCompletionBackend,
    text: &str,
) -> Result<Option<Invoice>, GenAiError> {
    let reply = backend
        .complete_structured::<Invoice>(
            &[ChatMessage::user(text)],
            CompleteStructuredOptions {
                effort: Some(Effort::Low),
                ..CompleteStructuredOptions::default()
            },
        )
        .await?;
    match reply.stop_reason {
        StopReason::End => Ok(reply.output),
        _ => Ok(None),
    }
}

assert_eq!(Invoice::model_json_schema()["required"][0], "number");
```

## Tools

An agent holds a `&dyn ChatBackend` and asks it, with `tool_calling()`, whether
it calls tools:

```rust
use serde_json::json;
use tempest_rust_sdk::genai::{ChatBackend, ChatMessage, GenAiError, GenerationOptions};

async fn turn(
    backend: &dyn ChatBackend,
    history: &mut Vec<ChatMessage>,
) -> Result<(), GenAiError> {
    let tools = [json!({
        "type": "function",
        "function": {
            "name": "weather",
            "parameters": {"type": "object", "properties": {"city": {"type": "string"}}}
        }
    })];
    let reply: ChatMessage = match backend.tool_calling() {
        Some(caller) => {
            caller
                .chat_with_tools(history, &tools, GenerationOptions::default())
                .await?
        }
        None => ChatMessage::assistant(backend.chat(history, GenerationOptions::default()).await?),
    };
    history.push(reply);
    Ok(())
}
```

The same conversation and the same tools serve them all: `AnthropicGenerator`
translates both to the Messages API.

## Errors and retries

`429`, `500`, `502`, `503` and `504` (and `529`, on Anthropic) are retried with
backoff before they become an error. A read that ran out of `timeout` is not: the generation was already billed. What is
left is a `GenAiError::Hosted`, with status, type and `retry_after`:

```rust
use tempest_rust_sdk::genai::{GenAiError, HostedErrorKind};

fn retry_in(error: &GenAiError) -> Option<f64> {
    match error {
        GenAiError::Hosted(error) if error.kind == HostedErrorKind::RateLimit => {
            Some(error.retry_after.unwrap_or(1.0))
        }
        _ => None,
    }
}

assert_eq!(retry_in(&GenAiError::Invalid("x".to_owned())), None);
```

!!! note
    The model's reply and the provider's raw body stay out of the error text.
    The `detail` of `HostedApiError` has the body, without the key, for whoever
    investigates.

## Embeddings

```rust
use tempest_rust_sdk::genai::{
    GenAiError, OpenAiCompatEmbedder, OpenAiCompatEmbedderOptions, SupportsEmbed,
};

async fn embed(texts: &[String], api_key: &str) -> Result<Vec<Vec<f64>>, GenAiError> {
    let embedder = OpenAiCompatEmbedder::new(OpenAiCompatEmbedderOptions {
        dimensions: Some(256),
        ..OpenAiCompatEmbedderOptions::new("text-embedding-3-small", api_key)
    })?;
    embedder.embed_passages(texts, None).await
}
```

`query_prefix` and `passage_prefix` serve models trained with one prefix for the
question and another for the document.

## Completion cache

`cached_generate` keeps only a generation that repeats itself: `do_sample` set to
`false` or `temperature` to `0`. Otherwise the model always runs.

```rust
use serde_json::{Map, Value, json};
use tempest_rust_sdk::genai::{
    CachedGenerateOptions, GenAiError, InMemoryGenerationCache, cached_generate,
};

# tokio::runtime::Builder::new_current_thread().build().unwrap().block_on(async {
let cache = InMemoryGenerationCache::default();
let params: Map<String, Value> = Map::from_iter([("do_sample".to_owned(), json!(false))]);
for _ in 0..2 {
    let text: String = cached_generate(
        Some(&cache),
        "claude-opus-5-5",
        "2 + 2?",
        &params,
        || async { Ok::<String, GenAiError>("4".to_owned()) },
        CachedGenerateOptions::default(),
    )
    .await
    .unwrap();
    assert_eq!(text, "4");
}
assert_eq!(cache.len(), 1);
# });
```

## Cost per user and metrics

`generate_with_usage` and `chat_with_usage` return the tokens next to the text.
[Usage and metrics](genai-usage.md) shows how to keep the cost per user and
publish the calls to Prometheus.

## Recap

- `hosted_generator` builds the generator from the model id.
- Ask the backend for the capability: `tool_calling()`, `chat_streaming()`,
  `tool_streaming()`.
- `derive(Schema)` is enough to receive typed JSON.
- Dropping the stream cancels the generation.
