//! The seam of the second search stage: what reorders the candidates.

use super::schemas::Chunk;
use crate::genai::GenAiFuture;

/// Anything that reorders chunks by relevance to a query: Python's
/// `SupportsRerank`. The SDK ships no model behind it; a hosted reranker, or
/// one the service runs, implements it.
pub trait SupportsRerank: Send + Sync {
    /// `chunks` reordered, best first, each with its new `score`, cut to
    /// `top_k` when given.
    fn rerank<'a>(
        &'a self,
        query: &'a str,
        chunks: Vec<Chunk>,
        top_k: Option<usize>,
    ) -> GenAiFuture<'a, Vec<Chunk>>;
}
