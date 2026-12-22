//! Speech over the `OpenAI` API: Python's `openai_compat_speech`.

use std::fmt;
use std::sync::Arc;

use axum::body::Bytes;
use serde_json::{Map, Value};

use super::http::{Body, Connection, HostedHttp};
use crate::encoding::encode_base64_standard;
use crate::exceptions::Details;
use crate::genai::speech_http::{
    AudioStream, DEFAULT_MAX_UPLOAD_BYTES, check_size, objects, read_transcription, refused,
    seconds, stripped, too_large, transcription_form,
};
use crate::genai::{
    DEFAULT_OPENAI_URL, GenAiError, GenAiFuture, GenAiSpan, GenAiStream, SpeechSynthesizer,
    SpeechTranscriber, StreamingSpeechSynthesizer, SynthesizeOptions, SynthesizeStreamOptions,
    TranscribeOptions, Transcription, TranscriptionWord,
};
use crate::http_client::{HttpClient, HttpClientError, HttpResponse, RequestBody};
use crate::python::{is_truthy, repr_float, str_value};
use crate::retry::RetryPolicy;

/// The `response_format` of every transcription: the one whose answer has
/// the duration, the language and the segments.
pub const TRANSCRIPTION_RESPONSE_FORMAT: &str = "verbose_json";

/// The speech model when the caller names none. An `OpenAI` account needs a
/// real id (`tts-1`).
pub const DEFAULT_SPEECH_MODEL: &str = "default";

/// The `response_format` of a synthesis when the caller names none.
pub const SPEECH_RESPONSE_FORMAT: &str = "wav";

/// The `response_format` of a streamed synthesis: 16-bit mono samples at
/// 24 kHz, without a header.
pub const STREAM_RESPONSE_FORMAT: &str = "pcm";

/// The `stream_format` that asks for the audio as it is made.
pub const STREAM_FORMAT: &str = "audio";

/// The form field that names the timestamps, repeated for each one.
const TIMESTAMP_GRANULARITIES_FIELD: &str = "timestamp_granularities[]";

/// The arguments of [`OpenAiCompatSpeech`].
#[derive(Clone)]
pub struct OpenAiCompatSpeechOptions {
    /// The transcription model id.
    pub model: String,
    /// The key, sent as `Authorization: Bearer`.
    pub api_key: String,
    /// The API root. Default [`DEFAULT_OPENAI_URL`].
    pub base_url: String,
    /// The synthesis model id. Default [`DEFAULT_SPEECH_MODEL`].
    pub speech_model: String,
    /// Seconds a connect, and each read, may take. Default `300`: the
    /// server hears the whole recording before it answers.
    pub timeout: f64,
    /// Headers on every request, under `Authorization`.
    pub extra_headers: Vec<(String, String)>,
    /// A client of yours; `timeout` and `retry_policy` are then its own.
    pub http_client: Option<HttpClient>,
    /// The retries. Default: the client's, without repeating a read that
    /// timed out, since the provider charges for both.
    pub retry_policy: Option<RetryPolicy>,
    /// The name in the errors. Default `"openai-compatible"`.
    pub provider: String,
    /// The largest recording, or clip to clone, that is sent. Above it the
    /// call is refused with a `413` before any request. Default 25 MiB, the
    /// limit of the `OpenAI` API.
    pub max_upload_bytes: usize,
}

impl OpenAiCompatSpeechOptions {
    /// The defaults for `model`.
    #[must_use]
    pub fn new(model: impl Into<String>, api_key: impl Into<String>) -> Self {
        Self {
            model: model.into(),
            api_key: api_key.into(),
            base_url: DEFAULT_OPENAI_URL.to_owned(),
            speech_model: DEFAULT_SPEECH_MODEL.to_owned(),
            timeout: 300.0,
            extra_headers: Vec::new(),
            http_client: None,
            retry_policy: None,
            provider: "openai-compatible".to_owned(),
            max_upload_bytes: DEFAULT_MAX_UPLOAD_BYTES,
        }
    }
}

impl fmt::Debug for OpenAiCompatSpeechOptions {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("OpenAiCompatSpeechOptions")
            .field("model", &self.model)
            .field("api_key", &"***")
            .field("base_url", &self.base_url)
            .field("speech_model", &self.speech_model)
            .field("timeout", &self.timeout)
            .field("provider", &self.provider)
            .field("max_upload_bytes", &self.max_upload_bytes)
            .finish_non_exhaustive()
    }
}

/// The keyword arguments of [`OpenAiCompatSpeech::transcribe`].
#[derive(Debug, Clone, PartialEq)]
pub struct OpenAiTranscribeOptions {
    /// The language (`pt`); `None` lets the server detect it.
    pub language: Option<String>,
    /// Text read as coming before the recording, to bias names and
    /// spelling.
    pub prompt: Option<String>,
    /// The sampling temperature; `None` is the server's.
    pub temperature: Option<f64>,
    /// The name of the file. `OpenAI` reads the format from its extension.
    pub filename: Option<String>,
    /// Keep the spans of the text. Default `true`.
    pub with_segments: bool,
    /// Ask for the time of each word. A server that cannot give it may
    /// refuse the call.
    pub with_words: bool,
}

impl Default for OpenAiTranscribeOptions {
    fn default() -> Self {
        TranscribeOptions::default().into()
    }
}

impl From<TranscribeOptions> for OpenAiTranscribeOptions {
    fn from(options: TranscribeOptions) -> Self {
        Self {
            language: options.language,
            prompt: options.prompt,
            temperature: options.temperature,
            filename: options.filename,
            with_segments: true,
            with_words: false,
        }
    }
}

/// The keyword arguments of [`OpenAiCompatSpeech::synthesize`].
#[derive(Clone, PartialEq, Eq)]
pub struct OpenAiSynthesizeOptions {
    /// The voice; `None` is the server's.
    pub voice: Option<String>,
    /// The language, a field the `OpenAI` API does not define.
    pub language: Option<String>,
    /// A clip to clone the voice from, in a field (`reference_audio`) the
    /// `OpenAI` API does not define.
    pub speaker_wav: Option<Bytes>,
    /// The format of the audio. Default [`SPEECH_RESPONSE_FORMAT`].
    pub response_format: String,
}

impl Default for OpenAiSynthesizeOptions {
    fn default() -> Self {
        SynthesizeOptions::default().into()
    }
}

impl From<SynthesizeOptions> for OpenAiSynthesizeOptions {
    fn from(options: SynthesizeOptions) -> Self {
        Self {
            voice: options.speaker,
            language: options.language,
            speaker_wav: None,
            response_format: SPEECH_RESPONSE_FORMAT.to_owned(),
        }
    }
}

impl fmt::Debug for OpenAiSynthesizeOptions {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("OpenAiSynthesizeOptions")
            .field("voice", &self.voice)
            .field("language", &self.language)
            .field(
                "speaker_wav_bytes",
                &self.speaker_wav.as_ref().map(Bytes::len),
            )
            .field("response_format", &self.response_format)
            .finish()
    }
}

/// Turns recordings into text and text into speech over an
/// `OpenAI`-compatible API: Python's `OpenAICompatSpeech`.
///
/// ```no_run
/// use axum::body::Bytes;
/// use tempest_rust_sdk::genai::{
///     GenAiError, OpenAiCompatSpeech, OpenAiCompatSpeechOptions, OpenAiTranscribeOptions,
///     Transcription,
/// };
///
/// # async fn run(recording: Bytes, api_key: String) -> Result<(), GenAiError> {
/// let speech: OpenAiCompatSpeech =
///     OpenAiCompatSpeech::new(OpenAiCompatSpeechOptions::new("whisper-1", api_key))?;
/// let heard: Transcription = speech
///     .transcribe(
///         recording,
///         OpenAiTranscribeOptions {
///             filename: Some("call.mp3".to_owned()),
///             ..OpenAiTranscribeOptions::default()
///         },
///     )
///     .await?;
/// # let _ = heard;
/// # Ok(())
/// # }
/// ```
pub struct OpenAiCompatSpeech {
    options: OpenAiCompatSpeechOptions,
    base_url: String,
    http: Arc<HostedHttp>,
}

impl fmt::Debug for OpenAiCompatSpeech {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_tuple("OpenAiCompatSpeech")
            .field(&self.options)
            .finish()
    }
}

/// The server's message: the body of `OpenAI`, or the `detail` of an SDK.
/// Any other body can repeat the request, so only the status is said.
fn server_message(status: u16, body: &Map<String, Value>) -> String {
    let error: Option<&Value> = body.get("error");
    let message: Option<&Value> = match error {
        Some(Value::Object(error)) => error.get("message").filter(|text| is_truthy(text)),
        Some(Value::String(text)) if !text.is_empty() => error,
        _ => None,
    };
    message
        .or_else(|| {
            body.get("detail")
                .filter(|detail| detail.is_string() && is_truthy(detail))
        })
        .map_or_else(|| format!("HTTP {status}"), str_value)
}

/// The server's code for the failure.
fn server_code(body: &Map<String, Value>) -> Option<String> {
    body.get("error")
        .and_then(|error| error.get("code"))
        .filter(|code| is_truthy(code))
        .or_else(|| body.get("code").filter(|code| is_truthy(code)))
        .map(str_value)
}

/// The typed error of a reply that is not `2xx`. A refusal of the input
/// keeps its meaning for the caller of the service: `413` or `422`.
fn failure(http: &HostedHttp, model: &str, response: &HttpResponse) -> GenAiError {
    let status: u16 = response.status;
    if !matches!(status, 400 | 413 | 422) {
        return http.refusal(response);
    }
    let body: Map<String, Value> = response.json().unwrap_or_default();
    let mut details: Details = Details::from_iter([
        ("backend".to_owned(), Value::from(http.provider())),
        ("model".to_owned(), Value::from(model)),
        ("status".to_owned(), Value::from(status)),
    ]);
    if let Some(code) = server_code(&body) {
        details.insert("server_code".to_owned(), Value::from(http.mask(&code)));
    }
    let message: String = http.mask(&server_message(status, &body));
    if status == 413 {
        too_large(message, details)
    } else {
        refused(message, details)
    }
}

/// The words of a `verbose_json` body.
fn words(body: &Map<String, Value>) -> Vec<TranscriptionWord> {
    objects(body, "words")
        .map(|word| TranscriptionWord {
            word: stripped(word.get("word")),
            start: seconds(word.get("start")),
            end: seconds(word.get("end")),
            probability: word.get("probability").and_then(Value::as_f64),
        })
        .collect()
}

impl OpenAiCompatSpeech {
    /// Build the client. Nothing is sent.
    ///
    /// # Errors
    ///
    /// [`GenAiError::Invalid`] for an empty `api_key`.
    pub fn new(mut options: OpenAiCompatSpeechOptions) -> Result<Self, GenAiError> {
        if options.api_key.is_empty() {
            return Err(GenAiError::Invalid(
                "OpenAICompatSpeech requires an api_key; it was empty. Read it from \
                 settings/environment at construction time."
                    .to_owned(),
            ));
        }
        let http: HostedHttp = HostedHttp::new(Connection {
            provider: options.provider.clone(),
            api_key: options.api_key.clone(),
            http_client: options.http_client.take(),
            timeout: options.timeout,
            retry_policy: options.retry_policy.clone().unwrap_or(RetryPolicy {
                retry_on_read_timeout: false,
                ..RetryPolicy::default()
            }),
            extra_headers: std::mem::take(&mut options.extra_headers),
            own_headers: vec![(
                "Authorization".to_owned(),
                format!("Bearer {}", options.api_key),
            )],
        })?;
        Ok(Self {
            base_url: options.base_url.trim_end_matches('/').to_owned(),
            options,
            http: Arc::new(http),
        })
    }

    /// The transcription model id.
    #[must_use]
    pub fn model(&self) -> &str {
        &self.options.model
    }

    /// The synthesis model id.
    #[must_use]
    pub fn speech_model(&self) -> &str {
        &self.options.speech_model
    }

    /// Send `body` and refuse a reply that is not `2xx`.
    async fn send(
        &self,
        path: &str,
        model: &str,
        body: RequestBody,
    ) -> Result<HttpResponse, GenAiError> {
        let url: String = format!("{}{path}", self.base_url);
        let response: HttpResponse = self.http.send(&url, body).await?;
        if response.is_success() {
            Ok(response)
        } else {
            Err(failure(&self.http, model, &response))
        }
    }

    /// The text of `audio`, an encoded file.
    ///
    /// Read a file with `tokio::fs::read` and give its name in
    /// [`filename`](OpenAiTranscribeOptions::filename): only the last part
    /// of a path is sent.
    ///
    /// # Errors
    ///
    /// [`GenAiError::Refused`] for a recording over
    /// [`max_upload_bytes`](OpenAiCompatSpeechOptions::max_upload_bytes), or
    /// that the server refused with `400`, `413` or `422`;
    /// [`GenAiError::Hosted`] for any other status; [`GenAiError::NoJson`]
    /// for an answer that is not an object; [`GenAiError::Failed`] when the
    /// connection does.
    pub async fn transcribe(
        &self,
        audio: Bytes,
        options: impl Into<OpenAiTranscribeOptions>,
    ) -> Result<Transcription, GenAiError> {
        let options: OpenAiTranscribeOptions = options.into();
        check_size(&audio, self.options.max_upload_bytes)?;
        let language: Option<String> = options.language.filter(|code| !code.is_empty());
        let mut form: Vec<(&str, String)> = vec![
            ("model", self.options.model.clone()),
            ("response_format", TRANSCRIPTION_RESPONSE_FORMAT.to_owned()),
        ];
        form.extend(language.clone().map(|code| ("language", code)));
        form.extend(options.prompt.map(|prompt| ("prompt", prompt)));
        form.extend(
            options
                .temperature
                .map(|temperature| ("temperature", repr_float(temperature))),
        );
        if options.with_words {
            form.push((TIMESTAMP_GRANULARITIES_FIELD, "word".to_owned()));
            if options.with_segments {
                form.push((TIMESTAMP_GRANULARITIES_FIELD, "segment".to_owned()));
            }
        }
        let form: RequestBody = transcription_form(
            form.into_iter()
                .map(|(name, value)| (name.to_owned(), value))
                .collect(),
            options.filename.as_deref(),
            audio,
        );
        let body: Body = GenAiSpan::new("transcribe", self.model())
            .run(async {
                self.send("/audio/transcriptions", self.model(), form)
                    .await?
                    .json()
                    .map_err(|_| GenAiError::NoJson("the provider's answer is not a JSON object"))
            })
            .await?;
        let mut heard: Transcription = read_transcription(&body);
        heard.language = stripped(body.get("language"));
        if heard.language.is_empty() {
            heard.language = language.unwrap_or_default();
        }
        if !options.with_segments {
            heard.segments = Vec::new();
        }
        if options.with_words {
            heard.words = words(&body);
        }
        Ok(heard)
    }

    /// The body of `/audio/speech`.
    fn speech_body(
        &self,
        text: &str,
        options: &OpenAiSynthesizeOptions,
    ) -> Result<Body, GenAiError> {
        let mut body: Body = Body::from_iter([
            ("model".to_owned(), Value::from(self.speech_model())),
            ("input".to_owned(), Value::from(text)),
            (
                "response_format".to_owned(),
                Value::from(options.response_format.as_str()),
            ),
        ]);
        if let Some(voice) = &options.voice {
            body.insert("voice".to_owned(), Value::from(voice.as_str()));
        }
        if let Some(language) = options.language.as_ref().filter(|code| !code.is_empty()) {
            body.insert("language".to_owned(), Value::from(language.as_str()));
        }
        if let Some(clip) = &options.speaker_wav {
            check_size(clip, self.options.max_upload_bytes)?;
            body.insert(
                "reference_audio".to_owned(),
                Value::from(encode_base64_standard(clip)),
            );
        }
        Ok(body)
    }

    /// `text` as speech, in the format asked for.
    ///
    /// # Errors
    ///
    /// Those of [`transcribe`](Self::transcribe), and
    /// [`GenAiError::Failed`] for an answer without any audio.
    pub async fn synthesize(
        &self,
        text: &str,
        options: impl Into<OpenAiSynthesizeOptions>,
    ) -> Result<Bytes, GenAiError> {
        let body: Body = self.speech_body(text, &options.into())?;
        let response: HttpResponse = GenAiSpan::new("synthesize", self.speech_model())
            .run(self.send(
                "/audio/speech",
                self.speech_model(),
                RequestBody::Json(Value::Object(body)),
            ))
            .await?;
        if response.content.is_empty() {
            return Err(GenAiError::Failed(
                format!(
                    "{} answered a synthesis with an empty body",
                    self.options.provider
                )
                .into(),
            ));
        }
        Ok(response.content)
    }
}

impl SpeechTranscriber for OpenAiCompatSpeech {
    fn transcribe(
        &self,
        audio: Bytes,
        options: TranscribeOptions,
    ) -> GenAiFuture<'_, Transcription> {
        Box::pin(Self::transcribe(self, audio, options))
    }
}

impl SpeechSynthesizer for OpenAiCompatSpeech {
    fn synthesize<'a>(
        &'a self,
        text: &'a str,
        options: SynthesizeOptions,
    ) -> GenAiFuture<'a, Bytes> {
        Box::pin(Self::synthesize(self, text, options))
    }
}

impl StreamingSpeechSynthesizer for OpenAiCompatSpeech {
    fn synthesize_stream(
        &self,
        text: &str,
        options: SynthesizeStreamOptions,
    ) -> GenAiStream<Bytes> {
        let body: Result<Body, GenAiError> = self.speech_body(
            text,
            &OpenAiSynthesizeOptions {
                voice: options.speaker,
                language: options.language,
                speaker_wav: options.speaker_wav,
                response_format: STREAM_RESPONSE_FORMAT.to_owned(),
            },
        );
        let mut body: Body = match body {
            Ok(body) => body,
            Err(error) => return GenAiStream::from_pieces(vec![Err(error)]),
        };
        body.insert("stream_format".to_owned(), Value::from(STREAM_FORMAT));
        let url: String = format!("{}/audio/speech", self.base_url);
        let model: String = self.options.speech_model.clone();
        let sender: Arc<HostedHttp> = Arc::clone(&self.http);
        let reader: Arc<HostedHttp> = Arc::clone(&self.http);
        GenAiStream::new(AudioStream::new(
            async move {
                sender
                    .open(&url, RequestBody::Json(Value::Object(body)))
                    .await
            },
            true,
            move |error| match error {
                HttpClientError::Status(response) => failure(&reader, &model, &response),
                other => GenAiError::Failed(Box::new(other)),
            },
        ))
    }
}
