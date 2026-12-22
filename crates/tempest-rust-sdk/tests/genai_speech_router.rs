//! `/transcribe` and `/tts` of `make_genai_router`: what they answer to the
//! raw requests Python v1.0.0 was sent
//! (`scripts/python_genai_speech_fixtures.py`), and when they stop reading.

#![cfg(all(feature = "api", feature = "sse", feature = "storage"))]

use std::convert::Infallible;
use std::num::NonZeroUsize;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use axum::Router;
use axum::body::{Body, Bytes, to_bytes};
use axum::extract::DefaultBodyLimit;
use axum::http::Request;
use futures_util::StreamExt;
use serde_json::{Value, json};
use tempest_rust_sdk::api::{ExceptionHandlerOptions, register_exception_handlers};
use tempest_rust_sdk::exceptions::ValidationException;
use tempest_rust_sdk::genai::{
    GenAiError, GenAiFuture, GenAiRequestLimits, GenAiRouterOptions, SpeechSynthesizer,
    SpeechTranscriber, SynthesizeOptions, TranscribeOptions, Transcription, TranscriptionSegment,
    TranscriptionWord, make_genai_router,
};
use tower::ServiceExt;

const FIXTURES: &str = include_str!("fixtures/genai_speech.json");
const FORM: &str = "multipart/form-data; boundary=B";

/// Hears and says what a script tells it, and keeps what it was asked.
#[derive(Default)]
struct Speech {
    calls: Mutex<Vec<Value>>,
    names: Mutex<Vec<Option<String>>>,
}

fn refusal(message: &str, details: &Value) -> GenAiError {
    GenAiError::Refused(Box::new(
        ValidationException {
            message: Some(message.to_owned()),
            details: serde_json::from_value(details.clone()).expect("details"),
            ..ValidationException::default()
        }
        .into(),
    ))
}

impl Speech {
    fn keep(&self, call: Value) {
        self.calls
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(call);
    }

    fn take(&self) -> Vec<Value> {
        std::mem::take(&mut self.calls.lock().unwrap_or_else(PoisonError::into_inner))
    }
}

impl SpeechTranscriber for Speech {
    fn transcribe(
        &self,
        audio: Bytes,
        options: TranscribeOptions,
    ) -> GenAiFuture<'_, Transcription> {
        self.keep(json!([
            "transcribe",
            String::from_utf8_lossy(&audio),
            options.language,
            options.prompt,
            options.temperature
        ]));
        self.names
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(options.filename);
        Box::pin(async move {
            if audio.as_ref() == b"refuse" {
                return Err(refusal("cannot decode", &json!({"backend": "x"})));
            }
            Ok(Transcription {
                text: "Olá".to_owned(),
                language: "pt".to_owned(),
                language_probability: 0.5,
                duration: 1.0,
                segments: vec![TranscriptionSegment {
                    start: 0.0,
                    end: 1.0,
                    text: "Olá".to_owned(),
                }],
                words: vec![TranscriptionWord {
                    word: "Olá".to_owned(),
                    start: 0.0,
                    end: 1.0,
                    probability: None,
                }],
            })
        })
    }
}

impl SpeechSynthesizer for Speech {
    fn synthesize<'a>(
        &'a self,
        text: &'a str,
        options: SynthesizeOptions,
    ) -> GenAiFuture<'a, Bytes> {
        self.keep(json!([
            "synthesize",
            text,
            options.language,
            options.speaker
        ]));
        Box::pin(async move {
            if text == "não" {
                return Err(refusal("no such voice", &json!({})));
            }
            Ok(Bytes::from(format!("RIFF {text}")))
        })
    }
}

fn above_zero(value: usize) -> NonZeroUsize {
    NonZeroUsize::new(value).expect("above zero")
}

fn routes(speech: &Arc<Speech>, limits: GenAiRequestLimits) -> Router {
    let router: Router = make_genai_router(GenAiRouterOptions {
        speech_to_text: Some(Arc::clone(speech) as Arc<dyn SpeechTranscriber>),
        text_to_speech: Some(Arc::clone(speech) as Arc<dyn SpeechSynthesizer>),
        limits,
        ..GenAiRouterOptions::default()
    })
    .expect("router");
    register_exception_handlers(router, ExceptionHandlerOptions::default())
}

fn request(path: &str, kind: &str, body: Body) -> Request<Body> {
    Request::post(path)
        .header("content-type", kind)
        .body(body)
        .expect("request")
}

fn text(value: &Value) -> &str {
    value.as_str().expect("string")
}

#[tokio::test]
async fn the_speech_routes_match_python() {
    let recorded: Value =
        serde_json::from_str::<Value>(FIXTURES).expect("fixture is valid JSON")["router"].clone();
    let defaults: GenAiRequestLimits = GenAiRequestLimits::default();
    assert_eq!(
        json!({
            "max_prompt_chars": defaults.max_prompt_chars,
            "max_tts_chars": defaults.max_tts_chars,
            "max_upload_bytes": defaults.max_upload_bytes,
        }),
        recorded["default_limits"]
    );
    let limit = |name: &str| -> NonZeroUsize {
        serde_json::from_value(recorded["limits"][name].clone()).expect("limit")
    };
    let speech: Arc<Speech> = Arc::default();
    let router: Router = routes(
        &speech,
        GenAiRequestLimits {
            max_prompt_chars: limit("max_prompt_chars"),
            max_tts_chars: limit("max_tts_chars"),
            max_upload_bytes: limit("max_upload_bytes"),
            ..defaults
        },
    );
    let requests: &Vec<Value> = recorded["requests"].as_array().expect("requests");
    let answers: &Vec<Value> = recorded["answers"].as_array().expect("answers");
    assert_eq!(requests.len(), answers.len());
    for (sent, expected) in requests.iter().zip(answers) {
        let body: Body = Body::from(text(&sent[2]).to_owned());
        let response = router
            .clone()
            .oneshot(request(text(&sent[0]), text(&sent[1]), body))
            .await
            .expect("answer");
        let status: u16 = response.status().as_u16();
        let kind: Value = json!(response.headers()["content-type"].to_str().expect("ASCII"));
        let body: Bytes = to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("body");
        assert_eq!(
            json!({
                "status": status,
                "content_type": kind,
                "body": String::from_utf8_lossy(&body),
                "calls": speech.take(),
            }),
            *expected,
            "{sent}"
        );
    }
}

const FILE: &str =
    "--B\r\nContent-Disposition: form-data; name=\"file\"; filename=\"a.wav\"\r\n\r\n";
const PROMPT: &str = "--B\r\nContent-Disposition: form-data; name=\"prompt\"\r\n\r\n";
const OTHER: &str = "--B\r\nContent-Disposition: form-data; name=\"other\"\r\n\r\n";

/// A form whose part never ends, in pieces of 1 KiB, and how many were
/// read. A `paced` one has a piece ready at a time, as a network does.
fn endless(head: &'static str, paced: bool) -> (Body, Arc<AtomicUsize>) {
    let read: Arc<AtomicUsize> = Arc::default();
    let counter: Arc<AtomicUsize> = Arc::clone(&read);
    let pieces = futures_util::stream::iter(0_usize..).then(move |index| {
        counter.fetch_add(1, Ordering::Relaxed);
        async move {
            if paced {
                tokio::task::yield_now().await;
            }
            Ok::<Bytes, Infallible>(if index == 0 {
                Bytes::from_static(head.as_bytes())
            } else {
                Bytes::from(vec![b'a'; 1024])
            })
        }
    });
    (Body::from_stream(pieces), read)
}

/// The ceilings are 64 KiB of audio and 4096 characters of prompt, so the
/// whole body may weigh 64 + 16 + 64 KiB. The form reader takes everything
/// that is ready before it hands a chunk over: a body that never waits is
/// read up to that sum, and one that does stops at the ceiling of its part.
#[tokio::test]
async fn an_upload_over_the_ceiling_stops_being_read() {
    let speech: Arc<Speech> = Arc::default();
    let router: Router = routes(
        &speech,
        GenAiRequestLimits {
            max_prompt_chars: above_zero(4 * 1024),
            max_upload_bytes: above_zero(64 * 1024),
            ..GenAiRequestLimits::default()
        },
    );
    let whole: usize = 64 + 16 + 64;
    for (head, paced, status, code, most) in [
        (FILE, true, 413, "UPLOAD_TOO_LARGE", 64),
        (PROMPT, true, 422, "VALIDATION_ERROR", 16),
        (OTHER, true, 413, "UPLOAD_TOO_LARGE", whole),
        (FILE, false, 413, "UPLOAD_TOO_LARGE", whole),
        (OTHER, false, 413, "UPLOAD_TOO_LARGE", whole),
    ] {
        let (body, read) = endless(head, paced);
        let response = router
            .clone()
            .oneshot(request("/api/genai/transcribe", FORM, body))
            .await
            .expect("answer");
        assert_eq!(response.status(), status, "{head}");
        let body: Bytes = to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("body");
        let body: Value = serde_json::from_slice(&body).expect("JSON");
        assert_eq!(body["code"], code);
        let read: usize = read.load(Ordering::Relaxed);
        assert!(read <= most + 3, "{read} KiB read of {most} for {head}");
    }
    assert!(speech.take().is_empty(), "the backend was not called");
}

#[tokio::test]
async fn a_recording_over_the_limit_of_axum_is_heard_with_its_name() {
    let speech: Arc<Speech> = Arc::default();
    let router: Router =
        routes(&speech, GenAiRequestLimits::default()).layer(DefaultBodyLimit::max(1024));
    let audio: String = "a".repeat(3 * 1024 * 1024);
    let form: String = format!(
        "--B\r\nContent-Disposition: form-data; name=\"file\"; filename=\"call.mp3\"\r\n\r\n\
         {audio}\r\n--B--\r\n"
    );
    let response = router
        .oneshot(request("/api/genai/transcribe", FORM, Body::from(form)))
        .await
        .expect("answer");
    assert_eq!(response.status(), 200);
    assert_eq!(speech.take()[0][1], audio);
    assert_eq!(
        *speech.names.lock().expect("names"),
        [Some("call.mp3".to_owned())]
    );
}

#[tokio::test]
async fn a_form_cut_in_the_middle_is_refused() {
    let speech: Arc<Speech> = Arc::default();
    let router: Router = routes(&speech, GenAiRequestLimits::default());
    let cut: &str =
        "--B\r\nContent-Disposition: form-data; name=\"file\"; filename=\"a.wav\"\r\n\r\nhalf";
    let response = router
        .oneshot(request("/api/genai/transcribe", FORM, Body::from(cut)))
        .await
        .expect("answer");
    assert_eq!(response.status(), 400);
    assert!(speech.take().is_empty());
}
