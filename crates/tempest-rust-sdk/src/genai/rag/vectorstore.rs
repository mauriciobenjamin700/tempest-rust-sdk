//! Where chunk vectors live: the store trait and the in-memory store of
//! `tempest_fastapi_sdk.genai.rag.vectorstore`.

use std::collections::BTreeSet;
use std::fmt;
use std::sync::{PoisonError, RwLock};

use super::error::RagError;
use super::schemas::{Chunk, unique_batch};
use crate::genai::GenAiFuture;
use crate::genai::embeddings::{cosine_similarity, descending};

/// Stores chunk vectors and searches them by similarity: Python's
/// `VectorStore`.
///
/// Every store of the SDK **replaces**: [`add`](Self::add) drops all chunks
/// kept for the sources of the batch before storing it, so an edited
/// document leaves no old tail behind. Pass every chunk of a source in one
/// call, and do the same in a store of yours.
pub trait VectorStore: Send + Sync {
    /// Store `chunks` with their `vectors`, one per chunk, in order.
    fn add<'a>(&'a self, chunks: &'a [Chunk], vectors: &'a [Vec<f64>]) -> GenAiFuture<'a, ()>;

    /// The `top_k` chunks closest to `vector`, best first, with their
    /// `score`.
    fn search<'a>(&'a self, vector: &'a [f64], top_k: usize) -> GenAiFuture<'a, Vec<Chunk>>;
}

/// Chunks and vectors in memory, for development, tests and corpora of a
/// few thousand chunks: a search compares the query with every vector.
#[derive(Default)]
pub struct InMemoryVectorStore {
    rows: RwLock<Vec<(Chunk, Vec<f64>)>>,
}

impl fmt::Debug for InMemoryVectorStore {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("InMemoryVectorStore")
            .field("len", &self.len())
            .finish()
    }
}

impl InMemoryVectorStore {
    /// An empty store.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// How many chunks are stored.
    #[must_use]
    pub fn len(&self) -> usize {
        self.rows
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .len()
    }

    /// Whether nothing is stored.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    fn replace(&self, chunks: &[Chunk], vectors: &[Vec<f64>]) -> Result<(), RagError> {
        let pairs: Vec<(&Chunk, &[f64])> = unique_batch(chunks, vectors)?;
        let sources: BTreeSet<&str> = chunks.iter().map(|chunk| chunk.source.as_str()).collect();
        let mut rows = self.rows.write().unwrap_or_else(PoisonError::into_inner);
        rows.retain(|(chunk, _)| !sources.contains(chunk.source.as_str()));
        rows.extend(
            pairs
                .into_iter()
                .map(|(chunk, vector)| (chunk.clone(), vector.to_vec())),
        );
        Ok(())
    }

    fn nearest(&self, vector: &[f64], top_k: usize) -> Result<Vec<Chunk>, RagError> {
        if top_k == 0 {
            return Ok(Vec::new());
        }
        let rows = self.rows.read().unwrap_or_else(PoisonError::into_inner);
        let mut scored: Vec<(f64, &Chunk)> = rows
            .iter()
            .map(|(chunk, stored)| Ok((cosine_similarity(vector, stored)?, chunk)))
            .collect::<Result<_, RagError>>()?;
        scored.sort_by(|left, right| descending(left.0, right.0));
        Ok(scored
            .into_iter()
            .take(top_k)
            .map(|(score, chunk)| Chunk {
                score: Some(score),
                ..chunk.clone()
            })
            .collect())
    }
}

impl VectorStore for InMemoryVectorStore {
    /// Fails with [`RagError::Invalid`] when the counts differ.
    fn add<'a>(&'a self, chunks: &'a [Chunk], vectors: &'a [Vec<f64>]) -> GenAiFuture<'a, ()> {
        Box::pin(async move { Ok(self.replace(chunks, vectors)?) })
    }

    /// Fails with [`RagError::Invalid`] when a stored vector has another
    /// dimension.
    fn search<'a>(&'a self, vector: &'a [f64], top_k: usize) -> GenAiFuture<'a, Vec<Chunk>> {
        Box::pin(async move { Ok(self.nearest(vector, top_k)?) })
    }
}
