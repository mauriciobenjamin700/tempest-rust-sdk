//! Vectors and BM25 together: the port of
//! `tempest_fastapi_sdk.genai.rag.hybrid`.

use std::collections::HashSet;
use std::fmt;
use std::sync::{Arc, PoisonError, RwLock};

use indexmap::IndexMap;

use super::bm25::Bm25Okapi;
use super::context::{ContextOptions, build_context};
use super::error::RagError;
use super::fusion::{DEFAULT_RRF_K, reciprocal_rank_fusion};
use super::retriever::{Retriever, RetrieverSearchOptions};
use super::schemas::Chunk;
use super::vectorstore::VectorStore;
use crate::genai::GenAiFuture;
use crate::genai::embeddings::descending;
use crate::genai::{SupportsEmbed, SupportsRetrieve};
use crate::text::lowercase_words;

/// The keyword arguments of [`HybridRetriever::search`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HybridSearchOptions {
    /// Most chunks returned.
    pub top_k: usize,
    /// How many chunks each side ranks before the fusion.
    pub candidates: usize,
}

impl Default for HybridSearchOptions {
    fn default() -> Self {
        Self {
            top_k: 5,
            candidates: 20,
        }
    }
}

/// The keyword arguments of [`HybridRetriever::retrieve`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct HybridRetrieveOptions {
    /// What is searched.
    pub search: HybridSearchOptions,
    /// How each chunk is rendered.
    pub context: ContextOptions,
}

/// The sparse half: every chunk indexed here and its BM25 index.
#[derive(Default)]
struct Sparse {
    chunks: IndexMap<String, Chunk>,
    tokens: IndexMap<String, Vec<String>>,
    bm25: Bm25Okapi,
}

impl Sparse {
    /// Replace what the sources of `chunks` held, and rebuild the index.
    fn replace(&mut self, chunks: &[Chunk]) {
        let sources: HashSet<&str> = chunks.iter().map(|chunk| chunk.source.as_str()).collect();
        self.chunks
            .retain(|_, chunk| !sources.contains(chunk.source.as_str()));
        let Self {
            chunks: kept,
            tokens,
            ..
        } = self;
        tokens.retain(|key, _| kept.contains_key(key));
        for chunk in chunks {
            let key: String = chunk.identity();
            tokens.insert(key.clone(), lowercase_words(&chunk.text));
            kept.insert(key, chunk.clone());
        }
        let corpus: Vec<Vec<String>> = self.tokens.values().cloned().collect();
        self.bm25 = Bm25Okapi::new(&corpus);
    }

    /// The best `top_k` keys by BM25, among the chunks that share a word
    /// with the query.
    ///
    /// The overlap is tested on the words, not on `score > 0`: BM25 scores a
    /// match negative when the term is in most of a tiny corpus.
    fn ranking(&self, query: &str, top_k: usize) -> Vec<String> {
        let words: Vec<String> = lowercase_words(query);
        let scores: Vec<f64> = self.bm25.scores(&words);
        let mut matching: Vec<(f64, &String)> = self
            .chunks
            .keys()
            .enumerate()
            .filter(|(position, _)| words.iter().any(|word| self.bm25.contains(*position, word)))
            .map(|(position, key)| (scores[position], key))
            .collect();
        matching.sort_by(|left, right| descending(left.0, right.0));
        matching
            .into_iter()
            .take(top_k)
            .map(|(_, key)| key.clone())
            .collect()
    }
}

/// Dense and BM25 retrieval fused with Reciprocal Rank Fusion.
///
/// Embeddings capture meaning and miss exact terms: a proper noun, a code,
/// an acronym. BM25 finds those and ignores meaning. The BM25 index lives in
/// memory and is rebuilt at every [`index`](Self::index), which suits up to
/// a few tens of thousands of chunks.
///
/// Each [`index`](Self::index) call replaces what the sources of the batch
/// held, on both sides: pass every chunk of a source in one call. The index
/// is behind a lock, so one `Arc<HybridRetriever>` may be searched and
/// indexed from many tasks.
pub struct HybridRetriever {
    retriever: Retriever,
    k_rrf: u32,
    sparse: RwLock<Sparse>,
}

impl fmt::Debug for HybridRetriever {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("HybridRetriever")
            .field("retriever", &self.retriever)
            .field("k_rrf", &self.k_rrf)
            .finish_non_exhaustive()
    }
}

impl HybridRetriever {
    /// A retriever with both sides empty and [`DEFAULT_RRF_K`].
    #[must_use]
    pub fn new(embedder: Arc<dyn SupportsEmbed>, store: Arc<dyn VectorStore>) -> Self {
        Self {
            retriever: Retriever::new(embedder, store),
            k_rrf: DEFAULT_RRF_K,
            sparse: RwLock::default(),
        }
    }

    /// Change the damping constant of the fusion.
    #[must_use]
    pub fn with_k_rrf(mut self, k_rrf: u32) -> Self {
        self.k_rrf = k_rrf;
        self
    }

    /// The dense half.
    #[must_use]
    pub fn retriever(&self) -> &Retriever {
        &self.retriever
    }

    /// Index `chunks` on both sides; returns how many came in.
    ///
    /// # Errors
    ///
    /// What the embedder or the store raised; the BM25 side then stays as it
    /// was.
    pub async fn index(&self, chunks: &[Chunk]) -> Result<usize, RagError> {
        if chunks.is_empty() {
            return Ok(0);
        }
        self.retriever.index(chunks).await?;
        self.sparse
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .replace(chunks);
        Ok(chunks.len())
    }

    /// The best chunks by fused relevance. Their `score` is the one they
    /// were indexed with: neither side's score survives the fusion.
    ///
    /// # Errors
    ///
    /// What the embedder or the store raised.
    pub async fn search(
        &self,
        query: &str,
        options: HybridSearchOptions,
    ) -> Result<Vec<Chunk>, RagError> {
        if options.top_k == 0 {
            return Ok(Vec::new());
        }
        let dense_options: RetrieverSearchOptions = RetrieverSearchOptions {
            top_k: options.candidates,
            ..RetrieverSearchOptions::default()
        };
        let dense: Vec<Chunk> = self.retriever.search(query, dense_options).await?;
        let sparse = self.sparse.read().unwrap_or_else(PoisonError::into_inner);
        let dense_keys: Vec<String> = dense
            .iter()
            .map(Chunk::identity)
            .filter(|key| sparse.chunks.contains_key(key))
            .collect();
        let sparse_keys: Vec<String> = sparse.ranking(query, options.candidates);
        Ok(
            reciprocal_rank_fusion(&[dense_keys, sparse_keys], self.k_rrf)
                .iter()
                .take(options.top_k)
                .filter_map(|key| sparse.chunks.get(key).cloned())
                .collect(),
        )
    }

    /// Search, then render the chunks with [`build_context`].
    ///
    /// # Errors
    ///
    /// As [`search`](Self::search).
    pub async fn retrieve(
        &self,
        query: &str,
        options: HybridRetrieveOptions,
    ) -> Result<String, RagError> {
        let chunks: Vec<Chunk> = self.search(query, options.search).await?;
        Ok(build_context(query, &chunks, options.context))
    }
}

impl SupportsRetrieve for HybridRetriever {
    fn retrieve<'a>(&'a self, query: &'a str, top_k: Option<usize>) -> GenAiFuture<'a, String> {
        Box::pin(async move {
            let defaults: HybridSearchOptions = HybridSearchOptions::default();
            let options: HybridRetrieveOptions = HybridRetrieveOptions {
                search: HybridSearchOptions {
                    top_k: top_k.unwrap_or(defaults.top_k),
                    ..defaults
                },
                ..HybridRetrieveOptions::default()
            };
            Ok(Self::retrieve(self, query, options).await?)
        })
    }
}
