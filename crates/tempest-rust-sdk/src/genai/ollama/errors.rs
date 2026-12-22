//! What the daemon answers when it fails: Python's `OllamaError` and its
//! subclasses.

use std::fmt;

use serde_json::Value;

use super::{Body, ThinkLevel};
use crate::genai::GenAiError;
use crate::python::{is_truthy, repr_str, str_value};

/// In the daemon's message for `think` on a model without it (Ollama
/// 0.30.11: `"ministral-3:14b" does not support thinking`).
const THINKING_UNSUPPORTED: &str = "does not support thinking";

/// The `type` the daemon names when `truncate: false` meets a prompt longer
/// than the window. It comes in a JSON document inside the `error` string.
const CONTEXT_EXCEEDED: &str = "exceed_context_size_error";

/// Where the daemon starts repeating what the model wrote, in
/// `error parsing tool call: raw='...'`.
const RAW_OUTPUT: &str = "raw=";

/// How many characters of a refused reply are kept.
const CONTENT_CHARS: usize = 500;

/// Why an [`OllamaError`] happened: Python's subclasses, and the failures
/// that Python raises as `HTTPStatusError`, `ValueError` or not at all.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum OllamaErrorKind {
    /// An `{"error": ...}` object on a `200` or in the middle of a stream:
    /// a runner that crashed, memory that ran out. Python's `OllamaError`.
    Daemon,
    /// Any other status that is not `2xx`. `404` is a model that was not
    /// pulled. Python's `httpx.HTTPStatusError`.
    Status(u16),
    /// The model does not think and the request set `think`: leave it as
    /// `None`. Python's `OllamaThinkingUnsupportedError`.
    ThinkingUnsupported,
    /// The prompt is longer than the window and `truncate` was `false`:
    /// raise `num_ctx` or shorten it. Python's
    /// `OllamaContextExceededError`.
    ContextExceeded {
        /// Tokens the daemon counted in the prompt, when it said.
        prompt_tokens: Option<u64>,
        /// The window the request ran with, when it said.
        context_window: Option<u64>,
    },
    /// The reply to a structured call holds no JSON object, so the daemon
    /// did not apply the schema; [`OllamaError::content`] has its start.
    /// Python's `OllamaFormatIgnoredError`.
    FormatIgnored {
        /// The `think` the request carried. `false` makes some models
        /// ignore the schema.
        think: Option<ThinkLevel>,
    },
    /// The reply to
    /// [`generate_structured`](super::OllamaGenerator::generate_structured)
    /// is empty. Python's `ValueError`.
    NoContent,
    /// The stream ended before the line that says it is done. The pieces
    /// already read are an unfinished reply.
    Interrupted,
    /// The daemon answered `200` with something that is not a reply of its
    /// API.
    Malformed,
}

/// The Ollama daemon failed.
///
/// `Display` and `Debug` leave out what the model wrote.
#[derive(Clone, PartialEq, Eq)]
pub struct OllamaError {
    /// What failed.
    pub kind: OllamaErrorKind,
    /// The model the request was for.
    pub model: String,
    /// The daemon's message; empty when it sent none. It may repeat a tool
    /// call the model wrote, which `Display` cuts.
    pub detail: String,
    /// The start of the reply (500 characters), for
    /// [`OllamaErrorKind::FormatIgnored`].
    pub content: Option<String>,
}

impl OllamaError {
    pub(super) fn new(
        kind: OllamaErrorKind,
        model: impl Into<String>,
        detail: impl Into<String>,
    ) -> Self {
        Self {
            kind,
            model: model.into(),
            detail: detail.into(),
            content: None,
        }
    }

    pub(super) fn format_ignored(model: &str, content: &str, think: Option<ThinkLevel>) -> Self {
        let mut detail: String =
            "the reply holds no JSON object, so the format constraint was not applied".to_owned();
        if think == Some(ThinkLevel::Off) {
            detail.push_str(
                "; think=False makes some models ignore format (measured: ornith:35b), so omit \
                 think or set it to True for this model",
            );
        }
        Self {
            content: Some(content.chars().take(CONTENT_CHARS).collect()),
            ..Self::new(OllamaErrorKind::FormatIgnored { think }, model, detail)
        }
    }

    pub(super) fn no_content(model: &str, eval_count: Option<&Value>) -> Self {
        Self::new(
            OllamaErrorKind::NoContent,
            model,
            format!(
                "model {model} answered with no content (eval_count={}); check that the model \
                 supports constrained structured output",
                eval_count.map_or_else(|| "None".to_owned(), str_value)
            ),
        )
    }

    pub(super) fn interrupted(model: &str) -> Self {
        Self::new(
            OllamaErrorKind::Interrupted,
            model,
            "the stream ended before the daemon said the reply was done",
        )
    }

    pub(super) fn malformed(model: &str, detail: impl Into<String>) -> Self {
        Self::new(OllamaErrorKind::Malformed, model, detail)
    }

    /// The error of a status that is not `2xx`: a refusal known by name, or
    /// the status with the daemon's message.
    pub(super) fn from_status(model: &str, status: u16, body: &[u8]) -> Self {
        let error: Option<Value> = match serde_json::from_slice(body) {
            Ok(Value::Object(mut body)) => body.remove("error"),
            _ => None,
        };
        let detail: String = error
            .as_ref()
            .filter(|error| is_truthy(error))
            .map(str_value)
            .unwrap_or_default();
        if !matches!(error, Some(Value::String(_))) {
            return Self::new(OllamaErrorKind::Status(status), model, detail);
        }
        if detail.contains(THINKING_UNSUPPORTED) {
            return Self::new(OllamaErrorKind::ThinkingUnsupported, model, detail);
        }
        if detail.contains(CONTEXT_EXCEEDED) {
            return Self::context_exceeded(model, detail);
        }
        Self::new(OllamaErrorKind::Status(status), model, detail)
    }

    /// The daemon's overflow refusal: the sizes come from the document
    /// inside `error`, when it parses.
    fn context_exceeded(model: &str, error: String) -> Self {
        let inner: Value = serde_json::from_str(&error).unwrap_or_default();
        let details: &Value = &inner["error"];
        Self::new(
            OllamaErrorKind::ContextExceeded {
                prompt_tokens: details["n_prompt_tokens"].as_u64(),
                context_window: details["n_ctx"].as_u64(),
            },
            model,
            details["message"].as_str().map_or(error, str::to_owned),
        )
    }

    /// Refuse a reply, or a line of a stream, that carries an `error`.
    pub(super) fn check(model: &str, body: &Body) -> Result<(), Self> {
        match body.get("error").filter(|error| is_truthy(error)) {
            Some(error) => Err(Self::new(OllamaErrorKind::Daemon, model, str_value(error))),
            None => Ok(()),
        }
    }

    /// The message without what the model wrote.
    fn shown_detail(&self) -> &str {
        self.detail
            .split_once(RAW_OUTPUT)
            .map_or(self.detail.as_str(), |(before, _)| {
                before.trim_end_matches([' ', ':', ','])
            })
    }
}

impl fmt::Display for OllamaError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let model: String = repr_str(&self.model);
        let detail: &str = self.shown_detail();
        match self.kind {
            OllamaErrorKind::ThinkingUnsupported => write!(
                formatter,
                "Ollama model {model} does not support thinking ({detail}); leave think=None for \
                 this model"
            ),
            OllamaErrorKind::ContextExceeded {
                prompt_tokens,
                context_window,
            } => {
                let sizes: String = match (prompt_tokens, context_window) {
                    (Some(tokens), Some(window)) => {
                        format!("the prompt has {tokens} tokens and the context window {window}")
                    }
                    _ => detail.to_owned(),
                };
                write!(
                    formatter,
                    "Ollama model {model} refused a prompt longer than its context window \
                     ({sizes}) because truncate=False; raise num_ctx or shorten the prompt"
                )
            }
            OllamaErrorKind::Status(status) => {
                write!(formatter, "Ollama answered {status} for model {model}")?;
                if detail.is_empty() {
                    Ok(())
                } else {
                    write!(formatter, ": {detail}")
                }
            }
            OllamaErrorKind::NoContent => formatter.write_str(detail),
            OllamaErrorKind::Daemon
            | OllamaErrorKind::FormatIgnored { .. }
            | OllamaErrorKind::Interrupted
            | OllamaErrorKind::Malformed => {
                write!(formatter, "Ollama error for model {model}: {detail}")
            }
        }
    }
}

impl fmt::Debug for OllamaError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("OllamaError")
            .field("kind", &self.kind)
            .field("message", &self.to_string())
            .finish_non_exhaustive()
    }
}

impl std::error::Error for OllamaError {}

impl From<OllamaError> for GenAiError {
    fn from(error: OllamaError) -> Self {
        Self::Ollama(Box::new(error))
    }
}
