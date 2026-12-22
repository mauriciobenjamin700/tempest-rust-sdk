# A whole chat: pipeline and routes

A product chat does more than call the model: it screens the message, remembers what
the person said before, searches the web, runs tools, answers in pieces and keeps the
turn. `AiChatPipeline` does all of it in one object, over any
[`genai` backend](genai.md). Two functions take it to HTTP: `make_ai_chat_router`,
for the whole chat, and `make_genai_router`, for the bare model.

It is the port of `genai.pipeline` and of the text part of `genai.router`, compared
with Python v1.0.0 in `tests/genai_pipeline_contract.rs`.

```toml
[dependencies]
tempest-rust-sdk = { version = "0.1.0", features = ["genai-hosted", "http", "postgres", "sse"] }
```

The pipeline needs no feature. The routes need `api` (on by default) and `sse`; the web
search, `http`; the ready-made memory (`PgChatMemory`), `db`. The examples use the
[fakes](testing-fakes.md) of the `testing` feature.

## First answer

Give it a backend and turn on only what you want. What you leave out does not happen:

```rust
use std::sync::Arc;

use tempest_rust_sdk::genai::{
    AiChatPipeline, AiChatPipelineOptions, AiChatRequest, RuleModerator, TextBackend,
};
use tempest_rust_sdk::testing::fakes::FakeTextBackend;

# tokio::runtime::Runtime::new().unwrap().block_on(async {
let fake = FakeTextBackend::default();
fake.queue(["Hello! How can I help?"]);
let generator: Arc<dyn TextBackend> = Arc::new(fake);

let pipeline = AiChatPipeline::new(
    generator,
    AiChatPipelineOptions {
        base_system_prompt: "Answer in one sentence.".to_owned(),
        moderator: Some(Arc::new(RuleModerator::new(&["password"]).unwrap())),
        blocked_message: "I can't help with that.".to_owned(),
        ..AiChatPipelineOptions::default()
    },
);

let answer = pipeline.respond(AiChatRequest::new("chat-1", "Hi")).await.unwrap();
assert_eq!(answer.reply, "Hello! How can I help?");

let answer = pipeline.respond(AiChatRequest::new("chat-1", "What is the password of the safe?")).await.unwrap();
assert_eq!(answer.reply, "I can't help with that.");
# });
```

The order is fixed:

1. The message **and the history** go through the moderator, before anything else reads them.
2. Memory and web enter the `system` turn, after your instruction.
3. The model answers, calling tools on the way.
4. The reply goes through the moderator.
5. The turn goes to the memory.

A blocked turn, a turn that failed and an abandoned stream are not remembered. If the
moderator is down the turn fails: nothing goes out unscreened.

!!! info "You keep the messages"
    The pipeline has no table of conversations. Send the earlier turns in `history`,
    and store the reply wherever you like.

## Tools

A `Tool` is a name, a description, the JSON Schema of its arguments and the function to run:

```rust
use serde_json::{Map, Value, json};
use tempest_rust_sdk::genai::{AiChatPipelineOptions, Tool};

let clock = Tool::new(
    "clock",
    "The time now.",
    json!({"type": "object", "properties": {}}),
    |_arguments: Map<String, Value>| async move { Ok("10:00".to_owned()) },
);
let options = AiChatPipelineOptions {
    tools: vec![clock],
    max_tool_iterations: 3,
    ..AiChatPipelineOptions::default()
};
assert_eq!(options.tools[0].name, "clock");
```

The result goes back to the model, which may answer or call another one, up to
`max_tool_iterations` times. An unknown name or invalid arguments go back as text
too, so the model can correct itself. A tool that returns `Err` ends the turn with
`AiChatToolError`: the log shows the type of the failure and never its message, which
may carry a secret. If the model should read the error, return `Ok` with a text.

A small model sometimes writes the call as JSON in its reply. It runs all the same;
`parse_text_tool_calls: false` turns that off.

Need a budget, recorded steps or permissions per tool? Use an [agent](agents.md).

## Memory and web

Memory belongs to each person. The web is searched only when the turn asks for it:

```rust
use std::sync::Arc;

use tempest_rust_sdk::genai::rag::{PgChatMemory, WebSearch};
use tempest_rust_sdk::genai::{AiChatPipeline, AiChatPipelineOptions, AiChatRequest, TextBackend};

fn assistant(
    generator: Arc<dyn TextBackend>,
    memory: PgChatMemory,
    web_search: WebSearch,
) -> AiChatPipeline {
    AiChatPipeline::new(
        generator,
        AiChatPipelineOptions {
            memory: Some(Arc::new(memory)),
            web_search: Some(web_search),
            ..AiChatPipelineOptions::default()
        },
    )
}

fn turn(user_id: String) -> AiChatRequest {
    AiChatRequest {
        user_id: Some(user_id),
        use_web_search: true,
        ..AiChatRequest::new("chat-1", "Will it rain tomorrow?")
    }
}
```

The memory search reads only what belongs to `user_id`, and leaves out the open chat,
which is already in `history`. Without a `user_id` the memory is neither read nor
written.

!!! danger "`user_id` comes from the session"
    Never from the body of the request: whoever picks the id reads other people's
    memory. `make_ai_chat_router` does this for you, and its body has no such field.

Another memory? Implement `SupportsChatMemory`, with `search` and `index`. When
`index` fails, the failure is logged and the person gets the answer.

## Reply in pieces

`stream` takes the same request:

```rust
use tempest_rust_sdk::genai::{AiChatPipeline, AiChatRequest, GenAiError};

async fn print(pipeline: &AiChatPipeline, question: &str) -> Result<(), GenAiError> {
    let mut pieces = pipeline.stream(AiChatRequest::new("chat-1", question));
    while let Some(piece) = pieces.next().await {
        print!("{}", piece?);
    }
    Ok(())
}
```

Nothing starts before the first `next()`. Dropping the stream drops the call to the
model.

With a moderator, choose in `stream_moderation`:

| Value | What happens | Price |
| --- | --- | --- |
| `Incremental` (default) | each piece waits for the text up to it to be screened | what came before the forbidden part is already out |
| `Buffered` | the reply is screened whole and goes out at once | the person waits until the end |

## Routes of the chat

`current_user_id` says who is talking:

```rust
use std::sync::Arc;

use axum::Router;
use axum::http::request::Parts;
use tempest_rust_sdk::AppError;
use tempest_rust_sdk::exceptions::UnauthorizedException;
use tempest_rust_sdk::genai::{
    AiChatCaller, AiChatPipeline, AiChatRouterOptions, GenAiError, make_ai_chat_router,
};

fn current_user(parts: &Parts) -> Result<Option<String>, AppError> {
    let user = parts.extensions.get::<String>().cloned();
    user.map(Some).ok_or_else(|| UnauthorizedException::default().into())
}

fn routes(pipeline: AiChatPipeline) -> Result<Router, GenAiError> {
    let caller: AiChatCaller =
        Arc::new(|parts: &Parts| Box::pin(std::future::ready(current_user(parts))));
    make_ai_chat_router(
        pipeline,
        AiChatRouterOptions {
            current_user_id: Some(caller),
            ..AiChatRouterOptions::default()
        },
    )
}
```

| Route | Answer |
| --- | --- |
| `POST /api/ai-chat/chat` | `reply`, `sources`, `memory_hits`, `tool_calls_made` and `audio_base64` |
| `POST /api/ai-chat/chat/stream` | SSE: one event per piece and a closing `done` |

- Whoever is not recognized gets your error answer **before the body is read**.
- `Ok(None)` is a visitor: they can chat, and have no memory.
- A pipeline with a memory and no `current_user_id` is refused when it is mounted.
- The `history` of the body takes only `user` and `assistant`: the instruction is yours.
- The body goes up to 2 MB, axum's default. For larger images, put a
  `DefaultBodyLimit` on the route.

!!! warning "Without `done`, the answer is incomplete"
    The 200 is already sent when the model fails halfway. The failure is logged and the
    connection is cut. In the client, treat a stream without `done` as an error.

Every turn costs money: put a [rate limit](rate-limit.md) in front.

## Routes of the model

`make_genai_router` exposes the bare backends. Each one brings its routes:

```rust
use std::num::NonZeroUsize;
use std::sync::Arc;

use axum::Router;
use tempest_rust_sdk::genai::{
    GenAiError, GenAiRequestLimits, GenAiRouterOptions, SupportsEmbed, TextBackend,
    make_genai_router,
};

fn routes(
    generator: Arc<dyn TextBackend>,
    embedder: Arc<dyn SupportsEmbed>,
) -> Result<Router, GenAiError> {
    make_genai_router(GenAiRouterOptions {
        text_generator: Some(generator),
        embedder: Some(embedder),
        limits: GenAiRequestLimits {
            max_new_tokens: NonZeroUsize::new(1024).expect("above zero"),
            ..GenAiRequestLimits::default()
        },
        ..GenAiRouterOptions::default()
    })
}
```

| Backend | Routes under `/api/genai` |
| --- | --- |
| `text_generator` | `POST /generate`, `POST /generate/stream` (SSE), `POST /chat` |
| `embedder` | `POST /embed` |
| `retriever` | `POST /rag` |
| `text_to_speech` | `POST /tts` ([Speech](genai-speech.md)) |
| `speech_to_text` (feature `storage`) | `POST /transcribe` ([Speech](genai-speech.md)) |

`GenAiRequestLimits` stops the request before the model runs, with a `422` and the
field in `details`: 32000 characters, 100 messages, 4096 reply tokens, 256 texts,
`top_k` 50 and 5000 characters of speech. The audio of `/transcribe` goes up to 25 MiB,
with a `413`.

!!! danger "This router knows no users"
    Anyone who reaches it spends your money, and on `/chat` writes even the `system`
    turn. Mount it behind a layer that authenticates.

## What differs from Python

- A tool turn carries the `tool_call_id` of its call. Python v1.0.0 does not send it,
  and the OpenAI API refuses the conversation.
- The web is searched once per turn instead of twice: the context and `sources` come
  from the same search.
- When the client goes away during `/chat`, the turn is cancelled. Python finishes it
  and writes it to the memory.
- A tool that fails is always a `500`. In Python an `AppException` of the tool becomes
  the answer.
- The image and generated audio routes stay out, and so does the inventory of local
  models. The `speak` of the chat exists, with your `SpeechSynthesizer`
  ([Speech](genai-speech.md) has two).

## Recap

- `AiChatPipeline` does a whole turn: screening, memory, web, tools, reply.
- `respond` returns everything; `stream` returns pieces, and dropping it cancels.
- The owner of the memory comes from `current_user_id`, resolved before the body.
- `make_genai_router` exposes the bare model, with limits and no authentication.
