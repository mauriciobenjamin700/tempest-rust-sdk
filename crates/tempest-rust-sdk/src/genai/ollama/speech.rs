//! Speech on the daemon: Python's `ollama_speech`.

use std::fmt;
use std::sync::Arc;

use axum::body::{Body as HttpBody, Bytes};
use axum::http::HeaderValue;
use axum::http::header::CONTENT_TYPE;
use axum::response::Response;
use serde_json::Value;

use super::daemon::{Connection, Daemon};
use super::{Body, DEFAULT_OLLAMA_URL, DEFAULT_TIMEOUT, OllamaError, OllamaErrorKind};
use crate::exceptions::{AppError, Details};
use crate::genai::speech_http::{
    AudioStream, DEFAULT_MAX_UPLOAD_BYTES, check_size, read_transcription, refused,
    transcription_form,
};
use crate::genai::{
    GenAiError, GenAiFuture, GenAiSpan, GenAiStream, SpeechSynthesizer, SpeechTranscriber,
    SynthesizeOptions, TranscribeOptions, Transcription,
};
use crate::http_client::{HttpClient, HttpClientError, HttpResponse, RequestBody};
use crate::python::{is_truthy, str_value};
use crate::retry::RetryPolicy;

/// The media type of the raw samples the daemon streams: 16-bit, mono,
/// 24 kHz.
pub const PCM_MEDIA_TYPE: &str = "audio/L16; rate=24000; channels=1";

/// What the daemon writes in the two sizes of a WAV header, sent before the
/// length is known.
pub const STREAMED_WAV_SIZE: u32 = u32::MAX;

/// The path of the synthesis.
const SPEECH_PATH: &str = "/v1/audio/speech";

/// Bytes of the `RIFF`, size and `WAVE` that open the file.
const RIFF_HEADER: usize = 12;

/// Bytes of the name and the size that open a chunk.
const CHUNK_HEADER: usize = 8;

/// The format of the audio.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SpeechFormat {
    /// A WAV file, 16-bit mono at 24 kHz.
    Wav,
    /// The same samples, little-endian, without a header.
    Pcm,
}

impl SpeechFormat {
    /// The name on the wire.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Wav => "wav",
            Self::Pcm => "pcm",
        }
    }

    /// The media type to serve it with.
    #[must_use]
    pub const fn media_type(self) -> &'static str {
        match self {
            Self::Wav => "audio/wav",
            Self::Pcm => PCM_MEDIA_TYPE,
        }
    }
}

/// The size at `offset` of `audio`.
fn size_at(audio: &[u8], offset: usize) -> Option<u32> {
    let bytes: &[u8] = audio.get(offset..offset.checked_add(4)?)?;
    bytes.try_into().ok().map(u32::from_le_bytes)
}

/// Write the size at `offset` as the bytes there are after it, when it is
/// the placeholder.
fn fix_size(audio: &mut [u8], offset: usize) {
    if size_at(audio, offset) != Some(STREAMED_WAV_SIZE) {
        return;
    }
    let start: usize = offset + 4;
    if let Ok(size) = u32::try_from(audio.len() - start) {
        audio[offset..start].copy_from_slice(&size.to_le_bytes());
    }
}

/// Write the real sizes in the header of a streamed WAV that was read whole.
///
/// Only a size equal to [`STREAMED_WAV_SIZE`] changes, so a WAV with real
/// sizes, raw samples or anything else comes back as it was. The samples
/// are taken to be the last chunk, as the daemon writes them. No size in
/// the file is trusted: one that points past the end stops the reading.
///
/// ```
/// use axum::body::Bytes;
/// use tempest_rust_sdk::genai::ollama::fix_streamed_wav_sizes;
///
/// let streamed: Bytes = Bytes::from_static(b"RIFF\xff\xff\xff\xffWAVEdata\xff\xff\xff\xff\x01\x02");
/// let fixed: Bytes = fix_streamed_wav_sizes(streamed);
/// assert_eq!(fixed.as_ref(), b"RIFF\x0e\0\0\0WAVEdata\x02\0\0\0\x01\x02");
/// ```
#[must_use]
pub fn fix_streamed_wav_sizes(audio: Bytes) -> Bytes {
    if audio.len() < RIFF_HEADER || !audio.starts_with(b"RIFF") || &audio[8..12] != b"WAVE" {
        return audio;
    }
    let mut fixed: Vec<u8> = audio.into();
    fix_size(&mut fixed, 4);
    let mut offset: usize = RIFF_HEADER;
    while let Some(size) = size_at(&fixed, offset.saturating_add(4)) {
        if &fixed[offset..offset + 4] == b"data" {
            fix_size(&mut fixed, offset + 4);
            break;
        }
        let size: usize = usize::try_from(size).unwrap_or(usize::MAX);
        offset = offset
            .saturating_add(CHUNK_HEADER)
            .saturating_add(size)
            .saturating_add(size % 2);
    }
    Bytes::from(fixed)
}

/// The arguments of [`OllamaSpeech`].
#[derive(Clone)]
pub struct OllamaSpeechOptions {
    /// The model tag, already pulled (`phonon`, `lfm3-audio`).
    pub model: String,
    /// Where the daemon is. Default [`DEFAULT_OLLAMA_URL`].
    pub base_url: String,
    /// Seconds a connect, and each read, may take. Default `120`; the first
    /// call after a pull loads the model and can take most of it.
    pub timeout: f64,
    /// A client of yours; `timeout` and `retry_policy` are then its own.
    pub http_client: Option<HttpClient>,
    /// The retries. Default: the client's, without repeating a read that
    /// timed out. Each one makes the whole audio, or the whole text, again.
    pub retry_policy: Option<RetryPolicy>,
    /// The largest recording that is sent. Above it the call is refused
    /// with a `413` before any request. Default 25 MiB.
    pub max_upload_bytes: usize,
}

impl OllamaSpeechOptions {
    /// The defaults for `model`.
    #[must_use]
    pub fn new(model: impl Into<String>) -> Self {
        Self {
            model: model.into(),
            base_url: DEFAULT_OLLAMA_URL.to_owned(),
            timeout: DEFAULT_TIMEOUT,
            http_client: None,
            retry_policy: None,
            max_upload_bytes: DEFAULT_MAX_UPLOAD_BYTES,
        }
    }
}

impl fmt::Debug for OllamaSpeechOptions {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("OllamaSpeechOptions")
            .field("model", &self.model)
            .field("timeout", &self.timeout)
            .field("max_upload_bytes", &self.max_upload_bytes)
            .finish_non_exhaustive()
    }
}

/// The keyword arguments of [`OllamaSpeech::synthesize`],
/// [`stream_speech`](OllamaSpeech::stream_speech) and
/// [`speech_response`](OllamaSpeech::speech_response).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct OllamaSynthesizeOptions {
    /// One of [`OllamaSpeech::voices`]; `None` is the model's default.
    pub voice: Option<String>,
    /// Refused with a `422` when set: the voice decides the language.
    pub language: Option<String>,
    /// The format. Default [`SpeechFormat::Wav`] for `synthesize` and
    /// [`SpeechFormat::Pcm`] for the other two.
    pub response_format: Option<SpeechFormat>,
}

impl From<SynthesizeOptions> for OllamaSynthesizeOptions {
    fn from(options: SynthesizeOptions) -> Self {
        Self {
            voice: options.speaker,
            language: options.language,
            response_format: None,
        }
    }
}

/// Speech and transcription on an Ollama daemon: Python's `OllamaSpeech`.
///
/// ```no_run
/// use axum::body::Bytes;
/// use tempest_rust_sdk::genai::ollama::{
///     OllamaSpeech, OllamaSpeechOptions, OllamaSynthesizeOptions,
/// };
/// use tempest_rust_sdk::genai::{GenAiError, SpeechTranscriber, TranscribeOptions, Transcription};
///
/// # async fn run() -> Result<(), GenAiError> {
/// let speech: OllamaSpeech = OllamaSpeech::new(OllamaSpeechOptions::new("lfm3-audio"))?;
/// let wav: Bytes = speech
///     .synthesize("Olá!", OllamaSynthesizeOptions::default())
///     .await?;
/// let heard: Transcription = speech.transcribe(wav, TranscribeOptions::default()).await?;
/// # let _ = heard;
/// # Ok(())
/// # }
/// ```
pub struct OllamaSpeech {
    daemon: Arc<Daemon>,
    max_upload_bytes: usize,
}

impl fmt::Debug for OllamaSpeech {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("OllamaSpeech")
            .field("model", &self.daemon.model)
            .field("max_upload_bytes", &self.max_upload_bytes)
            .finish_non_exhaustive()
    }
}

/// `details` with one string.
fn about(field: &str) -> Details {
    Details::from_iter([("field".to_owned(), Value::from(field))])
}

/// Refuse a language the daemon would drop without a word.
fn refuse_language(language: Option<&str>) -> Result<(), GenAiError> {
    match language {
        None => Ok(()),
        Some(_) => Err(refused(
            "This Ollama speech backend does not take a language: pick a voice for synthesis, \
             and transcription detects it from the audio",
            about("language"),
        )),
    }
}

/// Refuse a hint that is not sent to the daemon.
fn refuse_hint(field: &str, given: bool) -> Result<(), GenAiError> {
    if !given {
        return Ok(());
    }
    Err(refused(
        format!(
            "This Ollama speech backend does not forward {field} to the transcription endpoint"
        ),
        about(field),
    ))
}

/// The daemon's message, in the shape of its own API or of `OpenAI`'s.
fn daemon_message(body: &[u8]) -> Option<String> {
    let body: Body = serde_json::from_slice(body).ok()?;
    let error: &Value = body.get("error")?;
    match error {
        Value::Object(error) => error.get("message").filter(|text| is_truthy(text)),
        Value::String(text) if !text.is_empty() => Some(error),
        _ => None,
    }
    .map(str_value)
}

/// The error of a status that is not `2xx`. A `400` is the daemon refusing
/// the input (an unknown voice, audio it cannot read), so it stays a `422`
/// for the caller of the service. A body that is not the daemon's error is
/// left out: it can repeat the request.
fn failure(model: &str, response: &HttpResponse) -> GenAiError {
    let message: Option<String> = daemon_message(&response.content);
    let status: u16 = response.status;
    if status == 400 {
        return refused(
            message.unwrap_or_else(|| format!("HTTP {status}")),
            Details::from_iter([
                ("backend".to_owned(), Value::from("ollama")),
                ("model".to_owned(), Value::from(model)),
            ]),
        );
    }
    OllamaError::new(
        OllamaErrorKind::Status(status),
        model,
        message.unwrap_or_default(),
    )
    .into()
}

/// The body of a synthesis.
fn speech_body(
    model: &str,
    text: &str,
    options: &OllamaSynthesizeOptions,
    format: SpeechFormat,
) -> Result<RequestBody, GenAiError> {
    refuse_language(options.language.as_deref())?;
    let mut body: Body = Body::from_iter([
        ("model".to_owned(), Value::from(model)),
        ("input".to_owned(), Value::from(text)),
        ("response_format".to_owned(), Value::from(format.as_str())),
    ]);
    if let Some(voice) = &options.voice {
        body.insert("voice".to_owned(), Value::from(voice.as_str()));
    }
    Ok(RequestBody::Json(Value::Object(body)))
}

/// Ends the connection of an answer whose audio failed. The failure is in
/// the log.
#[derive(Debug)]
struct SpeechCut;

impl fmt::Display for SpeechCut {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("the synthesis failed")
    }
}

impl std::error::Error for SpeechCut {}

/// `first`, then the rest of `audio`. The status is already sent when the
/// daemon fails, so a failure is logged and cuts the connection.
fn audio_body(first: Bytes, audio: GenAiStream<Bytes>) -> HttpBody {
    HttpBody::from_stream(futures_util::stream::try_unfold(
        (Some(first), audio),
        |(first, mut audio)| async move {
            if let Some(first) = first {
                return Ok(Some((first, (None, audio))));
            }
            match audio.next().await {
                None => Ok(None),
                Some(Ok(piece)) => Ok(Some((piece, (None, audio)))),
                Some(Err(error)) => {
                    let _logged: AppError = error.into();
                    Err(SpeechCut)
                }
            }
        },
    ))
}

impl OllamaSpeech {
    /// Build the client. Nothing is sent.
    ///
    /// # Errors
    ///
    /// [`GenAiError::Invalid`] when the HTTP client cannot be built.
    pub fn new(options: OllamaSpeechOptions) -> Result<Self, GenAiError> {
        Ok(Self {
            daemon: Arc::new(Daemon::new(Connection {
                model: options.model,
                base_url: options.base_url,
                timeout: options.timeout,
                keep_alive: None,
                http_client: options.http_client,
                retry_policy: options.retry_policy,
            })?),
            max_upload_bytes: options.max_upload_bytes,
        })
    }

    /// The model tag.
    #[must_use]
    pub fn model(&self) -> &str {
        &self.daemon.model
    }

    /// Send `body` and refuse a reply that is not `2xx`.
    async fn send(&self, path: &str, body: RequestBody) -> Result<HttpResponse, GenAiError> {
        let response: HttpResponse = self
            .daemon
            .send(path, body)
            .await
            .map_err(|error| GenAiError::Failed(Box::new(error)))?;
        if response.is_success() {
            Ok(response)
        } else {
            Err(failure(self.model(), &response))
        }
    }

    /// `text` as speech, whole. A WAV has the real sizes in its header.
    ///
    /// # Errors
    ///
    /// [`GenAiError::Refused`] for a language, or for what the daemon
    /// refuses with `400`: an unknown voice, a text that is empty or over
    /// 4096 characters, a model without speech. [`GenAiError::Ollama`] for
    /// any other status, such as a model that was not pulled.
    /// [`GenAiError::Failed`] when the connection does.
    pub async fn synthesize(
        &self,
        text: &str,
        options: impl Into<OllamaSynthesizeOptions>,
    ) -> Result<Bytes, GenAiError> {
        let options: OllamaSynthesizeOptions = options.into();
        let format: SpeechFormat = options.response_format.unwrap_or(SpeechFormat::Wav);
        let body: RequestBody = speech_body(self.model(), text, &options, format)?;
        let audio: Bytes = GenAiSpan::new("speech", self.model())
            .run(self.send(SPEECH_PATH, body))
            .await?
            .content;
        Ok(match format {
            SpeechFormat::Wav => fix_streamed_wav_sizes(audio),
            SpeechFormat::Pcm => audio,
        })
    }

    /// `text` as speech, in pieces, while the daemon makes it.
    ///
    /// The pieces are the daemon's own, so one may end in the middle of a
    /// sample; [`PcmAligner`](crate::genai::PcmAligner) cuts them again. A
    /// WAV keeps [`STREAMED_WAV_SIZE`] in its header. Dropping the stream
    /// closes the connection.
    ///
    /// # Errors
    ///
    /// The first piece is the error of [`synthesize`](Self::synthesize) when
    /// the call is refused. A connection that breaks before the end is an
    /// error too, never a short audio.
    #[must_use]
    pub fn stream_speech(
        &self,
        text: &str,
        options: impl Into<OllamaSynthesizeOptions>,
    ) -> GenAiStream<Bytes> {
        let options: OllamaSynthesizeOptions = options.into();
        let format: SpeechFormat = options.response_format.unwrap_or(SpeechFormat::Pcm);
        let body: RequestBody = match speech_body(self.model(), text, &options, format) {
            Ok(body) => body,
            Err(error) => return GenAiStream::from_pieces(vec![Err(error)]),
        };
        let sender: Arc<Daemon> = Arc::clone(&self.daemon);
        let reader: Arc<Daemon> = Arc::clone(&self.daemon);
        GenAiStream::new(AudioStream::new(
            async move { sender.open(SPEECH_PATH, body).await },
            false,
            move |error| match error {
                HttpClientError::Status(response) => failure(&reader.model, &response),
                other => GenAiError::Failed(Box::new(other)),
            },
        ))
    }

    /// The answer of a route that speaks `text` as the daemon makes it.
    ///
    /// It waits for the first piece, so a refusal is still an error with its
    /// own status instead of a `200` without audio. A failure after that is
    /// logged and cuts the connection.
    ///
    /// # Errors
    ///
    /// Those of [`synthesize`](Self::synthesize).
    pub async fn speech_response(
        &self,
        text: &str,
        options: impl Into<OllamaSynthesizeOptions>,
    ) -> Result<Response, GenAiError> {
        let options: OllamaSynthesizeOptions = options.into();
        let format: SpeechFormat = options.response_format.unwrap_or(SpeechFormat::Pcm);
        let mut audio: GenAiStream<Bytes> = self.stream_speech(text, options);
        let first: Option<Bytes> = audio.next().await.transpose()?;
        let mut response: Response = Response::new(match first {
            Some(first) => audio_body(first, audio),
            None => HttpBody::empty(),
        });
        response
            .headers_mut()
            .insert(CONTENT_TYPE, HeaderValue::from_static(format.media_type()));
        Ok(response)
    }

    /// The voices of the model, in the daemon's order; none for a model
    /// that does not speak.
    ///
    /// # Errors
    ///
    /// Those of [`synthesize`](Self::synthesize), and
    /// [`GenAiError::Ollama`] for a reply that is not an object.
    pub async fn voices(&self) -> Result<Vec<String>, GenAiError> {
        let body: Body = Body::from_iter([("model".to_owned(), Value::from(self.model()))]);
        let reply: Body = GenAiSpan::new("voices", self.model())
            .run(async {
                let response: HttpResponse = self
                    .send("/api/show", RequestBody::Json(Value::Object(body)))
                    .await?;
                Ok::<Body, GenAiError>(self.daemon.decode(&response.content)?)
            })
            .await?;
        Ok(reply
            .get("voices")
            .and_then(Value::as_array)
            .map(|voices| voices.iter().map(str_value).collect())
            .unwrap_or_default())
    }
}

impl SpeechTranscriber for OllamaSpeech {
    /// The text of `audio`, which the daemon reads whatever its name says.
    /// `language`, `prompt` and `temperature` are refused with a `422`: the
    /// daemon would ignore them.
    fn transcribe(
        &self,
        audio: Bytes,
        options: TranscribeOptions,
    ) -> GenAiFuture<'_, Transcription> {
        Box::pin(async move {
            refuse_language(options.language.as_deref())?;
            refuse_hint("prompt", options.prompt.is_some())?;
            refuse_hint("temperature", options.temperature.is_some())?;
            check_size(&audio, self.max_upload_bytes)?;
            let form: RequestBody = transcription_form(
                vec![
                    ("model".to_owned(), self.model().to_owned()),
                    ("response_format".to_owned(), "verbose_json".to_owned()),
                ],
                options.filename.as_deref(),
                audio,
            );
            let body: Body = GenAiSpan::new("transcribe", self.model())
                .run(async {
                    let response: HttpResponse =
                        self.send("/v1/audio/transcriptions", form).await?;
                    Ok::<Body, GenAiError>(self.daemon.decode(&response.content)?)
                })
                .await?;
            Ok(read_transcription(&body))
        })
    }
}

impl SpeechSynthesizer for OllamaSpeech {
    fn synthesize<'a>(
        &'a self,
        text: &'a str,
        options: SynthesizeOptions,
    ) -> GenAiFuture<'a, Bytes> {
        Box::pin(Self::synthesize(self, text, options))
    }
}
