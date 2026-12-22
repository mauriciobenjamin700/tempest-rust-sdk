//! JSON read out of a reply: the fences and the prose around it tolerated,
//! one stray bracket at the end too.

use std::fmt;

use serde_json::{Map, Value};

use super::error::GenAiError;
use super::protocols::{GenerationOptions, SupportsGenerate};
use super::schemas::GenerationConfig;
use crate::python::{is_python_whitespace, strip};
use crate::schemas::input::Schema;

const FENCE: &str = "```";

/// Skip a case-insensitive `json` and the whitespace after it.
fn after_fence(text: &str) -> &str {
    let text: &str = match text.get(..4) {
        Some(tag) if tag.eq_ignore_ascii_case("json") => &text[4..],
        _ => text,
    };
    text.trim_start_matches(is_python_whitespace)
}

/// The reply without its Markdown fence, whether it wraps the whole reply
/// or sits between two sentences.
fn unfence(text: &str) -> &str {
    let mut stripped: &str = strip(text);
    if let Some(rest) = stripped.strip_prefix(FENCE) {
        stripped = after_fence(rest);
    }
    if let Some(rest) = stripped.strip_suffix(FENCE) {
        stripped = rest.trim_end_matches(is_python_whitespace);
    }
    let Some((_, block)) = stripped.split_once(FENCE) else {
        return stripped;
    };
    let block: &str = after_fence(block);
    block.split_once(FENCE).map_or(stripped, |(content, _)| {
        content.trim_end_matches(is_python_whitespace)
    })
}

/// The first balanced span from `opener` to `closer`, brackets inside a
/// JSON string not counted. `None` when it never opens or never closes.
fn balanced_span(text: &str, opener: u8, closer: u8) -> Option<&str> {
    let start: usize = text.bytes().position(|byte| byte == opener)?;
    let mut depth: usize = 0;
    let mut in_string: bool = false;
    let mut escaped: bool = false;
    for (index, byte) in text.bytes().enumerate().skip(start) {
        if in_string {
            if escaped {
                escaped = false;
            } else if byte == b'\\' {
                escaped = true;
            } else if byte == b'"' {
                in_string = false;
            }
        } else if byte == b'"' {
            in_string = true;
        } else if byte == opener {
            depth += 1;
        } else if byte == closer {
            depth -= 1;
            if depth == 0 {
                return text.get(start..=index);
            }
        }
    }
    None
}

fn decode_span(text: &str, opener: u8, closer: u8) -> Option<Value> {
    serde_json::from_str(balanced_span(text, opener, closer)?).ok()
}

/// Read a reply into a `T`.
///
/// ```
/// use tempest_rust_sdk::Schema;
/// use tempest_rust_sdk::genai::{GenAiError, parse_structured};
///
/// #[derive(Schema)]
/// struct Intent {
///     name: String,
/// }
///
/// let reply: &str = "Here it is:\n```json\n{\"name\": \"refund\"}\n```";
/// let intent: Intent = parse_structured(reply)?;
/// assert_eq!(intent.name, "refund");
/// # Ok::<(), GenAiError>(())
/// ```
///
/// # Errors
///
/// [`GenAiError::NoJson`] when the reply holds no object, and
/// [`GenAiError::Schema`] when it holds one that is not a `T`.
pub fn parse_structured<T: Schema>(text: &str) -> Result<T, GenAiError> {
    let unfenced: &str = unfence(text);
    let decoded: Value = if let Ok(whole) = serde_json::from_str(unfenced) {
        whole
    } else if unfenced.contains('{') {
        decode_span(unfenced, b'{', b'}').ok_or(GenAiError::NoJson(
            "could not parse a JSON object from the model output",
        ))?
    } else {
        return Err(GenAiError::NoJson(
            "no JSON object found in the model output",
        ));
    };
    T::model_validate(&decoded).map_err(GenAiError::Schema)
}

/// The JSON array of a reply, or `None` when it holds none.
///
/// `None` is the signal to generate again; an empty list is an answer.
#[must_use]
pub fn extract_json_list(text: &str) -> Option<Vec<Value>> {
    let unfenced: &str = unfence(text);
    if let Ok(Value::Array(items)) = serde_json::from_str(unfenced) {
        return Some(items);
    }
    match decode_span(unfenced, b'[', b']')? {
        Value::Array(items) => Some(items),
        _ => None,
    }
}

/// The JSON object of a reply, or `None` when it holds none.
#[must_use]
pub fn extract_json_object(text: &str) -> Option<Map<String, Value>> {
    let unfenced: &str = unfence(text);
    if let Ok(Value::Object(object)) = serde_json::from_str(unfenced) {
        return Some(object);
    }
    match decode_span(unfenced, b'{', b'}')? {
        Value::Object(object) => Some(object),
        _ => None,
    }
}

fn validated<T: Schema>(items: &[Value], skip_invalid: bool) -> Result<Vec<T>, GenAiError> {
    let mut parsed: Vec<T> = Vec::with_capacity(items.len());
    for item in items {
        match T::model_validate(item) {
            Ok(value) => parsed.push(value),
            Err(_) if skip_invalid => {}
            Err(error) => return Err(GenAiError::Schema(error)),
        }
    }
    Ok(parsed)
}

/// Read a reply into a list of `T`. With `skip_invalid`, an item that is
/// not a `T` is dropped instead of failing the whole list.
///
/// # Errors
///
/// [`GenAiError::NoJson`] when the reply holds no array, and
/// [`GenAiError::Schema`] for the first bad item.
pub fn parse_structured_list<T: Schema>(
    text: &str,
    skip_invalid: bool,
) -> Result<Vec<T>, GenAiError> {
    let items: Vec<Value> = extract_json_list(text).ok_or(GenAiError::NoJson(
        "no JSON array found in the model output",
    ))?;
    validated(&items, skip_invalid)
}

/// How many characters of the last reply [`StructuredFormatError`] keeps.
const LAST_OUTPUT_CHARS: usize = 500;

/// The model never wrote a JSON array within the attempts it had.
#[derive(Clone, PartialEq, Eq)]
pub struct StructuredFormatError {
    /// Generations spent.
    pub attempts: u32,
    /// The start of the last reply. `Display` and `Debug` leave it out.
    pub last_output: String,
}

impl StructuredFormatError {
    fn new(attempts: u32, last_output: &str) -> Self {
        Self {
            attempts,
            last_output: last_output.chars().take(LAST_OUTPUT_CHARS).collect(),
        }
    }
}

impl fmt::Display for StructuredFormatError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "no JSON array after {} attempt(s)",
            self.attempts
        )
    }
}

impl fmt::Debug for StructuredFormatError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("StructuredFormatError")
            .field("attempts", &self.attempts)
            .finish_non_exhaustive()
    }
}

impl std::error::Error for StructuredFormatError {}

/// The keyword arguments of [`generate_structured_list`].
#[derive(Debug, Clone, PartialEq)]
pub struct GenerateStructuredListOptions {
    /// Base parameters; the temperature is replaced on each attempt.
    pub config: Option<GenerationConfig>,
    /// Generations to spend before giving up. Default `3`.
    pub max_attempts: u32,
    /// Added to the temperature on each retry, from `0`. Default `0.2`.
    pub temperature_step: f64,
    /// Drop an item that is not a `T` instead of failing. Default `true`.
    pub skip_invalid: bool,
}

impl Default for GenerateStructuredListOptions {
    fn default() -> Self {
        Self {
            config: None,
            max_attempts: 3,
            temperature_step: 0.2,
            skip_invalid: true,
        }
    }
}

/// Generate a list of `T`, trying again when the reply holds no array.
///
/// The first attempt is at temperature `0`, the most reliable one; each
/// retry raises it, since a greedy generation repeats itself. An array with
/// a bad item is not a failed attempt: `skip_invalid` decides.
///
/// # Errors
///
/// [`GenAiError::Format`] when no attempt produced an array,
/// [`GenAiError::Schema`] for a bad item without `skip_invalid`, and what
/// the backend fails with.
pub async fn generate_structured_list<T: Schema>(
    backend: &(impl SupportsGenerate + ?Sized),
    prompt: &str,
    options: GenerateStructuredListOptions,
) -> Result<Vec<T>, GenAiError> {
    if options.max_attempts < 1 {
        return Err(GenAiError::Invalid(
            "max_attempts must be at least 1".to_owned(),
        ));
    }
    let mut raw: String = String::new();
    for attempt in 0..options.max_attempts {
        let config: GenerationConfig = GenerationConfig {
            temperature: Some(options.temperature_step * f64::from(attempt)),
            ..options.config.clone().unwrap_or_default()
        };
        raw = backend
            .generate(prompt, GenerationOptions::from(config))
            .await?;
        if let Some(items) = extract_json_list(&raw) {
            return validated(&items, options.skip_invalid);
        }
    }
    Err(StructuredFormatError::new(options.max_attempts, &raw).into())
}
