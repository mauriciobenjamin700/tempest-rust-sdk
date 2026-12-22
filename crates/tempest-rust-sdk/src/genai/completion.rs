//! A structured reply that says what happened, and the parts of a message.

use std::fmt;

use serde::Serialize;
use serde_json::{Value, json};

use super::error::GenAiError;
use super::structured::parse_structured;
use super::tokens::TokenUsage;
use crate::encoding::encode_base64_standard;
use crate::python::repr_str;
use crate::schemas::input::Schema;

/// How much reasoning a call asks for, from cheapest to most thorough.
///
/// The spelling is Anthropic's; another provider's is translated.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Effort {
    /// `low`.
    Low,
    /// `medium`.
    Medium,
    /// `high`.
    High,
    /// `xhigh`.
    Xhigh,
    /// `max`.
    Max,
}

impl Effort {
    /// The effort as it goes on the wire.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
            Self::Xhigh => "xhigh",
            Self::Max => "max",
        }
    }
}

/// Why a call stopped, the same for every provider.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum StopReason {
    /// A natural stop.
    End,
    /// The reply was cut at the budget.
    MaxTokens,
    /// The model declined.
    Refusal,
    /// The model asked for a tool.
    ToolUse,
    /// Anything else; the provider's value is in
    /// [`StructuredCompletion::provider_stop_reason`].
    Other,
}

impl StopReason {
    /// The reason as Python spells it.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::End => "end",
            Self::MaxTokens => "max_tokens",
            Self::Refusal => "refusal",
            Self::ToolUse => "tool_use",
            Self::Other => "other",
        }
    }
}

/// The outcome of one
/// [`complete_structured`](super::StructuredCompletionBackend::complete_structured).
///
/// A refusal, a cut reply and one that is not a `T` were billed too, so the
/// usage and the text come whatever the outcome.
pub struct StructuredCompletion<T> {
    /// The value, or `None` when the model did not stop naturally or its
    /// reply is not a `T`.
    pub output: Option<T>,
    /// The reply as received.
    pub text: String,
    /// What the call cost, or `None` when the provider did not say.
    pub usage: Option<TokenUsage>,
    /// Why the model stopped.
    pub stop_reason: StopReason,
    /// The provider's own value (`end_turn`, `length`).
    pub provider_stop_reason: Option<String>,
    /// Why there is no `output` after a natural stop.
    pub error: Option<GenAiError>,
}

impl<T> StructuredCompletion<T> {
    /// Whether the call produced a value.
    #[must_use]
    pub const fn ok(&self) -> bool {
        self.output.is_some()
    }
}

impl<T> fmt::Debug for StructuredCompletion<T> {
    /// Everything but the reply: `output` and `text` can carry what the
    /// user sent.
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("StructuredCompletion")
            .field("ok", &self.ok())
            .field("usage", &self.usage)
            .field("stop_reason", &self.stop_reason)
            .field("provider_stop_reason", &self.provider_stop_reason)
            .field("error", &self.error)
            .finish_non_exhaustive()
    }
}

/// The keyword arguments of [`build_structured_completion`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BuildStructuredCompletionOptions {
    /// The reported usage.
    pub usage: Option<TokenUsage>,
    /// Why the model stopped.
    pub stop_reason: StopReason,
    /// The provider's own value.
    pub provider_stop_reason: Option<String>,
}

/// Assemble a [`StructuredCompletion`], reading the reply only after a
/// natural stop: half an object can satisfy a schema by accident when its
/// last fields have defaults.
#[must_use]
pub fn build_structured_completion<T: Schema>(
    text: String,
    options: BuildStructuredCompletionOptions,
) -> StructuredCompletion<T> {
    let (output, error): (Option<T>, Option<GenAiError>) = if options.stop_reason == StopReason::End
    {
        match parse_structured(&text) {
            Ok(output) => (Some(output), None),
            Err(error) => (None, Some(error)),
        }
    } else {
        (None, None)
    };
    StructuredCompletion {
        output,
        text,
        usage: options.usage,
        stop_reason: options.stop_reason,
        provider_stop_reason: options.provider_stop_reason,
        error,
    }
}

/// The part of an image: an `image_url` with the bytes in a `data:` URL,
/// the shape every backend reads.
///
/// ```
/// use tempest_rust_sdk::genai::{ChatMessage, image_part};
///
/// let turn: ChatMessage = ChatMessage::user(vec![
///     image_part(b"\x89PNG", "image/png"),
///     serde_json::json!({"type": "text", "text": "Read it."}),
/// ]);
/// assert_eq!(turn.text(), "Read it.");
/// ```
#[must_use]
pub fn image_part(data: &[u8], media_type: &str) -> Value {
    json!({
        "type": "image_url",
        "image_url": {
            "url": format!("data:{media_type};base64,{}", encode_base64_standard(data)),
        },
    })
}

/// The media type of a PDF.
pub const PDF_MEDIA_TYPE: &str = "application/pdf";

/// The media types [`document_part`] accepts. Plain text goes in a text
/// part.
pub const DOCUMENT_MEDIA_TYPES: [&str; 1] = [PDF_MEDIA_TYPE];

/// The name [`document_part`] sends when the caller gives none.
pub const DEFAULT_DOCUMENT_FILENAME: &str = "document.pdf";

/// The arguments of [`document_part`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DocumentPartOptions {
    /// One of [`DOCUMENT_MEDIA_TYPES`]. Default [`PDF_MEDIA_TYPE`].
    pub media_type: String,
    /// The name the model sees. Default [`DEFAULT_DOCUMENT_FILENAME`].
    pub filename: Option<String>,
}

impl Default for DocumentPartOptions {
    fn default() -> Self {
        Self {
            media_type: PDF_MEDIA_TYPE.to_owned(),
            filename: None,
        }
    }
}

/// The part of a document: an `OpenAI` `file` with the bytes in a `data:`
/// URL. The Anthropic generator translates it, and a provider without PDF
/// input refuses it before sending anything.
///
/// # Errors
///
/// [`GenAiError::Invalid`] for another media type or empty `data`.
pub fn document_part(data: &[u8], options: &DocumentPartOptions) -> Result<Value, GenAiError> {
    if !DOCUMENT_MEDIA_TYPES.contains(&options.media_type.as_str()) {
        let accepted: Vec<String> = DOCUMENT_MEDIA_TYPES
            .iter()
            .map(|kind| repr_str(kind))
            .collect();
        return Err(GenAiError::Invalid(format!(
            "document_part accepts [{}], got {}; send plain text as a text part.",
            accepted.join(", "),
            repr_str(&options.media_type)
        )));
    }
    if data.is_empty() {
        return Err(GenAiError::Invalid(
            "document_part got empty data.".to_owned(),
        ));
    }
    let filename: &str = options
        .filename
        .as_deref()
        .filter(|name| !name.is_empty())
        .unwrap_or(DEFAULT_DOCUMENT_FILENAME);
    Ok(json!({
        "type": "file",
        "file": {
            "filename": filename,
            "file_data": format!(
                "data:{};base64,{}",
                options.media_type,
                encode_base64_standard(data)
            ),
        },
    }))
}

/// Whether a content part is a document, the shape [`document_part`]
/// builds.
#[must_use]
pub fn is_document_part(part: &Value) -> bool {
    part.get("type").is_some_and(|kind| kind == "file")
}
