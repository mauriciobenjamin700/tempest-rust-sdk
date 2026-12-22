//! Ready-made tools over the backends of [`genai`](crate::genai).
//!
//! They chain by artifact name: `generate_image` registers `chart.png` on
//! the run, and `describe_image` reads those bytes back. Each takes a
//! `name`, so two of a kind can live together.

use std::sync::Arc;

use axum::body::Bytes;
use serde_json::{Map, Value, json};

use super::path_root::PathRoot;
use super::schemas::{AgentArtifact, ToolResult};
use super::tools::{AgentContext, AgentTool, AgentToolError};
use crate::genai::{
    GeneratedImage, ImageGenerationConfig, SpeechSynthesizer, SpeechTranscriber,
    SupportsImageGeneration, SupportsRetrieve, SupportsVisionGenerate, SupportsWebRetrieve,
    SynthesizeOptions, ToolError, TranscribeOptions, Transcription,
};
use crate::python::{is_truthy, str_value, strip};

/// The most passages or pages a model gets in one search, unless the tool's
/// own default is higher.
const MAX_SEARCH_RESULTS: usize = 50;

/// The longest text a lookup in a list accepts, in characters.
const MAX_LOOKUP_CHARS: usize = 2000;

/// The most denoising steps, as [`ImageGenerationConfig`] accepts.
const MAX_IMAGE_STEPS: i64 = 500;

/// How many characters of a text describe the artifact made from it.
const DESCRIPTION_CHARS: usize = 200;

/// Python's `str(arguments.get(name, ""))`.
fn text(arguments: &Map<String, Value>, name: &str) -> String {
    arguments.get(name).map(str_value).unwrap_or_default()
}

/// A text argument that is neither absent nor empty.
pub(super) fn present(arguments: &Map<String, Value>, name: &str) -> Option<String> {
    arguments
        .get(name)
        .filter(|value| is_truthy(value))
        .map(str_value)
}

fn required(arguments: &Map<String, Value>, name: &str) -> Result<String, AgentToolError> {
    let value: String = strip(&text(arguments, name)).to_owned();
    if value.is_empty() {
        return Err(AgentToolError::new(format!("'{name}' is required")));
    }
    Ok(value)
}

/// The text a lookup in a list starts from: [`required`], up to
/// [`MAX_LOOKUP_CHARS`]. Its cost grows with every word.
pub(super) fn lookup(arguments: &Map<String, Value>, name: &str) -> Result<String, AgentToolError> {
    let value: String = required(arguments, name)?;
    if value.chars().nth(MAX_LOOKUP_CHARS).is_some() {
        return Err(AgentToolError::new(format!(
            "'{name}' cannot have more than {MAX_LOOKUP_CHARS} characters"
        )));
    }
    Ok(value)
}

/// Python's `int(arguments[name])`, or `None` when it is absent or falsy.
#[allow(clippy::cast_possible_truncation)]
fn integer(arguments: &Map<String, Value>, name: &str) -> Result<Option<i64>, AgentToolError> {
    let Some(value) = arguments.get(name).filter(|value| is_truthy(value)) else {
        return Ok(None);
    };
    match value {
        Value::Bool(_) => Some(1),
        Value::Number(number) => number.as_i64().or_else(|| {
            number
                .as_f64()
                .filter(|float| float.abs() < 9e18)
                .map(|float| float.trunc() as i64)
        }),
        Value::String(text) => strip(text).parse::<i64>().ok(),
        _ => None,
    }
    .map(Some)
    .ok_or_else(|| AgentToolError::new(format!("'{name}' must be an integer")))
}

/// How many results a search asks for: what the model said, from 1 to
/// [`MAX_SEARCH_RESULTS`], or `default`.
pub(super) fn result_count(
    arguments: &Map<String, Value>,
    name: &str,
    default: usize,
) -> Result<usize, AgentToolError> {
    Ok(integer(arguments, name)?.map_or(default, |asked| {
        usize::try_from(asked)
            .unwrap_or(1)
            .clamp(1, MAX_SEARCH_RESULTS.max(default))
    }))
}

fn head(text: &str) -> String {
    text.chars().take(DESCRIPTION_CHARS).collect()
}

/// The bytes a media tool works on: an artifact of the run or, when the
/// tool has a root, a file under it.
async fn media(
    arguments: &Map<String, Value>,
    context: &AgentContext,
    root: Option<&PathRoot>,
) -> Result<Bytes, ToolError> {
    if let Some(name) = present(arguments, "artifact") {
        return Ok(context.require_artifact(&name)?.data);
    }
    let Some(path) = present(arguments, "path") else {
        return Err(AgentToolError::new(if root.is_some() {
            "provide either 'artifact' or 'path'"
        } else {
            "provide an 'artifact'"
        })
        .into());
    };
    let root: PathRoot = root
        .ok_or_else(|| {
            AgentToolError::new("reading files by 'path' is disabled; pass an 'artifact'")
        })?
        .clone();
    Ok(tokio::task::spawn_blocking(move || root.read(&path)).await??)
}

/// The schema of a media tool, showing `path` only when it works.
fn media_parameters(
    artifact_help: &str,
    path_help: &str,
    extra: (&str, &str),
    root: Option<&PathRoot>,
) -> Value {
    let mut properties: Map<String, Value> = Map::new();
    let mut property = |name: &str, help: &str| {
        properties.insert(
            name.to_owned(),
            json!({"type": "string", "description": help}),
        );
    };
    property("artifact", artifact_help);
    if root.is_some() {
        property("path", path_help);
    }
    property(extra.0, extra.1);
    json!({"type": "object", "properties": properties})
}

fn media_description(action: &str, root: Option<&PathRoot>) -> String {
    let source: &str = if root.is_some() {
        "Pass either 'artifact' (a name from an earlier step) or 'path'."
    } else {
        "Pass 'artifact' (a name from an earlier step)."
    };
    format!("{action} {source}")
}

/// The keyword arguments of [`generate_image_tool`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GenerateImageToolOptions {
    /// The name the model calls: `generate_image`.
    pub name: String,
    /// What it does, for the model.
    pub description: String,
    /// Denoising steps when the model asks for none. Set what the
    /// checkpoint wants: about 4 for a turbo model, 30 for a full one.
    pub default_steps: Option<i64>,
}

impl Default for GenerateImageToolOptions {
    fn default() -> Self {
        Self {
            name: "generate_image".to_owned(),
            description: "Draw an image from a text prompt and save it under a name. Use the \
                          returned name with other tools to inspect or send it."
                .to_owned(),
            default_steps: None,
        }
    }
}

/// A tool that draws an image and registers it on the run.
#[must_use]
pub fn generate_image_tool(
    image_generator: Arc<dyn SupportsImageGeneration>,
    options: GenerateImageToolOptions,
) -> AgentTool {
    let name: Arc<str> = Arc::from(options.name.as_str());
    let default_steps: Option<i64> = options.default_steps;
    AgentTool::new(
        options.name,
        options.description,
        json!({
            "type": "object",
            "properties": {
                "prompt": {"type": "string", "description": "What to draw."},
                "filename": {"type": "string", "description": "Name to store the image under."},
                "steps": {
                    "type": "integer",
                    "description": "Denoising steps; leave unset for the default.",
                },
                "seed": {"type": "integer", "description": "Seed for a reproducible image."},
            },
            "required": ["prompt"],
        }),
        move |arguments, context| {
            let generator: Arc<dyn SupportsImageGeneration> = Arc::clone(&image_generator);
            let name: Arc<str> = Arc::clone(&name);
            async move {
                let prompt: String = required(&arguments, "prompt")?;
                let steps: Option<i64> = if arguments.contains_key("steps") {
                    integer(&arguments, "steps")?
                } else {
                    default_steps
                };
                if steps.is_some_and(|steps| !(1..=MAX_IMAGE_STEPS).contains(&steps)) {
                    return Err(AgentToolError::new(format!(
                        "'steps' must be between 1 and {MAX_IMAGE_STEPS}"
                    ))
                    .into());
                }
                let config: ImageGenerationConfig = ImageGenerationConfig {
                    steps,
                    seed: integer(&arguments, "seed")?,
                    ..ImageGenerationConfig::default()
                };
                let image: GeneratedImage = generator
                    .generate(&prompt, config)
                    .await?
                    .into_iter()
                    .next()
                    .ok_or_else(|| ToolError::new("IndexError", "the engine drew no image"))?;
                let requested: Option<String> = present(&arguments, "filename").map(|filename| {
                    if filename.contains('.') {
                        filename
                    } else {
                        format!("{filename}.{}", image.image_format)
                    }
                });
                let filename: String = context.claim_artifact_name(
                    requested.as_deref(),
                    &format!("{name}-{}.{}", context.artifact_count(), image.image_format),
                )?;
                let media_type: &str = match image.image_format.as_str() {
                    "jpeg" | "jpg" => "image/jpeg",
                    "webp" => "image/webp",
                    _ => "image/png",
                };
                Ok(ToolResult::new(&format!(
                    "Generated {filename} ({}x{}, seed {}).",
                    image.width, image.height, image.seed
                ))
                .with_artifact(
                    AgentArtifact::new(&filename, media_type, image.data).with_description(&prompt),
                ))
            }
        },
    )
}

/// The keyword arguments of [`describe_image_tool`].
#[derive(Debug, Clone)]
pub struct DescribeImageToolOptions {
    /// The name the model calls: `describe_image`.
    pub name: String,
    /// What it does, for the model; `None` is a text that mentions `path`
    /// only when there is a root.
    pub description: Option<String>,
    /// The directory the model may name files of. `None`, the default,
    /// leaves it the artifacts of the run alone.
    pub path_root: Option<PathRoot>,
}

impl Default for DescribeImageToolOptions {
    fn default() -> Self {
        Self {
            name: "describe_image".to_owned(),
            description: None,
            path_root: None,
        }
    }
}

/// A tool that answers a question about an image.
#[must_use]
pub fn describe_image_tool(
    vision_generator: Arc<dyn SupportsVisionGenerate>,
    options: DescribeImageToolOptions,
) -> AgentTool {
    let root: Option<PathRoot> = options.path_root;
    let description: String = options.description.unwrap_or_else(|| {
        media_description(
            "Look at an image and answer a question about it.",
            root.as_ref(),
        )
    });
    AgentTool::new(
        options.name,
        description,
        media_parameters(
            "Name of an image produced earlier.",
            "Path to an image, relative to the allowed directory.",
            ("question", "What to ask about the image."),
            root.as_ref(),
        ),
        move |arguments, context| {
            let generator: Arc<dyn SupportsVisionGenerate> = Arc::clone(&vision_generator);
            let root: Option<PathRoot> = root.clone();
            async move {
                let image: Bytes = media(&arguments, &context, root.as_ref()).await?;
                let question: String = present(&arguments, "question")
                    .unwrap_or_else(|| "Describe this image.".to_owned());
                Ok(generator.generate(&question, vec![image]).await?)
            }
        },
    )
}

/// The keyword arguments of [`transcribe_audio_tool`].
#[derive(Debug, Clone)]
pub struct TranscribeAudioToolOptions {
    /// The name the model calls: `transcribe_audio`.
    pub name: String,
    /// What it does, for the model; `None` as in
    /// [`DescribeImageToolOptions::description`].
    pub description: Option<String>,
    /// As in [`DescribeImageToolOptions::path_root`].
    pub path_root: Option<PathRoot>,
}

impl Default for TranscribeAudioToolOptions {
    fn default() -> Self {
        Self {
            name: "transcribe_audio".to_owned(),
            description: None,
            path_root: None,
        }
    }
}

/// A tool that turns a recording into text, with the language in brackets
/// before it when the engine reports one.
#[must_use]
pub fn transcribe_audio_tool(
    speech_to_text: Arc<dyn SpeechTranscriber>,
    options: TranscribeAudioToolOptions,
) -> AgentTool {
    let root: Option<PathRoot> = options.path_root;
    let description: String = options.description.unwrap_or_else(|| {
        media_description(
            "Transcribe speech from an audio file into text.",
            root.as_ref(),
        )
    });
    AgentTool::new(
        options.name,
        description,
        media_parameters(
            "Name of an audio clip from an earlier step.",
            "Path to an audio file, relative to the allowed directory.",
            ("language", "Language hint (e.g. 'pt'); omit to detect."),
            root.as_ref(),
        ),
        move |arguments, context| {
            let speech_to_text: Arc<dyn SpeechTranscriber> = Arc::clone(&speech_to_text);
            let root: Option<PathRoot> = root.clone();
            async move {
                let audio: Bytes = media(&arguments, &context, root.as_ref()).await?;
                let options: TranscribeOptions = TranscribeOptions {
                    language: present(&arguments, "language"),
                    ..TranscribeOptions::default()
                };
                let result: Transcription = speech_to_text.transcribe(audio, options).await?;
                Ok(if result.language.is_empty() {
                    result.text
                } else {
                    format!("[{}] {}", result.language, result.text)
                })
            }
        },
    )
}

/// The keyword arguments of [`speak_tool`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpeakToolOptions {
    /// The name the model calls: `speak`.
    pub name: String,
    /// What it does, for the model.
    pub description: String,
}

impl Default for SpeakToolOptions {
    fn default() -> Self {
        Self {
            name: "speak".to_owned(),
            description: "Turn text into spoken audio and save it under a name. Use it when the \
                          answer should be heard rather than read."
                .to_owned(),
        }
    }
}

/// A tool that says a text into a WAV artifact.
#[must_use]
pub fn speak_tool(
    text_to_speech: Arc<dyn SpeechSynthesizer>,
    options: SpeakToolOptions,
) -> AgentTool {
    let name: Arc<str> = Arc::from(options.name.as_str());
    AgentTool::new(
        options.name,
        options.description,
        json!({
            "type": "object",
            "properties": {
                "text": {"type": "string", "description": "What to say."},
                "filename": {"type": "string", "description": "Name to store the audio under."},
                "language": {
                    "type": "string",
                    "description": "Language or preset for the voice.",
                },
            },
            "required": ["text"],
        }),
        move |arguments, context| {
            let text_to_speech: Arc<dyn SpeechSynthesizer> = Arc::clone(&text_to_speech);
            let name: Arc<str> = Arc::clone(&name);
            async move {
                let text: String = required(&arguments, "text")?;
                let options: SynthesizeOptions = SynthesizeOptions {
                    language: present(&arguments, "language"),
                    speaker: None,
                };
                let wav: Bytes = text_to_speech.synthesize(&text, options).await?;
                let requested: Option<String> = present(&arguments, "filename").map(|filename| {
                    let stem: &str = filename.strip_suffix(".wav").unwrap_or(&filename);
                    format!("{stem}.wav")
                });
                let filename: String = context.claim_artifact_name(
                    requested.as_deref(),
                    &format!("{name}-{}.wav", context.artifact_count()),
                )?;
                Ok(ToolResult::new(&format!(
                    "Spoke {} characters into {filename}.",
                    text.chars().count()
                ))
                .with_artifact(
                    AgentArtifact::new(&filename, "audio/wav", wav).with_description(&head(&text)),
                ))
            }
        },
    )
}

/// The keyword arguments of [`retrieve_tool`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RetrieveToolOptions {
    /// The name the model calls: `search_documents`.
    pub name: String,
    /// What it does, for the model.
    pub description: String,
    /// Passages when the model asks for no number. Default 5. The model
    /// gets at most 50, or this when it is higher.
    pub top_k: usize,
}

impl Default for RetrieveToolOptions {
    fn default() -> Self {
        Self {
            name: "search_documents".to_owned(),
            description: "Search the indexed document corpus and return the passages that best \
                          match a question."
                .to_owned(),
            top_k: 5,
        }
    }
}

/// A tool that searches a corpus.
#[must_use]
pub fn retrieve_tool(
    retriever: Arc<dyn SupportsRetrieve>,
    options: RetrieveToolOptions,
) -> AgentTool {
    let default: usize = options.top_k;
    AgentTool::new(
        options.name,
        options.description,
        json!({
            "type": "object",
            "properties": {
                "query": {"type": "string", "description": "What to look for."},
                "top_k": {"type": "integer", "description": "How many passages to return."},
            },
            "required": ["query"],
        }),
        move |arguments, _context| {
            let retriever: Arc<dyn SupportsRetrieve> = Arc::clone(&retriever);
            async move {
                let query: String = required(&arguments, "query")?;
                let top_k: usize = result_count(&arguments, "top_k", default)?;
                let block: String = retriever.retrieve(&query, Some(top_k)).await?;
                Ok(if block.is_empty() {
                    "No matching passages.".to_owned()
                } else {
                    block
                })
            }
        },
    )
}

/// The keyword arguments of [`web_search_tool`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WebSearchToolOptions {
    /// The name the model calls: `search_web`.
    pub name: String,
    /// What it does, for the model.
    pub description: String,
    /// Pages when the model asks for no number. Default 3, with the ceiling
    /// of [`RetrieveToolOptions::top_k`].
    pub max_results: usize,
}

impl Default for WebSearchToolOptions {
    fn default() -> Self {
        Self {
            name: "search_web".to_owned(),
            description: "Search the web and return the extracted text of the top results. Use \
                          it for facts that may have changed recently."
                .to_owned(),
            max_results: 3,
        }
    }
}

/// A tool that searches the web.
///
/// What it returns was written by strangers and goes into the
/// conversation: do not give the same agent a tool with effects you would
/// not let a web page ask for.
#[must_use]
pub fn web_search_tool(
    web_search: Arc<dyn SupportsWebRetrieve>,
    options: WebSearchToolOptions,
) -> AgentTool {
    let default: usize = options.max_results;
    AgentTool::new(
        options.name,
        options.description,
        json!({
            "type": "object",
            "properties": {
                "query": {"type": "string", "description": "What to search for."},
                "max_results": {"type": "integer", "description": "How many results to read."},
            },
            "required": ["query"],
        }),
        move |arguments, _context| {
            let web_search: Arc<dyn SupportsWebRetrieve> = Arc::clone(&web_search);
            async move {
                let query: String = required(&arguments, "query")?;
                let max_results: usize = result_count(&arguments, "max_results", default)?;
                let block: String = web_search.retrieve(&query, max_results).await?;
                Ok(if block.is_empty() {
                    "No results.".to_owned()
                } else {
                    block
                })
            }
        },
    )
}

/// The keyword arguments of [`save_artifact_tool`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SaveArtifactToolOptions {
    /// The name the model calls: `save_text`.
    pub name: String,
    /// What it does, for the model.
    pub description: String,
}

impl Default for SaveArtifactToolOptions {
    fn default() -> Self {
        Self {
            name: "save_text".to_owned(),
            description: "Save a block of text as a named file the caller will receive.".to_owned(),
        }
    }
}

/// A tool that saves a text as an artifact: the last step of a run whose
/// product is a document. Nothing is written to disk.
#[must_use]
pub fn save_artifact_tool(options: SaveArtifactToolOptions) -> AgentTool {
    AgentTool::new(
        options.name,
        options.description,
        json!({
            "type": "object",
            "properties": {
                "content": {"type": "string", "description": "The text to save."},
                "filename": {"type": "string", "description": "Name to store it under."},
            },
            "required": ["content"],
        }),
        move |arguments, context| std::future::ready(save(&arguments, &context)),
    )
}

fn save(arguments: &Map<String, Value>, context: &AgentContext) -> Result<ToolResult, ToolError> {
    let body: String = text(arguments, "content");
    if body.is_empty() {
        return Err(AgentToolError::new("'content' is required").into());
    }
    let filename: String = context.claim_artifact_name(
        present(arguments, "filename").as_deref(),
        &format!("note-{}.txt", context.artifact_count()),
    )?;
    let characters: usize = body.chars().count();
    let description: String = head(&body);
    Ok(
        ToolResult::new(&format!("Saved {characters} characters to {filename}.")).with_artifact(
            AgentArtifact::new(&filename, "text/plain; charset=utf-8", body)
                .with_description(&description),
        ),
    )
}
