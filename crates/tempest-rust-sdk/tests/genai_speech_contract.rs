//! Contract tests: the speech backends match Python v1.0.0.
//!
//! `tests/fixtures/genai_speech.json` is recorded by
//! `scripts/python_genai_speech_fixtures.py` against a scripted transport.
//! Here the same replies come from a local server, and the requests it
//! receives must be the ones Python sent, byte for byte, but for the random
//! boundary of a form. Three things differ on purpose: the body of a refusal
//! that is not the documented JSON is not repeated, the `model` of a refused
//! synthesis is the model that was asked for, and the errors of a broken
//! answer do not show it.

#![cfg(all(feature = "genai-hosted", feature = "genai-ollama", feature = "api"))]

use std::num::NonZeroU32;
use std::sync::{Arc, Mutex, PoisonError};

use axum::Router;
use axum::body::{Body, Bytes, to_bytes};
use axum::extract::Request;
use axum::http::Response;
use serde_json::{Map, Value, json};
use tempest_rust_sdk::genai::ollama::{
    OllamaSpeech, OllamaSpeechOptions, OllamaSynthesizeOptions, PCM_MEDIA_TYPE, STREAMED_WAV_SIZE,
    SpeechFormat, fix_streamed_wav_sizes,
};
use tempest_rust_sdk::genai::{
    DEFAULT_SPEECH_MODEL, GenAiError, GenAiStream, LanguageEnum, OpenAiCompatSpeech,
    OpenAiCompatSpeechOptions, OpenAiSynthesizeOptions, OpenAiTranscribeOptions, PcmAligner,
    SPEECH_RESPONSE_FORMAT, STREAM_FORMAT, STREAM_RESPONSE_FORMAT, SpeechTranscriber,
    StreamingSpeechSynthesizer, SynthesizeStreamOptions, TRANSCRIPTION_RESPONSE_FORMAT,
    TranscribeOptions, Transcription,
};
use tempest_rust_sdk::retry::RetryPolicy;

const FIXTURES: &str = include_str!("fixtures/genai_speech.json");
const SENT_HEADERS: [&str; 3] = ["authorization", "content-type", "x-extra"];

fn fixtures() -> Value {
    serde_json::from_str(FIXTURES).expect("fixture is valid JSON")
}

fn list(value: &Value) -> &Vec<Value> {
    value.as_array().expect("array")
}

fn text(value: &Value) -> &str {
    value.as_str().expect("string")
}

fn given(value: &Value) -> Option<String> {
    value.as_str().map(str::to_owned)
}

fn bytes(value: &Value) -> Bytes {
    Bytes::from(text(value).to_owned())
}

/// A server that answers the replies of a case and keeps what it was asked.
struct Server {
    url: String,
    sent: Arc<Mutex<Vec<Value>>>,
}

/// A request as the recorder writes it.
async fn recorded(request: Request) -> Value {
    let (parts, body) = request.into_parts();
    let body: Bytes = to_bytes(body, usize::MAX).await.expect("body");
    let mut body: String = String::from_utf8(body.to_vec()).expect("UTF-8");
    let mut headers: Map<String, Value> = Map::new();
    for name in SENT_HEADERS {
        if let Some(value) = parts.headers.get(name) {
            headers.insert(name.to_owned(), json!(value.to_str().expect("ASCII")));
        }
    }
    let kind: String = given(&headers["content-type"]).expect("a content type");
    if let Some((kind, boundary)) = kind.split_once("boundary=") {
        body = body.replace(boundary, "BOUNDARY");
        headers["content-type"] = json!(format!("{kind}boundary=BOUNDARY"));
    }
    json!([parts.method.as_str(), parts.uri.path(), headers, body])
}

impl Server {
    async fn start(case: &Value) -> Self {
        let replies: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(
            case["replies"]
                .as_array()
                .into_iter()
                .flatten()
                .rev()
                .cloned()
                .collect(),
        ));
        let sent: Arc<Mutex<Vec<Value>>> = Arc::default();
        let kept: Arc<Mutex<Vec<Value>>> = Arc::clone(&sent);
        let app: Router = Router::new().fallback(move |request: Request| {
            let replies: Arc<Mutex<Vec<Value>>> = Arc::clone(&replies);
            let kept: Arc<Mutex<Vec<Value>>> = Arc::clone(&kept);
            async move {
                let request: Value = recorded(request).await;
                kept.lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .push(request);
                let reply: Value = replies
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .pop()
                    .expect("a reply left");
                let status: u16 =
                    u16::try_from(reply["status"].as_u64().expect("status")).expect("status");
                Response::builder()
                    .status(status)
                    .body(Body::from(text(&reply["body"]).to_owned()))
                    .expect("response")
            }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let address = listener.local_addr().expect("address");
        tokio::spawn(async move { axum::serve(listener, app).await });
        Self {
            url: format!("http://{address}/"),
            sent,
        }
    }

    fn sent(&self) -> Value {
        let sent = self.sent.lock().unwrap_or_else(PoisonError::into_inner);
        Value::from(sent.clone())
    }
}

fn policy(case: &Value) -> RetryPolicy {
    let attempts: Option<NonZeroU32> = case["retry"]["max_attempts"]
        .as_u64()
        .and_then(|attempts| u32::try_from(attempts).ok())
        .and_then(NonZeroU32::new);
    let default: RetryPolicy = RetryPolicy::default();
    RetryPolicy {
        max_attempts: attempts.unwrap_or(default.max_attempts),
        backoff_initial_seconds: 0.0,
        retry_on_read_timeout: false,
        ..default
    }
}

fn openai(case: &Value, url: &str) -> OpenAiCompatSpeech {
    let options: &Value = &case["options"];
    let mut built: OpenAiCompatSpeechOptions = OpenAiCompatSpeechOptions {
        base_url: url.to_owned(),
        retry_policy: Some(policy(case)),
        ..OpenAiCompatSpeechOptions::new("whisper-x", "test-key")
    };
    if let Some(model) = given(&options["speech_model"]) {
        built.speech_model = model;
    }
    if let Some(provider) = given(&options["provider"]) {
        built.provider = provider;
    }
    for (name, value) in options["extra_headers"].as_object().into_iter().flatten() {
        built
            .extra_headers
            .push((name.clone(), text(value).to_owned()));
    }
    OpenAiCompatSpeech::new(built).expect("backend")
}

fn seen(heard: &Transcription) -> Value {
    serde_json::to_value(heard).expect("JSON")
}

fn string(audio: impl AsRef<[u8]>) -> Value {
    json!(String::from_utf8(audio.as_ref().to_vec()).expect("UTF-8"))
}

async fn joined(audio: GenAiStream<Bytes>) -> Result<Value, GenAiError> {
    Ok(string(audio.collect().await?.concat()))
}

async fn call_openai(
    backend: &OpenAiCompatSpeech,
    case: &Value,
    audio: &Value,
) -> Result<Value, GenAiError> {
    let kwargs: &Value = &case["kwargs"];
    let clip: Option<Bytes> = given(&case["clip"]).map(Bytes::from);
    match text(&case["call"]) {
        "transcribe" => {
            let options: OpenAiTranscribeOptions = OpenAiTranscribeOptions {
                language: given(&kwargs["language"]),
                prompt: given(&kwargs["prompt"]),
                temperature: kwargs["temperature"].as_f64(),
                filename: given(&case["filename"]),
                with_segments: kwargs["with_segments"].as_bool().unwrap_or(true),
                with_words: kwargs["with_words"].as_bool().unwrap_or(false),
            };
            Ok(seen(&backend.transcribe(bytes(audio), options).await?))
        }
        "synthesize" => {
            let mut options: OpenAiSynthesizeOptions = OpenAiSynthesizeOptions {
                voice: given(&kwargs["voice"]),
                language: given(&kwargs["language"]),
                speaker_wav: clip,
                ..OpenAiSynthesizeOptions::default()
            };
            if let Some(format) = given(&kwargs["response_format"]) {
                options.response_format = format;
            }
            Ok(string(
                backend.synthesize(text(&case["text"]), options).await?,
            ))
        }
        _ => {
            let options: SynthesizeStreamOptions = SynthesizeStreamOptions {
                language: given(&kwargs["language"]),
                speaker: given(&kwargs["voice"]),
                speaker_wav: clip,
            };
            joined(backend.synthesize_stream(text(&case["text"]), options)).await
        }
    }
}

fn format(kwargs: &Value) -> Option<SpeechFormat> {
    given(&kwargs["response_format"]).map(|format| match format.as_str() {
        "wav" => SpeechFormat::Wav,
        _ => SpeechFormat::Pcm,
    })
}

fn ollama(case: &Value, url: &str) -> OllamaSpeech {
    OllamaSpeech::new(OllamaSpeechOptions {
        base_url: url.to_owned(),
        retry_policy: Some(policy(case)),
        ..OllamaSpeechOptions::new("m")
    })
    .expect("backend")
}

async fn call_ollama(
    backend: &OllamaSpeech,
    case: &Value,
    audio: &Value,
) -> Result<Value, GenAiError> {
    let kwargs: &Value = &case["kwargs"];
    let options: OllamaSynthesizeOptions = OllamaSynthesizeOptions {
        voice: given(&kwargs["voice"]),
        language: given(&kwargs["language"]),
        response_format: format(kwargs),
    };
    match text(&case["call"]) {
        "transcribe" => {
            let options: TranscribeOptions = TranscribeOptions {
                language: given(&kwargs["language"]),
                prompt: given(&kwargs["prompt"]),
                temperature: kwargs["temperature"].as_f64(),
                filename: given(&case["filename"]),
            };
            Ok(seen(&backend.transcribe(bytes(audio), options).await?))
        }
        "synthesize" => Ok(string(
            backend.synthesize(text(&case["text"]), options).await?,
        )),
        "stream_speech" => joined(backend.stream_speech(text(&case["text"]), options)).await,
        _ => Ok(json!(backend.voices().await?)),
    }
}

/// What Python recorded for a refusal, with the two differences.
fn refusal_of(case: &Value) -> Value {
    let mut refused: Value = case["failure"]["refused"].clone();
    if case["raw"] == true {
        let (status, _) = text(&refused["message"]).split_once(": ").expect("a body");
        refused["message"] = json!(status.to_owned());
    }
    if case["call"] != "transcribe" && refused["details"]["model"] == "whisper-x" {
        let model: &Value = &case["options"]["speech_model"];
        refused["details"]["model"] = json!(model.as_str().unwrap_or(DEFAULT_SPEECH_MODEL));
    }
    refused
}

fn check(case: &Value, outcome: Result<Value, GenAiError>) {
    let name: &Value = &case["name"];
    let failure: &Value = &case["failure"];
    match outcome {
        Ok(result) => assert_eq!(result, case["result"], "{name}"),
        Err(GenAiError::Refused(error)) => assert_eq!(
            json!({
                "status": error.status_code,
                "code": error.code,
                "message": error.message,
                "details": error.details,
            }),
            refusal_of(case),
            "{name}"
        ),
        Err(GenAiError::Hosted(error)) => assert_eq!(
            json!({
                "status": error.status_code,
                "detail": error.detail,
                "message": error.to_string(),
            }),
            failure["hosted"],
            "{name}"
        ),
        Err(error) if case["broken"] == true => {
            assert!(failure.is_object(), "{name}: {error:?}");
        }
        Err(GenAiError::Ollama(error)) => {
            let python: String = format!("Ollama error for model 'm': {}", error.detail);
            assert_eq!(json!(python), failure["ollama"], "{name}");
        }
        Err(other) => panic!("{name}: {other:?}"),
    }
}

#[test]
fn the_constants_are_the_python_ones() {
    let fixtures: Value = fixtures();
    assert_eq!(
        json!({
            "DEFAULT_SPEECH_MODEL": DEFAULT_SPEECH_MODEL,
            "SPEECH_RESPONSE_FORMAT": SPEECH_RESPONSE_FORMAT,
            "STREAM_FORMAT": STREAM_FORMAT,
            "STREAM_RESPONSE_FORMAT": STREAM_RESPONSE_FORMAT,
            "TRANSCRIPTION_RESPONSE_FORMAT": TRANSCRIPTION_RESPONSE_FORMAT,
            "PCM_MEDIA_TYPE": PCM_MEDIA_TYPE,
            "STREAMED_WAV_SIZE": STREAMED_WAV_SIZE,
        }),
        fixtures["constants"]
    );
    let languages: Vec<Value> = LanguageEnum::MEMBERS
        .iter()
        .map(|member| {
            assert_eq!(LanguageEnum::from_value(member.value()), Some(*member));
            json!([member.to_string(), member.whisper_language()])
        })
        .collect();
    assert_eq!(Value::from(languages), fixtures["languages"]);
}

#[tokio::test]
async fn the_hosted_calls_match_python() {
    let fixtures: Value = fixtures();
    for case in list(&fixtures["openai"]) {
        let server: Server = Server::start(case).await;
        let backend: OpenAiCompatSpeech = openai(case, &server.url);
        let outcome: Result<Value, GenAiError> =
            call_openai(&backend, case, &fixtures["audio"]).await;
        assert_eq!(server.sent(), case["sent"], "{}", case["name"]);
        check(case, outcome);
    }
}

#[tokio::test]
async fn the_daemon_calls_match_python() {
    let fixtures: Value = fixtures();
    for case in list(&fixtures["ollama"]) {
        let server: Server = Server::start(case).await;
        let backend: OllamaSpeech = ollama(case, &server.url);
        let outcome: Result<Value, GenAiError> =
            call_ollama(&backend, case, &fixtures["audio"]).await;
        assert_eq!(server.sent(), case["sent"], "{}", case["name"]);
        check(case, outcome);
    }
}

#[tokio::test]
async fn the_speech_responses_match_python() {
    for case in list(&fixtures()["responses"]) {
        let server: Server = Server::start(case).await;
        let options: OllamaSynthesizeOptions = OllamaSynthesizeOptions {
            voice: given(&case["kwargs"]["voice"]),
            language: None,
            response_format: format(&case["kwargs"]),
        };
        match ollama(case, &server.url)
            .speech_response("a", options)
            .await
        {
            Ok(response) => {
                assert_eq!(response.status(), 200);
                assert_eq!(
                    response.headers()["content-type"],
                    text(&case["content_type"])
                );
                let body: Bytes = to_bytes(response.into_body(), usize::MAX)
                    .await
                    .expect("body");
                assert_eq!(string(body), case["result"], "{}", case["name"]);
            }
            Err(error) => check(case, Err(error)),
        }
    }
}

#[test]
fn the_header_of_a_streamed_wav_is_fixed_as_python_does() {
    for row in list(&fixtures()["wavs"]) {
        let streamed: Vec<u8> = list(&row["streamed"])
            .iter()
            .map(|byte| u8::try_from(byte.as_u64().expect("byte")).expect("byte"))
            .collect();
        let fixed: Bytes = fix_streamed_wav_sizes(Bytes::from(streamed));
        assert_eq!(json!(fixed.to_vec()), row["fixed"]);
    }
}

#[test]
fn a_stream_is_cut_in_whole_samples_as_python_does() {
    for row in list(&fixtures()["aligned"]) {
        let mut aligner: PcmAligner = PcmAligner::default();
        let pieces: Vec<Value> = list(&row["chunks"])
            .iter()
            .map(|chunk| string(aligner.feed(text(chunk).as_bytes())))
            .collect();
        assert_eq!(Value::from(pieces), row["pieces"]);
        assert_eq!(string(aligner.pending().as_slice()), row["pending"]);
    }
}
