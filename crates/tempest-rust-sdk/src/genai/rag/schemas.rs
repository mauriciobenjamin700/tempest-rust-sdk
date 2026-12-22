//! The records of the RAG layer: the port of
//! `tempest_fastapi_sdk.genai.rag.schemas`.

use std::collections::BTreeSet;

use indexmap::IndexMap;
use serde::Serialize;

use super::error::{RagError, invalid};
use crate::encoding::sha256_hex;

/// One source returned by a web search backend.
///
/// Parsing one from JSON trims its strings, as the Python model does.
#[derive(Debug, Clone, Default, PartialEq, Serialize, crate::Schema)]
pub struct SearchResult {
    /// Page title reported by the search engine.
    #[schema(default)]
    pub title: String,
    /// URL of the source.
    pub url: String,
    /// Short summary from the search engine.
    #[schema(default)]
    pub snippet: String,
    /// Full page body once extracted; empty until then, or when the
    /// extraction failed.
    #[schema(default)]
    pub content: String,
    /// Relevance score, when the backend gives one.
    pub score: Option<f64>,
}

/// The text of one page of a PDF. The SDK reads no PDF; a reader of yours
/// fills it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, crate::Schema)]
pub struct PdfPage {
    /// 1-based page number.
    pub number: i64,
    /// The text of the page.
    pub text: String,
}

/// A slice of source text sized to drop into a prompt.
#[derive(Debug, Clone, Default, PartialEq, Serialize, crate::Schema)]
pub struct Chunk {
    /// The chunk body.
    pub text: String,
    /// Where it came from: a URL, a file path, a document id.
    pub source: String,
    /// 0-based position of the chunk within its source.
    pub index: i64,
    /// Page it came from (1-based), when it has one.
    pub page: Option<i64>,
    /// Relevance, set by a vector search: higher is closer.
    pub score: Option<f64>,
}

impl Chunk {
    /// A chunk without page or score. `text` and `source` are trimmed, as
    /// the Python model trims every string.
    #[must_use]
    pub fn new(text: &str, source: &str, index: i64) -> Self {
        Self {
            text: text.trim().to_owned(),
            source: source.trim().to_owned(),
            index,
            page: None,
            score: None,
        }
    }

    /// What every store and retriever of the SDK keys a chunk by: the
    /// SHA-256 of source, index and text, Python's `_chunk_identity`.
    ///
    /// [`chunk_text`](super::chunk_text) restarts the index at every call,
    /// so `(source, index)` alone would make two batches of one source
    /// overwrite each other.
    #[must_use]
    pub fn identity(&self) -> String {
        sha256_hex(&format!(
            "{}\u{1f}{}\u{1f}{}",
            self.source, self.index, self.text
        ))
    }
}

/// A read document, with its full text and its pages.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, crate::Schema)]
pub struct Document {
    /// Path or identifier the document was read from.
    pub source: String,
    /// The full text.
    pub text: String,
    /// The text of each page; empty when the document has none.
    #[schema(default)]
    pub pages: Vec<PdfPage>,
    /// Title, author and whatever else the reader exposes.
    #[schema(default)]
    pub metadata: IndexMap<String, String>,
}

/// Pair chunks with their vectors, keeping the first of identical chunks:
/// Python's `_unique_batch`.
///
/// # Errors
///
/// [`RagError::Invalid`] when the counts differ.
pub(super) fn unique_batch<'a>(
    chunks: &'a [Chunk],
    vectors: &'a [Vec<f64>],
) -> Result<Vec<(&'a Chunk, &'a [f64])>, RagError> {
    if chunks.len() != vectors.len() {
        return Err(invalid("chunks and vectors must have the same length"));
    }
    let mut seen: BTreeSet<String> = BTreeSet::new();
    Ok(chunks
        .iter()
        .zip(vectors)
        .filter(|(chunk, _)| seen.insert(chunk.identity()))
        .map(|(chunk, vector)| (chunk, vector.as_slice()))
        .collect())
}
