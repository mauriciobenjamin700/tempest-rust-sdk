//! What was retrieved, as one block of a prompt: the port of
//! `tempest_fastapi_sdk.genai.rag.context`.

use super::schemas::{Chunk, SearchResult};
use crate::python::{is_python_whitespace, strip};

/// One source of [`build_context`]: a web result or a corpus chunk. Both
/// kinds may be mixed in one call.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ContextSource<'a> {
    /// A web result: its extracted content, or its snippet without one.
    Web(&'a SearchResult),
    /// A chunk of a document.
    Chunk(&'a Chunk),
}

impl<'a> From<&'a SearchResult> for ContextSource<'a> {
    fn from(result: &'a SearchResult) -> Self {
        Self::Web(result)
    }
}

impl<'a> From<&'a Chunk> for ContextSource<'a> {
    fn from(chunk: &'a Chunk) -> Self {
        Self::Chunk(chunk)
    }
}

impl ContextSource<'_> {
    /// The text of the source, truncated unless `long_text`.
    fn body(&self, options: ContextOptions) -> String {
        let text: &str = strip(match self {
            Self::Web(result) if result.content.is_empty() => &result.snippet,
            Self::Web(result) => &result.content,
            Self::Chunk(chunk) => &chunk.text,
        });
        match text.char_indices().nth(options.max_chars) {
            Some((end, _)) if !options.long_text => {
                format!("{} …", text[..end].trim_end_matches(is_python_whitespace))
            }
            _ => text.to_owned(),
        }
    }

    /// The citation label of the source.
    fn label(&self) -> String {
        match self {
            Self::Web(result) => {
                let title: &str = if result.title.is_empty() {
                    &result.url
                } else {
                    &result.title
                };
                format!("{title} ({})", result.url)
            }
            Self::Chunk(chunk) => chunk.page.map_or_else(
                || chunk.source.clone(),
                |page| format!("{} (page {page})", chunk.source),
            ),
        }
    }
}

/// The keyword arguments of [`build_context`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ContextOptions {
    /// Include each body whole; `false` cuts it at `max_chars`.
    pub long_text: bool,
    /// Most characters per source when `long_text` is off.
    pub max_chars: usize,
}

impl Default for ContextOptions {
    fn default() -> Self {
        Self {
            long_text: true,
            max_chars: 2000,
        }
    }
}

/// Render `sources` into one block for a model: the question, then each
/// source numbered, labeled with its origin and delimited by `---`.
///
/// ```
/// use tempest_rust_sdk::genai::rag::{Chunk, ContextOptions, build_context};
///
/// let chunks = [Chunk::new("Refunds take 7 days.", "manual.pdf", 0)];
/// let context = build_context("How long?", &chunks, ContextOptions::default());
/// assert!(context.contains("[1] manual.pdf\nRefunds take 7 days."));
/// ```
#[must_use]
pub fn build_context<'a, S: Into<ContextSource<'a>>>(
    question: &str,
    sources: impl IntoIterator<Item = S>,
    options: ContextOptions,
) -> String {
    let sources: Vec<ContextSource<'a>> = sources.into_iter().map(Into::into).collect();
    if sources.is_empty() {
        return format!("Question: {question}\n\nNo sources were retrieved for this question.");
    }
    let mut parts: Vec<String> = vec![
        format!("Question: {question}"),
        String::new(),
        format!(
            "Below are {} sources retrieved to answer this question. Each is delimited by \
             `---`. Use them as ground truth; cite the source when relevant.",
            sources.len()
        ),
        String::new(),
    ];
    for (position, source) in sources.iter().enumerate() {
        parts.push("---".to_owned());
        parts.push(format!("[{}] {}", position + 1, source.label()));
        parts.push(source.body(options));
        parts.push(String::new());
    }
    parts.push("---".to_owned());
    parts.join("\n")
}
