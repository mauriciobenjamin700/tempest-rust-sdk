//! Images and speech: what an engine takes and gives back, and the traits
//! it implements. The engines themselves run a model and are not here
//! (D9).

use std::fmt;

use axum::body::Bytes;
use serde::Serialize;

use super::protocols::GenAiFuture;
use super::stream::GenAiStream;
use crate::Schema;

/// The parameters of an image. `None` is the engine's own default.
#[derive(Debug, Clone, PartialEq, Schema)]
pub struct ImageGenerationConfig {
    /// What to steer away from.
    #[schema(title = "Negative prompt")]
    pub negative_prompt: Option<String>,
    /// Width in pixels.
    #[schema(gt = 0, le = 4096)]
    pub width: Option<i64>,
    /// Height in pixels.
    #[schema(gt = 0, le = 4096)]
    pub height: Option<i64>,
    /// Denoising steps: 1 to 8 for a turbo model, 20 to 50 for a full one.
    #[schema(gt = 0, le = 500)]
    pub steps: Option<i64>,
    /// How closely to follow the prompt.
    #[schema(title = "Guidance scale", ge = 0.0)]
    pub guidance_scale: Option<f64>,
    /// The seed that makes the image reproducible.
    pub seed: Option<i64>,
    /// How many images. Default 1.
    #[schema(title = "Number of images", default = 1, gt = 0, le = 16)]
    pub num_images: i64,
}

impl Default for ImageGenerationConfig {
    fn default() -> Self {
        Self {
            negative_prompt: None,
            width: None,
            height: None,
            steps: None,
            guidance_scale: None,
            seed: None,
            num_images: 1,
        }
    }
}

/// An image and the seed that draws it again.
#[derive(Clone, PartialEq, Eq)]
pub struct GeneratedImage {
    /// The encoded image.
    pub data: Bytes,
    /// The encoding, in lowercase: `png`.
    pub image_format: String,
    /// The seed it was drawn with.
    pub seed: i64,
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
}

impl fmt::Debug for GeneratedImage {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("GeneratedImage")
            .field("size_bytes", &self.data.len())
            .field("image_format", &self.image_format)
            .field("seed", &self.seed)
            .field("width", &self.width)
            .field("height", &self.height)
            .finish_non_exhaustive()
    }
}

/// A span of transcribed speech.
#[derive(Debug, Clone, PartialEq, Default, Serialize)]
pub struct TranscriptionSegment {
    /// Where it starts, in seconds.
    pub start: f64,
    /// Where it ends, in seconds.
    pub end: f64,
    /// What was said.
    pub text: String,
}

/// A recognized word.
#[derive(Debug, Clone, PartialEq, Default, Serialize)]
pub struct TranscriptionWord {
    /// The word, its punctuation included.
    pub word: String,
    /// Where it starts, in seconds.
    pub start: f64,
    /// Where it ends, in seconds.
    pub end: f64,
    /// The confidence, from `0` to `1`, when the source reports one.
    pub probability: Option<f64>,
}

/// The text of a recording.
#[derive(Debug, Clone, PartialEq, Default, Serialize)]
pub struct Transcription {
    /// All of it.
    pub text: String,
    /// The language code, detected or asked for; empty when unknown.
    pub language: String,
    /// The confidence of a detected language; `0` when it was asked for.
    pub language_probability: f64,
    /// The length of the recording, in seconds.
    pub duration: f64,
    /// The spans, when the engine gives them.
    pub segments: Vec<TranscriptionSegment>,
    /// The words, when they were asked for.
    pub words: Vec<TranscriptionWord>,
}

/// The keyword arguments of [`SpeechTranscriber::transcribe`].
#[derive(Debug, Clone, PartialEq, Default)]
pub struct TranscribeOptions {
    /// The language; `None` lets the engine decide.
    pub language: Option<String>,
    /// Text read as coming before the recording, to bias names and
    /// spelling.
    pub prompt: Option<String>,
    /// The sampling temperature.
    pub temperature: Option<f64>,
    /// The name of the file, whose extension tells some servers the format.
    /// Only the last part of a path is sent. `None` is `audio`.
    pub filename: Option<String>,
}

/// Turns a recording into text.
pub trait SpeechTranscriber: Send + Sync {
    /// The text of `audio`, an encoded file.
    fn transcribe(
        &self,
        audio: Bytes,
        options: TranscribeOptions,
    ) -> GenAiFuture<'_, Transcription>;
}

/// The keyword arguments of [`SpeechSynthesizer::synthesize`].
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SynthesizeOptions {
    /// The language.
    pub language: Option<String>,
    /// The voice.
    pub speaker: Option<String>,
}

/// Turns a text into speech.
pub trait SpeechSynthesizer: Send + Sync {
    /// `text` as a WAV file.
    fn synthesize<'a>(
        &'a self,
        text: &'a str,
        options: SynthesizeOptions,
    ) -> GenAiFuture<'a, Bytes>;
}

/// The keyword arguments of
/// [`StreamingSpeechSynthesizer::synthesize_stream`].
#[derive(Clone, PartialEq, Eq, Default)]
pub struct SynthesizeStreamOptions {
    /// The language.
    pub language: Option<String>,
    /// The voice.
    pub speaker: Option<String>,
    /// A clip to clone the voice from, an encoded file.
    pub speaker_wav: Option<Bytes>,
}

impl fmt::Debug for SynthesizeStreamOptions {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("SynthesizeStreamOptions")
            .field("language", &self.language)
            .field("speaker", &self.speaker)
            .field(
                "speaker_wav_bytes",
                &self.speaker_wav.as_ref().map(Bytes::len),
            )
            .finish()
    }
}

/// Turns a text into speech while it is made.
pub trait StreamingSpeechSynthesizer: Send + Sync {
    /// `text` as 16-bit little-endian mono samples at 24 kHz, without a
    /// header. Every piece holds whole samples, so a player starts on the
    /// first one. Dropping the stream stops the synthesis.
    fn synthesize_stream(&self, text: &str, options: SynthesizeStreamOptions)
    -> GenAiStream<Bytes>;
}

/// Draws an image from a prompt: Python's `agents.SupportsImageGeneration`.
pub trait SupportsImageGeneration: Send + Sync {
    /// One or more images of `prompt`.
    fn generate<'a>(
        &'a self,
        prompt: &'a str,
        config: ImageGenerationConfig,
    ) -> GenAiFuture<'a, Vec<GeneratedImage>>;
}

/// Answers about images: Python's `agents.SupportsVisionGenerate`.
pub trait SupportsVisionGenerate: Send + Sync {
    /// The answer to `prompt` about `images`, each an encoded file.
    fn generate<'a>(&'a self, prompt: &'a str, images: Vec<Bytes>) -> GenAiFuture<'a, String>;
}

/// Searches the web and gives back a block of context for the prompt:
/// Python's `agents.SupportsWebRetrieve`.
pub trait SupportsWebRetrieve: Send + Sync {
    /// What at most `max_results` pages say about `query`; empty when
    /// nothing was found.
    fn retrieve<'a>(&'a self, query: &'a str, max_results: usize) -> GenAiFuture<'a, String>;
}
