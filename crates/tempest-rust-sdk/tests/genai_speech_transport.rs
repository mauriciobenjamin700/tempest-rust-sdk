//! The speech backends where Python's scripted transport shows nothing: a
//! connection that breaks or is dropped, what is refused before it is sent,
//! what an error hides.

#![cfg(all(
    feature = "genai-hosted",
    feature = "genai-ollama",
    feature = "settings"
))]

mod ollama_support;
#[path = "http/scripted_server.rs"]
mod scripted_server;

use std::sync::Arc;
use std::time::Duration;

use axum::body::{Body, Bytes, to_bytes};
use axum::http::Response;
use axum::response::IntoResponse;
use ollama_support::Warnings;
use scripted_server::{Act, Server};
use serde_json::{Value, json};
use tempest_rust_sdk::exceptions::AppError;
use tempest_rust_sdk::genai::ollama::{
    OllamaSpeech, OllamaSpeechOptions, OllamaSynthesizeOptions, SpeechFormat,
};
use tempest_rust_sdk::genai::{
    GenAiError, GenAiStream, OpenAiCompatSpeech, OpenAiCompatSpeechOptions,
    OpenAiSynthesizeOptions, SpeechSynthesizer, SpeechTranscriber, StreamingSpeechSynthesizer,
    SynthesizeOptions, SynthesizeStreamOptions, TranscribeOptions, Transcription,
};
use tempest_rust_sdk::settings::OpenAiSpeechKwargs;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

const PATIENCE: Duration = Duration::from_secs(5);
const KEY: &str = "sk-very-secret";
const CLIP: Bytes = Bytes::from_static(b"private recording");

fn openai(url: &str) -> OpenAiCompatSpeech {
    OpenAiCompatSpeech::new(OpenAiCompatSpeechOptions {
        base_url: url.to_owned(),
        timeout: 0.3,
        max_upload_bytes: CLIP.len(),
        ..OpenAiCompatSpeechOptions::new("whisper-1", KEY)
    })
    .expect("backend")
}

fn ollama(url: &str) -> OllamaSpeech {
    OllamaSpeech::new(OllamaSpeechOptions {
        base_url: url.to_owned(),
        timeout: 0.3,
        max_upload_bytes: CLIP.len(),
        ..OllamaSpeechOptions::new("m")
    })
    .expect("backend")
}

fn reply(status: u16, body: &str) -> Act {
    Act::Reply {
        reply: json!({"status": status, "body": body}),
        split: usize::MAX,
    }
}

/// The same text spoken in pieces by both backends.
fn streams(url: &str) -> [GenAiStream<Bytes>; 2] {
    [
        openai(url).synthesize_stream("a", SynthesizeStreamOptions::default()),
        ollama(url).stream_speech("a", OllamaSynthesizeOptions::default()),
    ]
}

fn refused(error: GenAiError) -> AppError {
    match error {
        GenAiError::Refused(error) => *error,
        other => panic!("not a refusal: {other:?}"),
    }
}

#[tokio::test]
async fn audio_cut_in_the_middle_is_an_error() {
    let server: Server = Server::start(vec![Act::Cut("abcd".to_owned()); 4]).await;
    for mut audio in streams(&server.url) {
        assert_eq!(
            audio.next().await.expect("a piece").expect("audio"),
            Bytes::from_static(b"abcd")
        );
        let cut = audio.next().await.expect("an error");
        assert!(matches!(cut, Err(GenAiError::Failed(_))), "{cut:?}");
        assert!(audio.next().await.is_none());
    }
    let whole = openai(&server.url)
        .synthesize("a", OpenAiSynthesizeOptions::default())
        .await;
    assert!(matches!(whole, Err(GenAiError::Failed(_))), "{whole:?}");
    let whole = ollama(&server.url)
        .synthesize("a", OllamaSynthesizeOptions::default())
        .await;
    assert!(matches!(whole, Err(GenAiError::Failed(_))), "{whole:?}");
}

#[tokio::test]
async fn audio_that_ends_in_half_a_sample_is_an_error() {
    let server: Server = Server::start(vec![reply(200, "abc")]).await;
    let [mut audio, _] = streams(&server.url);
    let first: Bytes = audio.next().await.expect("a piece").expect("audio");
    assert_eq!(first, Bytes::from_static(b"ab"));
    let error: GenAiError = audio.next().await.expect("an error").expect_err("cut");
    assert_eq!(
        error.to_string(),
        "generation failed: the audio ended in the middle of a sample"
    );
}

#[tokio::test]
async fn every_piece_holds_whole_samples() {
    let case: Value = json!({"replies": [{"status": 200, "body": "abcdefgh"}]});
    let server: Server = Server::replies(&case, 1).await;
    let [audio, _] = streams(&server.url);
    let pieces: Vec<Bytes> = audio.collect().await.expect("audio");
    assert!(
        pieces.iter().all(|piece| piece.len() % 2 == 0),
        "{pieces:?}"
    );
    assert_eq!(pieces.concat(), b"abcdefgh");
}

#[tokio::test]
async fn dropping_the_audio_closes_the_connection() {
    let mut server: Server = Server::start(vec![Act::Hold("abcd".to_owned()); 3]).await;
    for mut audio in streams(&server.url) {
        audio.next().await.expect("a piece").expect("audio");
        assert!(server.left.try_recv().is_err(), "open while it is read");
        drop(audio);
        let left = tokio::time::timeout(PATIENCE, server.left.recv()).await;
        assert_eq!(left.expect("closed in time"), Some(()));
    }
    let response: Response<Body> = ollama(&server.url)
        .speech_response("a", OllamaSynthesizeOptions::default())
        .await
        .expect("a response");
    drop(response);
    let left = tokio::time::timeout(PATIENCE, server.left.recv()).await;
    assert_eq!(left.expect("closed in time"), Some(()));
}

#[tokio::test]
async fn a_response_whose_audio_fails_is_cut_and_logged() {
    let logged: Warnings = Warnings::default();
    let _guard = logged.capture();
    let server: Server = Server::start(vec![Act::Cut("abcd".to_owned())]).await;
    let response: Response<Body> = ollama(&server.url)
        .speech_response("a", OllamaSynthesizeOptions::default())
        .await
        .expect("a response");
    let error = to_bytes(response.into_body(), usize::MAX)
        .await
        .expect_err("cut");
    assert_eq!(error.to_string(), "the synthesis failed");
    assert_eq!(logged.kept().len(), 1, "{:?}", logged.kept());
}

#[tokio::test]
async fn a_read_that_timed_out_is_not_sent_again() {
    let server: Server = Server::start(vec![Act::Hang; 8]).await;
    let hosted: OpenAiCompatSpeech = openai(&server.url);
    let daemon: OllamaSpeech = ollama(&server.url);
    let none: TranscribeOptions = TranscribeOptions::default();
    let failures: [Option<GenAiError>; 6] = [
        hosted.transcribe(CLIP, none.clone()).await.err(),
        hosted
            .synthesize("a", OpenAiSynthesizeOptions::default())
            .await
            .err(),
        daemon.transcribe(CLIP, none).await.err(),
        daemon
            .synthesize("a", OllamaSynthesizeOptions::default())
            .await
            .err(),
        streams(&server.url)[0].next().await.and_then(Result::err),
        streams(&server.url)[1].next().await.and_then(Result::err),
    ];
    for error in failures {
        let error: GenAiError = error.expect("a timeout");
        assert_eq!(error.to_string(), "generation failed: read timed out");
    }
    assert_eq!(server.sent().len(), 6);
}

#[tokio::test]
async fn what_is_too_large_is_never_sent() {
    let server: Server = Server::start(Vec::new()).await;
    let large: Bytes = Bytes::from(vec![0; CLIP.len() + 1]);
    let hosted: OpenAiCompatSpeech = openai(&server.url);
    let none: TranscribeOptions = TranscribeOptions::default();
    let cloning: SynthesizeStreamOptions = SynthesizeStreamOptions {
        speaker_wav: Some(large.clone()),
        ..SynthesizeStreamOptions::default()
    };
    let failures: [Option<GenAiError>; 4] = [
        hosted.transcribe(large.clone(), none.clone()).await.err(),
        ollama(&server.url)
            .transcribe(large.clone(), none)
            .await
            .err(),
        hosted
            .synthesize(
                "a",
                OpenAiSynthesizeOptions {
                    speaker_wav: Some(large),
                    ..OpenAiSynthesizeOptions::default()
                },
            )
            .await
            .err(),
        hosted
            .synthesize_stream("a", cloning)
            .next()
            .await
            .and_then(Result::err),
    ];
    for error in failures {
        let error: AppError = refused(error.expect("a refusal"));
        assert_eq!(
            error.envelope(),
            r#"{"detail":"audio is larger than 17 bytes","code":"FILE_TOO_LARGE","details":{"max_bytes":17}}"#
        );
        assert_eq!(error.status_code, 413);
    }
    assert!(server.sent().is_empty());
}

#[tokio::test]
async fn the_folder_of_a_file_is_not_sent() {
    let server: Server = Server::start(vec![reply(200, "{}"), reply(200, "{}")]).await;
    let options: TranscribeOptions = TranscribeOptions {
        filename: Some("/home/ana/clientes/ligação\"\r\nX-Evil: 1.wav".to_owned()),
        ..TranscribeOptions::default()
    };
    openai(&server.url)
        .transcribe(CLIP, options.clone())
        .await
        .expect("a transcript");
    ollama(&server.url)
        .transcribe(CLIP, options)
        .await
        .expect("a transcript");
    for request in server.sent() {
        let body: &str = request[3].as_str().expect("body");
        assert!(
            body.contains(r#"name="file"; filename="ligação%22%0D%0AX-Evil: 1.wav""#),
            "{body}"
        );
        assert!(!body.contains("clientes") && !body.contains("\r\nX-Evil"));
    }
}

#[tokio::test]
async fn an_error_shows_neither_the_key_nor_the_audio() {
    let logged: Warnings = Warnings::default();
    let _guard = logged.capture();
    let echo: String = format!(r#"{{"error":{{"message":"bad {KEY}","code":"{KEY}"}}}}"#);
    let page: String = format!("<p>private recording {KEY}</p>");
    let transcript: &str = r#""private recording""#;
    let acts: Vec<Act> = [
        reply(400, &echo),
        reply(413, &echo),
        reply(401, &echo),
        reply(400, &page),
        reply(401, &page),
        reply(200, transcript),
        reply(200, "private recording"),
        Act::Cut("private recording".to_owned()),
    ]
    .to_vec();
    let count: usize = acts.len();
    let server: Server = Server::start([acts.clone(), acts].concat()).await;
    let backends: [Box<dyn SpeechTranscriber>; 2] =
        [Box::new(openai(&server.url)), Box::new(ollama(&server.url))];
    let mut shown: Vec<String> = vec![
        format!("{:?}", openai(&server.url)),
        format!("{:?}", ollama(&server.url)),
        format!(
            "{:?}",
            OpenAiSynthesizeOptions {
                speaker_wav: Some(CLIP),
                ..OpenAiSynthesizeOptions::default()
            }
        ),
        format!(
            "{:?}",
            SynthesizeStreamOptions {
                speaker_wav: Some(CLIP),
                ..SynthesizeStreamOptions::default()
            }
        ),
    ];
    let mut daemon: Vec<String> = Vec::new();
    for (index, backend) in backends.iter().enumerate() {
        for _ in 0..count {
            let error: GenAiError = backend
                .transcribe(CLIP, TranscribeOptions::default())
                .await
                .expect_err("a failure");
            let kept: &mut Vec<String> = if index == 0 { &mut shown } else { &mut daemon };
            kept.push(format!("{error} {error:?}"));
            let body: Bytes = to_bytes(error.into_response().into_body(), usize::MAX)
                .await
                .expect("body");
            kept.push(String::from_utf8_lossy(&body).into_owned());
        }
    }
    shown.push(json!(logged.kept()).to_string());
    for text in &shown {
        assert!(!text.contains(KEY), "{text}");
    }
    for text in shown.iter().chain(&daemon) {
        assert!(!text.contains("private"), "{text}");
        assert!(!text.contains("112, 114"), "{text}");
    }
    assert_eq!(server.sent().len(), 2 * count);
}

#[tokio::test]
async fn a_refusal_keeps_its_status_and_the_rest_is_a_500() {
    let refusal: &str = r#"{"error":{"message":"no such voice"}}"#;
    let server: Server = Server::start(vec![
        reply(400, refusal),
        reply(404, refusal),
        reply(302, ""),
    ])
    .await;
    let voice: Arc<dyn SpeechSynthesizer> = Arc::new(ollama(&server.url));
    let options: SynthesizeOptions = SynthesizeOptions {
        speaker: Some("x".to_owned()),
        language: None,
    };
    let mut answers: Vec<(u16, Value)> = Vec::new();
    for _ in 0..3 {
        let error: GenAiError = voice
            .synthesize("a", options.clone())
            .await
            .expect_err("a failure");
        let response = error.into_response();
        let status: u16 = response.status().as_u16();
        let body: Bytes = to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("body");
        let body: Value = serde_json::from_slice(&body).expect("JSON");
        answers.push((status, body["detail"].clone()));
    }
    let internal: (u16, Value) = (500, json!("Internal server error"));
    assert_eq!(
        answers,
        [(422, json!("no such voice")), internal.clone(), internal]
    );
    assert!(
        server.sent()[0][3]
            .as_str()
            .expect("body")
            .contains(r#""voice":"x""#)
    );
}

/// Answer one request with `audio`, whose length is not declared.
async fn speak(listener: TcpListener, audio: &'static [u8]) {
    let (mut socket, _) = listener.accept().await.expect("accept");
    let mut request: Vec<u8> = Vec::new();
    while !request.ends_with(b"}") {
        let mut buffer: [u8; 1024] = [0; 1024];
        let read: usize = socket.read(&mut buffer).await.expect("request");
        request.extend_from_slice(&buffer[..read]);
    }
    let head: &[u8] = b"HTTP/1.1 200 OK\r\nconnection: close\r\n\r\n";
    socket
        .write_all(&[head, audio].concat())
        .await
        .expect("answer");
}

#[tokio::test]
async fn only_a_whole_wav_gets_its_sizes() {
    const STREAMED: &[u8] = b"RIFF\xff\xff\xff\xffWAVEdata\xff\xff\xff\xff\x01\x02";
    const FIXED: &[u8] = b"RIFF\x0e\0\0\0WAVEdata\x02\0\0\0\x01\x02";
    for (format, expected) in [(SpeechFormat::Wav, FIXED), (SpeechFormat::Pcm, STREAMED)] {
        let listener: TcpListener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let url: String = format!("http://{}", listener.local_addr().expect("address"));
        let backend: OllamaSpeech = ollama(&url);
        let options: OllamaSynthesizeOptions = OllamaSynthesizeOptions {
            response_format: Some(format),
            ..OllamaSynthesizeOptions::default()
        };
        let (audio, ()) = tokio::join!(backend.synthesize("a", options), speak(listener, STREAMED));
        assert_eq!(audio.expect("audio").as_ref(), expected);
    }
}

#[tokio::test]
async fn the_settings_configure_the_backend() {
    let server: Server = Server::start(vec![reply(401, "{}")]).await;
    let options: OpenAiCompatSpeechOptions = OpenAiSpeechKwargs {
        model: "whisper-1".to_owned(),
        api_key: KEY.to_owned(),
        base_url: server.url.clone(),
        provider: "openai".to_owned(),
    }
    .into();
    let backend: OpenAiCompatSpeech = OpenAiCompatSpeech::new(options).expect("backend");
    assert_eq!(
        (backend.model(), backend.speech_model()),
        ("whisper-1", "default")
    );
    let heard: Result<Transcription, GenAiError> =
        backend.transcribe(CLIP, TranscribeOptions::default()).await;
    let error: GenAiError = heard.expect_err("a refusal");
    assert_eq!(error.to_string(), "openai answered 401");
    assert_eq!(
        server.sent()[0][2]["authorization"],
        json!(format!("Bearer {KEY}"))
    );
    let empty = OpenAiCompatSpeech::new(OpenAiCompatSpeechOptions::new("m", ""));
    assert!(matches!(empty, Err(GenAiError::Invalid(_))));
}
