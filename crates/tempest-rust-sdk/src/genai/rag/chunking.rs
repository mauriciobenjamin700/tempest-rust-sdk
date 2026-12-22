//! Overlapping slices of a text: the port of
//! `tempest_fastapi_sdk.genai.rag.chunking`.

use super::error::{RagError, invalid};
use super::schemas::Chunk;
use crate::python::strip;

/// The keyword arguments of [`chunk_text`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChunkTextOptions {
    /// Most characters per chunk (about 500 tokens at `2000`).
    pub max_chars: usize,
    /// Characters two neighbors share, so a fact on a boundary is whole in
    /// at least one of them.
    pub overlap: usize,
    /// Page the text came from, when it has one.
    pub page: Option<i64>,
    /// Index of the first chunk, so many texts of one source can share one
    /// running counter.
    pub start_index: i64,
}

impl Default for ChunkTextOptions {
    fn default() -> Self {
        Self {
            max_chars: 2000,
            overlap: 200,
            page: None,
            start_index: 0,
        }
    }
}

/// Split `text` into overlapping chunks, in order; none when it is blank.
///
/// ```
/// use tempest_rust_sdk::genai::rag::{ChunkTextOptions, chunk_text};
///
/// let options = ChunkTextOptions { max_chars: 6, overlap: 2, ..Default::default() };
/// let chunks = chunk_text("abcdefghij", "notes.txt", options)?;
/// assert_eq!(chunks[0].text, "abcdef");
/// assert_eq!(chunks[1].text, "efghij");
/// # Ok::<(), tempest_rust_sdk::genai::rag::RagError>(())
/// ```
///
/// # Errors
///
/// [`RagError::Invalid`] when `max_chars` is `0` or `overlap` is not below
/// it.
pub fn chunk_text(
    text: &str,
    source: &str,
    options: ChunkTextOptions,
) -> Result<Vec<Chunk>, RagError> {
    let ChunkTextOptions {
        max_chars,
        overlap,
        page,
        start_index,
    } = options;
    if max_chars == 0 {
        return Err(invalid("max_chars must be positive"));
    }
    if overlap >= max_chars {
        return Err(invalid("overlap must be >= 0 and < max_chars"));
    }
    let mut chunks: Vec<Chunk> = Vec::new();
    if strip(text).is_empty() {
        return Ok(chunks);
    }
    let offsets: Vec<usize> = text
        .char_indices()
        .map(|(offset, _)| offset)
        .chain([text.len()])
        .collect();
    let length: usize = offsets.len() - 1;
    let mut index: i64 = start_index;
    for start in (0..length).step_by(max_chars - overlap) {
        let end: usize = start.saturating_add(max_chars).min(length);
        let piece: &str = strip(&text[offsets[start]..offsets[end]]);
        if !piece.is_empty() {
            chunks.push(Chunk {
                page,
                ..Chunk::new(piece, source, index)
            });
            index += 1;
        }
        if end == length {
            break;
        }
    }
    Ok(chunks)
}
