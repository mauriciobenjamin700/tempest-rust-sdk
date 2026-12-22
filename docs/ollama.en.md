# Ollama: LLM and embeddings on your machine

Generates text, calls tools, fills structs and creates embeddings on an
[Ollama](https://ollama.com) daemon, over HTTP. It is the port of
`tempest_fastapi_sdk.genai.ollama`, compared byte for byte with Python v1.0.0
in `tests/genai_ollama_contract.rs`.

```toml
[dependencies]
tempest-rust-sdk = { version = "0.1.0", features = ["genai-ollama"] }
```

The daemon downloads, quantizes and unloads the models. There is no `load()`
here: the model only has to be pulled already.

```bash
ollama pull llama3.2
ollama pull nomic-embed-text
```

## Generate text

`OllamaGenerator` implements the traits of `genai`, so a service that takes a
`dyn TextBackend` changes provider without changing code.

```rust
use tempest_rust_sdk::genai::ollama::{OllamaGenerator, OllamaGeneratorOptions};
use tempest_rust_sdk::genai::{
    ChatBackend, ChatMessage, ChatStreamingBackend, GenAiError, GenerationConfig,
    GenerationOptions, SupportsGenerate,
};

# async fn run() -> Result<(), GenAiError> {
let generator = OllamaGenerator::new(OllamaGeneratorOptions::new("llama3.2"))?;

let config = GenerationConfig { max_new_tokens: Some(128), ..GenerationConfig::default() };
let text: String = generator.generate("Explain Pix in one sentence.", config.into()).await?;

let conversation = [
    ChatMessage::system("You answer in English."),
    ChatMessage::user("What is Pix?"),
];
let reply: String = generator.chat(&conversation, GenerationOptions::default()).await?;

let mut pieces = generator.stream_chat(&conversation, GenerationOptions::default());
while let Some(piece) = pieces.next().await {
    print!("{}", piece?);
}
# let _ = (text, reply);
# Ok(())
# }
```

`GenerationConfig` becomes Ollama's `options`: `max_new_tokens` is
`num_predict`, `repetition_penalty` is `repeat_penalty` and `do_sample: false`
is temperature `0`. What only Ollama has (`mirostat`, `num_thread`) goes in
`overrides`.

The request of a stream goes out on the first `next()`. Dropping the stream
closes the connection, and the daemon stops generating.

!!! warning "A stream that ends early is an error"
    The daemon's last line carries `done: true`. If the connection closes without
    it, the stream ends in `OllamaErrorKind::Interrupted`. Python ends as if the
    reply were complete.

## The context window

The daemon reads at most `num_ctx` tokens (4096 by default) and **cuts the rest
without saying so**. Set the window on the generator. To fail instead of
cutting, use `truncate: Some(false)`.

```rust
use std::num::NonZeroU32;

use tempest_rust_sdk::genai::GenAiError;
use tempest_rust_sdk::genai::ollama::{
    KeepAlive, OllamaErrorKind, OllamaGenerator, OllamaGeneratorOptions,
};

let generator = OllamaGenerator::new(OllamaGeneratorOptions {
    num_ctx: NonZeroU32::new(32_768),
    truncate: Some(false),
    keep_alive: Some(KeepAlive::from("10m")),
    ..OllamaGeneratorOptions::new("llama3.2")
})
.unwrap();
assert_eq!(generator.model(), "llama3.2");

fn explain(error: &GenAiError) -> String {
    match error {
        GenAiError::Ollama(ollama) => match ollama.kind {
            OllamaErrorKind::ContextExceeded { prompt_tokens, context_window } => {
                format!("{prompt_tokens:?} tokens do not fit in {context_window:?}")
            }
            OllamaErrorKind::Status(404) => "run ollama pull".to_owned(),
            _ => ollama.to_string(),
        },
        other => other.to_string(),
    }
}
# let _ = explain;
```

Without `truncate: Some(false)`, the daemon's own count gives the cut away: the
SDK logs a warning on the `tempest_rust_sdk::genai::ollama` target with the
model, the tokens and the window.

## Reasoning

`think` turns reasoning on, off, or sets how much of it. It applies to the whole
generator, or to one call through `OllamaCallOptions`, which becomes the
`GenerationOptions` of any trait.

```rust
use tempest_rust_sdk::genai::GenerationOptions;
use tempest_rust_sdk::genai::ollama::{OllamaCallOptions, ThinkLevel};

let options: GenerationOptions = OllamaCallOptions {
    think: Some(ThinkLevel::Low),
    ..OllamaCallOptions::default()
}
.into();
assert_eq!(options.overrides["think"], "low");
```

The reasoning never mixes with the reply. Only `chat_with_tools` returns it, in
`extra["thinking"]`. A model that does not reason answers
`OllamaErrorKind::ThinkingUnsupported`.

## Tools

`chat_with_tools` returns the model's turn with the calls. Run the tool, add the
result to the conversation and ask again. In a stream, the text comes in pieces
and the calls come together, at the end.

```rust
use serde_json::json;
use tempest_rust_sdk::genai::ollama::OllamaGenerator;
use tempest_rust_sdk::genai::{
    ChatMessage, ChatStreamEvent, GenAiError, GenerationOptions, ToolCallingBackend,
    ToolStreamingBackend,
};

# async fn run(generator: OllamaGenerator) -> Result<(), GenAiError> {
let tools = [json!({"type": "function", "function": {
    "name": "clock",
    "description": "Current time.",
    "parameters": {"type": "object", "properties": {}},
}})];
let mut conversation = vec![ChatMessage::user("What time is it?")];

let turn: ChatMessage = generator
    .chat_with_tools(&conversation, &tools, GenerationOptions::default())
    .await?;
let call = turn.tool_calls.first().and_then(|call| call.id.clone());
conversation.push(turn);
conversation.push(ChatMessage::tool("10:00", call));

let mut events =
    generator.stream_chat_with_tools(&conversation, &tools, GenerationOptions::default());
while let Some(event) = events.next().await {
    match event? {
        ChatStreamEvent::TextDelta(text) => print!("{text}"),
        ChatStreamEvent::ToolCalls(calls) => println!("{}", calls.len()),
    }
}
# Ok(())
# }
```

## A struct as the reply

The schema of the struct goes in the `format` field, and the daemon only lets the
model write JSON of that shape. Every field goes as required, even one with a
default: the model cannot skip a field and have the default pass for an answer.

```rust
use tempest_rust_sdk::Schema;
use tempest_rust_sdk::genai::ollama::OllamaGenerator;
use tempest_rust_sdk::genai::{GenAiError, GenerationOptions};

/// An invoice.
#[derive(Schema)]
struct Invoice {
    number: String,
    total_cents: i64,
    note: Option<String>,
}

# async fn run(generator: OllamaGenerator, document: &str) -> Result<(), GenAiError> {
let invoice: Invoice = generator
    .generate_structured(document, Some("Extract the fields."), GenerationOptions::default())
    .await?;
println!("{} {} {:?}", invoice.number, invoice.total_cents, invoice.note);
# Ok(())
# }
```

With a conversation at hand, use `chat_structured`. If the model ignores the
format, the error is `OllamaErrorKind::FormatIgnored`, with the start of the reply
in `content`. Some models do that with `think: Some(ThinkLevel::Off)`.

## Embeddings

```rust
use tempest_rust_sdk::genai::ollama::{OllamaEmbedder, OllamaEmbedderOptions};
use tempest_rust_sdk::genai::{GenAiError, SupportsEmbed};

# async fn run() -> Result<(), GenAiError> {
let embedder = OllamaEmbedder::new(OllamaEmbedderOptions {
    query_prefix: "search_query: ".to_owned(),
    passage_prefix: "search_document: ".to_owned(),
    ..OllamaEmbedderOptions::new("nomic-embed-text")
})?;
let passages = vec!["Pix is instant.".to_owned(), "A boleto clears in a day.".to_owned()];
let vectors: Vec<Vec<f64>> = embedder.embed_passages(&passages, None).await?;
let search: Vec<Vec<f64>> = embedder.embed_query(&["how do I pay?".to_owned()], None).await?;
# let _ = (vectors, search);
# Ok(())
# }
```

Each request takes up to 32 texts; the second argument changes that. `embed` uses
no prefix. Another prefix changes every vector: build the index again.

## Speech

`OllamaSpeech` transcribes and speaks on the same daemon: see
[Speech](genai-speech.md).

## Timeouts and retries

The client retries a connection error and the statuses `429` and `5xx`, but **not**
a read that timed out (`timeout`, 120 s): the daemon aborts the generation when the
client gives up, and a new attempt would start from zero. Pass your own
`retry_policy` to change that, or your own `http_client` to share the connections.

## Different from Python

- An invalid `think` or `truncate` does not compile in `OllamaCallOptions`. In
  `overrides`, it is the same error as Python's.
- `images` outside `generate` is an error. Python sends them among the `options`,
  where the daemon ignores them. In a conversation, the image goes in
  `ChatMessage::extra`.
- The errors are one `OllamaError` with a `kind`, in place of the subclasses. An
  error status is an `OllamaError` too, with the daemon's message.
- A `null` reply is empty text; in Python it is `"None"`.
- Fewer vectors than texts is an error; Python returns the short list.
- There is no `load`, `unload`, `is_loaded` or `aclose`: nothing is loaded here,
  and dropping the generator closes the connections.

## Recap

- `OllamaGenerator` serves every text trait; `OllamaEmbedder` serves
  `SupportsEmbed`.
- Set `num_ctx`, and use `truncate: Some(false)` when cutting the prompt is worse
  than failing.
- `OllamaCallOptions` carries the `think`, `truncate` and `images` of one call.
- `GenAiError::Ollama` says what failed, without showing what the model wrote.
