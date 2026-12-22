//! What a chat turn must not do: show one person's memory to another, read
//! the body of an unknown caller, keep a call nobody reads, remember a turn
//! that did not end, or tell a secret.

#![cfg(all(feature = "api", feature = "sse", feature = "http"))]

mod genai_pipeline_support;

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use axum::Router;
use axum::body::{Body, BodyDataStream};
use axum::http::{Request, Response};
use futures_util::StreamExt;
use genai_pipeline_support::{Kind, Memory, Scripted, post, tools, who};
use serde_json::{Value, json};
use tempest_rust_sdk::genai::rag::SupportsChatMemory;
use tempest_rust_sdk::genai::{
    AiChatPipeline, AiChatPipelineOptions, AiChatRequest, AiChatRouterOptions, AiChatToolError,
    ChatBackend, ChatMessage, ChatStreamingBackend, GenAiError, GenAiFuture, GenAiStream,
    GenerationOptions, ModerationBackend, ModerationResult, RuleModerator, StreamModeration,
    StreamSource, SupportsGenerate, TextBackend, make_ai_chat_router,
};
use tower::ServiceExt;

const STREAM: &str = "/api/ai-chat/chat/stream";
const CHAT: &str = "/api/ai-chat/chat";

/// Counts what is read from a reply and whether it was let go.
#[derive(Default)]
struct Meter {
    read: AtomicUsize,
    dropped: AtomicUsize,
}

/// A model whose reply never ends.
#[derive(Clone)]
struct Endless(Arc<Meter>);

struct Pieces(Arc<Meter>);

impl Drop for Pieces {
    fn drop(&mut self) {
        self.0.dropped.fetch_add(1, Ordering::SeqCst);
    }
}

impl StreamSource<String> for Pieces {
    fn next(&mut self) -> GenAiFuture<'_, Option<String>> {
        Box::pin(async move {
            tokio::task::yield_now().await;
            let count: usize = self.0.read.fetch_add(1, Ordering::SeqCst);
            Ok(Some(format!("p{count} ")))
        })
    }
}

impl SupportsGenerate for Endless {
    fn generate<'a>(&'a self, _: &'a str, _: GenerationOptions) -> GenAiFuture<'a, String> {
        Box::pin(std::future::pending())
    }
}

impl ChatBackend for Endless {
    fn chat<'a>(&'a self, _: &'a [ChatMessage], _: GenerationOptions) -> GenAiFuture<'a, String> {
        Box::pin(std::future::pending())
    }
}

impl TextBackend for Endless {
    fn stream(&self, _: &str, _: GenerationOptions) -> GenAiStream<String> {
        GenAiStream::new(Pieces(Arc::clone(&self.0)))
    }

    fn chat_streaming(&self) -> Option<&dyn ChatStreamingBackend> {
        Some(self)
    }
}

impl ChatStreamingBackend for Endless {
    fn stream_chat(&self, _: &[ChatMessage], _: GenerationOptions) -> GenAiStream<String> {
        GenAiStream::new(Pieces(Arc::clone(&self.0)))
    }
}

fn remembering(generator: Arc<dyn TextBackend>, memory: &Arc<Memory>) -> Router {
    let pipeline: AiChatPipeline = AiChatPipeline::new(
        generator,
        AiChatPipelineOptions {
            memory: Some(Arc::clone(memory) as Arc<dyn SupportsChatMemory>),
            ..AiChatPipelineOptions::default()
        },
    );
    make_ai_chat_router(
        pipeline,
        AiChatRouterOptions {
            current_user_id: Some(who()),
            ..AiChatRouterOptions::default()
        },
    )
    .expect("router")
}

fn asked(user: &str, body: &Value) -> Request<Body> {
    genai_pipeline_support::request_of(&json!([STREAM, {"x-user": user}, body]))
}

#[tokio::test]
async fn a_client_that_leaves_stops_the_model_and_is_not_remembered() {
    let meter: Arc<Meter> = Arc::new(Meter::default());
    let memory: Arc<Memory> = Arc::new(Memory::new(false));
    let router: Router = remembering(Arc::new(Endless(Arc::clone(&meter))), &memory);
    let body: Value = json!({"chat_id": "c1", "content": "Conte"});
    let response: Response<Body> = router
        .oneshot(asked("ana", &body))
        .await
        .expect("infallible");
    assert_eq!(meter.read.load(Ordering::SeqCst), 0);
    let mut frames: BodyDataStream = response.into_body().into_data_stream();
    for count in 0..3 {
        let frame = frames.next().await.expect("frame").expect("read");
        assert_eq!(frame, format!("data: p{count} \n\n"));
    }
    drop(frames);
    assert_eq!(meter.dropped.load(Ordering::SeqCst), 1);
    assert_eq!(meter.read.load(Ordering::SeqCst), 3);
    let kinds: Vec<Value> = memory.calls().iter().map(|call| call[0].clone()).collect();
    assert_eq!(kinds, ["search"]);
}

#[tokio::test]
async fn a_flagged_piece_lets_the_model_go_before_the_answer() {
    let meter: Arc<Meter> = Arc::new(Meter::default());
    let pipeline: AiChatPipeline = AiChatPipeline::new(
        Arc::new(Endless(Arc::clone(&meter))),
        AiChatPipelineOptions {
            moderator: Some(Arc::new(RuleModerator::new(&["p2"]).expect("a block list"))),
            ..AiChatPipelineOptions::default()
        },
    );
    let mut stream: GenAiStream<String> = pipeline.stream(AiChatRequest::new("c1", "Conte"));
    assert_eq!(stream.next().await.expect("piece").expect("read"), "p0 ");
    assert_eq!(stream.next().await.expect("piece").expect("read"), "p1 ");
    let blocked: String = stream.next().await.expect("piece").expect("read");
    assert_eq!(blocked, "Sorry, I can't help with that request.");
    assert_eq!(meter.dropped.load(Ordering::SeqCst), 1);
    assert!(stream.next().await.is_none());
}

#[tokio::test]
async fn who_is_not_known_is_refused_without_reading_the_body() {
    let memory: Arc<Memory> = Arc::new(Memory::new(false));
    let router: Router = remembering(Arc::new(Scripted::new(Kind::Chat, Vec::new())), &memory);
    for path in [CHAT, STREAM] {
        let endless: Body = Body::from_stream(futures_util::stream::pending::<
            Result<&'static str, std::io::Error>,
        >());
        let request: Request<Body> = Request::post(path)
            .header("content-type", "application/json")
            .body(endless)
            .expect("request");
        let response: Response<Body> =
            tokio::time::timeout(Duration::from_secs(5), router.clone().oneshot(request))
                .await
                .expect("answered without the body")
                .expect("infallible");
        assert_eq!(response.status(), 401);
    }
    assert!(memory.calls().is_empty());
}

#[tokio::test]
async fn the_owner_is_the_session_and_never_the_body() {
    let memory: Arc<Memory> = Arc::new(Memory::new(false));
    let script: Vec<Value> = vec![json!({"pieces": ["Oi"]}); 4];
    let router: Router = remembering(Arc::new(Scripted::new(Kind::Chat, script)), &memory);
    let body: Value = json!({"chat_id": "of-bob", "content": "Oi", "user_id": "bob"});
    for path in [CHAT, STREAM] {
        for user in ["ana", "bia"] {
            let before: usize = memory.calls().len();
            let answer = post(&router, &json!([path, {"x-user": user}, body])).await;
            assert_eq!(answer.status, 200);
            let calls: Vec<Value> = memory.calls().split_off(before);
            assert_eq!(calls.len(), 3);
            assert!(calls.iter().all(|call| call[1] == *user), "{calls:?}");
        }
    }
}

/// A moderator that is down.
struct Down;

impl ModerationBackend for Down {
    fn check<'a>(&'a self, _text: &'a str) -> GenAiFuture<'a, ModerationResult> {
        Box::pin(async { Err(GenAiError::Failed("moderation is down".into())) })
    }
}

#[tokio::test]
async fn nothing_goes_unscreened_when_the_moderator_is_down() {
    let backend: Arc<Scripted> = Arc::new(Scripted::new(Kind::Chat, Vec::new()));
    let pipeline: AiChatPipeline = AiChatPipeline::new(
        Arc::clone(&backend) as Arc<dyn TextBackend>,
        AiChatPipelineOptions {
            moderator: Some(Arc::new(Down)),
            stream_moderation: StreamModeration::Buffered,
            ..AiChatPipelineOptions::default()
        },
    );
    assert!(
        pipeline
            .respond(AiChatRequest::new("c1", "Oi"))
            .await
            .is_err()
    );
    let mut stream: GenAiStream<String> = pipeline.stream(AiChatRequest::new("c1", "Oi"));
    assert!(stream.next().await.expect("item").is_err());
    assert!(stream.next().await.is_none());
    assert!(backend.sent().is_empty());
}

#[tokio::test]
async fn a_stream_that_fails_is_cut_without_done() {
    let script: Vec<Value> = vec![
        json!({"pieces": ["Vou ver. "], "calls": [{"function": {"name": "broken", "arguments": {}}}]}),
    ];
    let memory: Arc<Memory> = Arc::new(Memory::new(false));
    let pipeline: AiChatPipeline = AiChatPipeline::new(
        Arc::new(Scripted::new(Kind::ToolsStream, script)),
        AiChatPipelineOptions {
            memory: Some(Arc::clone(&memory) as Arc<dyn SupportsChatMemory>),
            tools: tools(),
            ..AiChatPipelineOptions::default()
        },
    );
    let router: Router = make_ai_chat_router(
        pipeline,
        AiChatRouterOptions {
            current_user_id: Some(who()),
            ..AiChatRouterOptions::default()
        },
    )
    .expect("router");
    let body: Value = json!({"chat_id": "c1", "content": "2+3?"});
    let response: Response<Body> = router
        .oneshot(asked("ana", &body))
        .await
        .expect("infallible");
    assert_eq!(response.status(), 200);
    let mut frames: BodyDataStream = response.into_body().into_data_stream();
    let first = frames.next().await.expect("frame").expect("read");
    assert_eq!(first, "data: Vou ver. \n\n");
    let cut: axum::Error = frames.next().await.expect("item").expect_err("cut");
    assert_eq!(cut.to_string(), "the generation failed");
    assert!(frames.next().await.is_none());
    assert_eq!(memory.calls().len(), 1);
}

#[tokio::test]
async fn a_failed_tool_is_named_and_its_text_is_not() {
    let script: Vec<Value> =
        vec![json!({"calls": [{"function": {"name": "broken", "arguments": {}}}]})];
    let pipeline: AiChatPipeline = AiChatPipeline::new(
        Arc::new(Scripted::new(Kind::Tools, script)),
        AiChatPipelineOptions {
            tools: tools(),
            base_system_prompt: "the private instruction".to_owned(),
            ..AiChatPipelineOptions::default()
        },
    );
    assert!(!format!("{pipeline:?}").contains("private"));
    let error: GenAiError = pipeline
        .respond(AiChatRequest::new("c1", "2+3?"))
        .await
        .expect_err("the tool failed");
    assert_eq!(
        error.to_string(),
        "generation failed: the tool 'broken' failed with RuntimeError"
    );
    assert!(!format!("{error:?}").contains("abc.def"));
    let GenAiError::Failed(source) = error else {
        panic!("another failure");
    };
    let failed: &AiChatToolError = source.downcast_ref().expect("a tool");
    assert_eq!(failed.error.message(), "token abc.def refused");
}
