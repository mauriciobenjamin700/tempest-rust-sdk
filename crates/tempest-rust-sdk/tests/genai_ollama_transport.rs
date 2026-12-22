//! The Ollama backend where Python's scripted transport shows nothing: the
//! connection of a stream, what the options refuse, what an error hides.

#![cfg(all(feature = "genai-ollama", feature = "api"))]

mod ollama_support;

use std::sync::Arc;
use std::time::Duration;

use ollama_support::{Daemon, Warnings, policy};
use serde_json::{Value, json};
use tempest_rust_sdk::exceptions::AppError;
use tempest_rust_sdk::genai::ollama::{
    KeepAlive, OllamaCallOptions, OllamaEmbedder, OllamaEmbedderOptions, OllamaErrorKind,
    OllamaGenerator, OllamaGeneratorOptions, ThinkLevel,
};
use tempest_rust_sdk::genai::{
    ChatBackend, ChatMessage, ChatStreamEvent, ChatStreamingBackend, GenAiError, GenAiStream,
    GenerationConfig, GenerationOptions, SupportsEmbed, SupportsGenerate, TextBackend,
    ToolArguments, ToolCall, ToolCallingBackend, ToolStreamingBackend,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

const PATIENCE: Duration = Duration::from_secs(5);

fn generator(url: &str) -> OllamaGenerator {
    OllamaGenerator::new(OllamaGeneratorOptions {
        base_url: url.to_owned(),
        retry_policy: Some(policy()),
        ..OllamaGeneratorOptions::new("m")
    })
    .expect("generator")
}

/// A listener whose connections the test answers by hand.
async fn listen() -> (TcpListener, String) {
    let listener: TcpListener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let address = listener.local_addr().expect("address");
    (listener, format!("http://{address}"))
}

/// Accept a request and start a chunked reply with `line`.
async fn reply_with(listener: &TcpListener, line: &str) -> TcpStream {
    let (mut socket, _) = listener.accept().await.expect("accept");
    let mut request: Vec<u8> = Vec::new();
    while !request.ends_with(b"}") {
        let mut buffer: [u8; 1024] = [0; 1024];
        let read: usize = socket.read(&mut buffer).await.expect("request");
        request.extend_from_slice(&buffer[..read]);
    }
    let head: &str = "HTTP/1.1 200 OK\r\ntransfer-encoding: chunked\r\n\r\n";
    socket.write_all(head.as_bytes()).await.expect("head");
    write_line(&mut socket, line).await;
    socket
}

async fn write_line(socket: &mut TcpStream, line: &str) {
    let chunk: String = format!("{:x}\r\n{line}\n\r\n", line.len() + 1);
    socket.write_all(chunk.as_bytes()).await.expect("line");
}

async fn first_piece(stream: &mut GenAiStream<String>) -> Option<String> {
    let piece = tokio::time::timeout(PATIENCE, stream.next()).await;
    piece.expect("in time").map(|piece| piece.expect("a piece"))
}

#[tokio::test]
async fn dropping_a_stream_closes_the_connection() {
    let (listener, url) = listen().await;
    let backend: OllamaGenerator = generator(&url);
    let mut stream: GenAiStream<String> = backend.stream("x", GenerationOptions::default());
    let (mut socket, piece) = tokio::join!(
        reply_with(&listener, r#"{"response":"a"}"#),
        first_piece(&mut stream)
    );
    assert_eq!(piece.as_deref(), Some("a"));
    let mut buffer: [u8; 16] = [0; 16];
    let open = tokio::time::timeout(Duration::from_millis(100), socket.read(&mut buffer)).await;
    assert!(open.is_err(), "the connection stays open while it is read");
    drop(stream);
    let closed = tokio::time::timeout(PATIENCE, socket.read(&mut buffer)).await;
    assert!(matches!(closed.expect("closed in time"), Ok(0) | Err(_)));
}

#[tokio::test]
async fn a_connection_cut_in_the_middle_is_an_error() {
    let (listener, url) = listen().await;
    let backend: OllamaGenerator = generator(&url);
    let mut stream: GenAiStream<String> =
        backend.stream_chat(&[ChatMessage::user("x")], GenerationOptions::default());
    let line: &str = r#"{"message":{"content":"a"}}"#;
    let (socket, piece) = tokio::join!(reply_with(&listener, line), first_piece(&mut stream));
    assert_eq!(piece.as_deref(), Some("a"));
    drop(socket);
    let cut = stream.next().await.expect("an error");
    assert!(matches!(cut, Err(GenAiError::Failed(_))), "{cut:?}");
    assert!(stream.next().await.is_none());
}

#[tokio::test]
async fn a_cancelled_next_goes_on_with_the_same_request() {
    let (listener, url) = listen().await;
    let backend: OllamaGenerator = generator(&url);
    let mut stream: GenAiStream<String> = backend.stream("x", GenerationOptions::default());
    let short: Duration = Duration::from_millis(50);
    assert!(tokio::time::timeout(short, stream.next()).await.is_err());
    let (mut socket, piece) = tokio::join!(
        reply_with(&listener, r#"{"response":"a"}"#),
        first_piece(&mut stream)
    );
    assert_eq!(piece.as_deref(), Some("a"));
    assert!(tokio::time::timeout(short, stream.next()).await.is_err());
    write_line(&mut socket, r#"{"response":"b","done":true}"#).await;
    assert_eq!(first_piece(&mut stream).await.as_deref(), Some("b"));
    assert_eq!(first_piece(&mut stream).await, None);
    let again = tokio::time::timeout(short, listener.accept()).await;
    assert!(again.is_err(), "one request");
}

#[tokio::test]
async fn nothing_is_sent_before_the_first_next() {
    let daemon: Daemon = Daemon::answering(&json!({"response": "a", "done": true})).await;
    let stream: GenAiStream<String> =
        generator(&daemon.url).stream("x", GenerationOptions::default());
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(daemon.sent().is_empty());
    assert_eq!(stream.collect().await.expect("pieces"), ["a"]);
    assert_eq!(daemon.sent().len(), 1);
}

#[tokio::test]
async fn the_loaded_window_is_asked_until_it_is_known() {
    let reply: Value = json!({"status": 200, "body": json!({
        "message": {"content": "ok"}, "prompt_eval_count": 2050,
    }).to_string()});
    let listing: Value = json!({"status": 200, "body": json!({
        "models": [{"name": "m", "context_length": 4096}],
    }).to_string()});
    let down: Value = json!({"status": 404});
    let daemon: Daemon = Daemon::start(&json!([reply, down, reply, listing, reply])).await;
    let backend: OllamaGenerator = generator(&daemon.url);
    let warnings: Warnings = Warnings::default();
    let _guard = warnings.capture();
    for expected in [0, 1, 2] {
        backend
            .chat(&[ChatMessage::user("x")], GenerationOptions::default())
            .await
            .expect("answered");
        assert_eq!(warnings.kept().len(), expected);
    }
    let paths: Vec<Value> = daemon.sent().iter().map(|sent| sent[1].clone()).collect();
    let expected: [&str; 5] = ["/api/chat", "/api/ps", "/api/chat", "/api/ps", "/api/chat"];
    assert_eq!(paths, expected);
}

#[tokio::test]
async fn call_options_go_through_a_dyn_backend() {
    let daemon: Daemon = Daemon::answering(&json!({"response": "a"})).await;
    let backend: Arc<dyn TextBackend> = Arc::new(generator(&daemon.url));
    assert!(backend.tool_calling().is_some());
    assert!(backend.chat_streaming().is_some() && backend.tool_streaming().is_some());
    let options: OllamaCallOptions = OllamaCallOptions {
        think: Some(ThinkLevel::Medium),
        truncate: Some(false),
        images: vec!["aGk=".to_owned()],
        ..OllamaCallOptions::from(GenerationConfig {
            top_k: Some(3),
            ..GenerationConfig::default()
        })
    };
    backend.generate("x", options.into()).await.expect("text");
    assert_eq!(
        daemon.sent()[0][3],
        r#"{"model":"m","prompt":"x","stream":false,"options":{"top_k":3},"think":"medium","truncate":false,"images":["aGk="]}"#
    );
}

#[tokio::test]
async fn images_are_refused_where_the_daemon_would_ignore_them() {
    let backend: OllamaGenerator = generator("http://127.0.0.1:9");
    let options = || -> GenerationOptions {
        OllamaCallOptions {
            images: vec!["aGk=".to_owned()],
            ..OllamaCallOptions::default()
        }
        .into()
    };
    let turns: [ChatMessage; 1] = [ChatMessage::user("x")];
    let refused = |error: &GenAiError| matches!(error, GenAiError::Invalid(_));
    assert!(refused(
        &backend.chat(&turns, options()).await.expect_err("chat")
    ));
    let tools = backend.chat_with_tools(&turns, &[], options()).await;
    assert!(refused(&tools.expect_err("tools")));
    let pieces = backend.stream("x", options()).collect().await;
    assert!(refused(&pieces.expect_err("stream")));
    let events: Result<Vec<ChatStreamEvent>, GenAiError> = backend
        .stream_chat_with_tools(&turns, &[], options())
        .collect()
        .await;
    assert!(refused(&events.expect_err("events")));
    let mut bad: GenerationOptions = GenerationOptions::default();
    bad.overrides.insert("images".to_owned(), json!("aGk="));
    assert!(refused(
        &backend.generate("x", bad).await.expect_err("text")
    ));
}

#[tokio::test]
async fn arguments_written_as_text_reach_the_daemon_as_an_object() {
    let daemon: Daemon = Daemon::answering(&json!({"message": {"content": "ok"}})).await;
    let mut turn: ChatMessage = ChatMessage::assistant("");
    for written in [r#"{"tz":"UTC"}"#, "{broken"] {
        turn.tool_calls.push(ToolCall::new(
            "clock",
            ToolArguments::Text(written.to_owned()),
        ));
    }
    generator(&daemon.url)
        .chat(&[turn], GenerationOptions::default())
        .await
        .expect("answered");
    let sent: Value =
        serde_json::from_str(daemon.sent()[0][3].as_str().expect("body")).expect("JSON");
    let calls: &Value = &sent["messages"][0]["tool_calls"];
    assert_eq!(calls[0]["function"]["arguments"], json!({"tz": "UTC"}));
    assert_eq!(calls[1]["function"]["arguments"], "{broken");
}

#[tokio::test]
async fn an_error_does_not_show_what_the_model_wrote() {
    let detail: &str = "error parsing tool call: raw='{\"cpf\": 123', err=unexpected end";
    let daemon: Daemon = Daemon::answering(&json!({ "error": detail })).await;
    let error: GenAiError = generator(&daemon.url)
        .chat(&[ChatMessage::user("x")], GenerationOptions::default())
        .await
        .expect_err("refused");
    assert!(!format!("{error} {error:?}").contains("cpf"));
    let GenAiError::Ollama(ollama) = &error else {
        panic!("{error:?}");
    };
    assert_eq!(ollama.kind, OllamaErrorKind::Daemon);
    assert_eq!(ollama.detail, detail);

    let logged: Warnings = Warnings::default();
    let guard = logged.capture();
    let _: AppError = error.into();
    drop(guard);
    assert_eq!(
        logged.kept(),
        [json!({
            "message": "generation failed", "provider": "ollama", "model": "m", "kind": "Daemon",
        })]
    );
}

#[tokio::test]
async fn a_batch_of_zero_is_refused() {
    let embedder: OllamaEmbedder = OllamaEmbedder::new(OllamaEmbedderOptions {
        base_url: "http://127.0.0.1:9".to_owned(),
        ..OllamaEmbedderOptions::new("m")
    })
    .expect("embedder");
    assert!(
        embedder
            .embed(&[], Some(0))
            .await
            .expect("nothing")
            .is_empty()
    );
    let error: GenAiError = embedder
        .embed(&["x".to_owned()], Some(0))
        .await
        .expect_err("refused");
    assert!(matches!(error, GenAiError::Invalid(_)));
}

#[test]
fn debug_hides_the_address() {
    let options: OllamaGeneratorOptions = OllamaGeneratorOptions {
        base_url: "http://user:hidden@ollama.local".to_owned(),
        keep_alive: Some(KeepAlive::from("5m")),
        ..OllamaGeneratorOptions::new("m")
    };
    let backend: OllamaGenerator = OllamaGenerator::new(options.clone()).expect("generator");
    assert_eq!(backend.model(), "m");
    assert!(!format!("{options:?} {backend:?}").contains("hidden"));
}

#[cfg(feature = "otel")]
#[tokio::test]
async fn spans_follow_python() {
    use opentelemetry_sdk::trace::{InMemorySpanExporter, SdkTracerProvider};

    let exporter: InMemorySpanExporter = InMemorySpanExporter::default();
    let provider: SdkTracerProvider = SdkTracerProvider::builder()
        .with_simple_exporter(exporter.clone())
        .build();
    opentelemetry::global::set_tracer_provider(provider);

    let model: &str = "spans-model";
    let reply: Value = json!({
        "response": "a", "embeddings": [[1]], "prompt_eval_count": 3, "eval_count": 2,
    });
    let failed: Value = json!({"error": "boom"});
    let script: Vec<Value> = [&reply, &failed, &reply]
        .iter()
        .map(|body| json!({"status": 200, "body": body.to_string()}))
        .collect();
    let daemon: Daemon = Daemon::start(&json!(script)).await;
    let backend: OllamaGenerator = OllamaGenerator::new(OllamaGeneratorOptions {
        base_url: daemon.url.clone(),
        num_ctx: std::num::NonZeroU32::new(4096),
        ..OllamaGeneratorOptions::new(model)
    })
    .expect("generator");
    let options: GenerationOptions = GenerationOptions::default();
    backend.generate("x", options.clone()).await.expect("text");
    let turns: [ChatMessage; 1] = [ChatMessage::user("x")];
    backend.chat(&turns, options).await.expect_err("boom");
    let embedder: OllamaEmbedder = OllamaEmbedder::new(OllamaEmbedderOptions {
        base_url: daemon.url.clone(),
        ..OllamaEmbedderOptions::new(model)
    })
    .expect("embedder");
    embedder
        .embed(&["x".to_owned()], None)
        .await
        .expect("vector");

    let spans: Vec<(String, Vec<String>)> = exporter
        .get_finished_spans()
        .expect("spans")
        .into_iter()
        .filter(|span| span.name.ends_with(model))
        .map(|span| {
            let usage: Vec<String> = span
                .attributes
                .iter()
                .filter(|attribute| attribute.key.as_str().starts_with("gen_ai.usage"))
                .map(|attribute| format!("{}={}", attribute.key, attribute.value))
                .collect();
            (span.name.to_string(), usage)
        })
        .collect();
    let counted: Vec<String> = vec![
        "gen_ai.usage.input_tokens=3".to_owned(),
        "gen_ai.usage.output_tokens=2".to_owned(),
    ];
    assert_eq!(
        spans,
        [
            (format!("generate {model}"), counted),
            (format!("chat {model}"), Vec::new()),
            (format!("embed {model}"), Vec::new()),
        ]
    );
}
