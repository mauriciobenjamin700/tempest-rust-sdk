//! An embedder and a store behind one object: the port of
//! `tempest_fastapi_sdk.genai.rag.retriever`.

use std::fmt;
use std::sync::Arc;

use super::context::{ContextOptions, build_context};
use super::error::{RagError, invalid};
use super::protocols::SupportsRerank;
use super::schemas::Chunk;
use super::vectorstore::VectorStore;
use crate::genai::GenAiFuture;
use crate::genai::{GenAiSpan, SupportsEmbed, SupportsRetrieve};

/// Embed one query, refusing an embedder that answers another number of
/// vectors.
///
/// # Errors
///
/// What the embedder raised, or [`RagError::Invalid`].
pub(super) async fn embed_one(
    embedder: &dyn SupportsEmbed,
    query: &str,
) -> Result<Vec<f64>, RagError> {
    let mut vectors: Vec<Vec<f64>> = embedder.embed_query(&[query.to_owned()], None).await?;
    match (vectors.pop(), vectors.len()) {
        (Some(vector), 0) => Ok(vector),
        (last, rest) => Err(invalid(format!(
            "the embedder returned {} vectors for 1 query",
            rest + usize::from(last.is_some())
        ))),
    }
}

/// The keyword arguments of [`Retriever::search`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RetrieverSearchOptions {
    /// Most chunks returned.
    pub top_k: usize,
    /// Chunks read from the store for the reranker to choose from; ignored
    /// without one.
    pub rerank_candidates: usize,
}

impl Default for RetrieverSearchOptions {
    fn default() -> Self {
        Self {
            top_k: 5,
            rerank_candidates: 20,
        }
    }
}

/// The keyword arguments of [`Retriever::retrieve`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RetrieveOptions {
    /// Most chunks in the block.
    pub top_k: usize,
    /// How each chunk is rendered.
    pub context: ContextOptions,
}

impl Default for RetrieveOptions {
    fn default() -> Self {
        Self {
            top_k: 5,
            context: ContextOptions::default(),
        }
    }
}

/// Indexes chunks once and finds the closest ones to a query.
///
/// ```
/// use std::sync::Arc;
/// use tempest_rust_sdk::genai::rag::{Chunk, InMemoryVectorStore, RetrieveOptions, Retriever};
/// use tempest_rust_sdk::genai::{GenAiFuture, SupportsEmbed};
///
/// struct Vowels;
///
/// impl SupportsEmbed for Vowels {
///     fn embed<'a>(
///         &'a self,
///         texts: &'a [String],
///         _batch_size: Option<usize>,
///     ) -> GenAiFuture<'a, Vec<Vec<f64>>> {
///         let count = |text: &String, vowel: char| text.matches(vowel).count() as f64;
///         let vectors = texts
///             .iter()
///             .map(|text| "aeiou".chars().map(|vowel| count(text, vowel)).collect())
///             .collect();
///         Box::pin(async move { Ok(vectors) })
///     }
/// }
///
/// # tokio::runtime::Builder::new_current_thread().build().unwrap().block_on(async {
/// let rag = Retriever::new(Arc::new(Vowels), Arc::new(InMemoryVectorStore::new()));
/// rag.index(&[Chunk::new("banana", "a.txt", 0), Chunk::new("igloo", "b.txt", 0)]).await?;
/// let context = rag.retrieve("papaya", RetrieveOptions { top_k: 1, ..Default::default() }).await?;
/// assert!(context.contains("[1] a.txt\nbanana"));
/// # Ok::<(), tempest_rust_sdk::genai::rag::RagError>(())
/// # }).unwrap();
/// ```
#[derive(Clone)]
pub struct Retriever {
    embedder: Arc<dyn SupportsEmbed>,
    store: Arc<dyn VectorStore>,
    reranker: Option<Arc<dyn SupportsRerank>>,
}

impl fmt::Debug for Retriever {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Retriever")
            .field("reranker", &self.reranker.is_some())
            .finish_non_exhaustive()
    }
}

impl Retriever {
    /// A retriever that ranks by vector similarity only.
    #[must_use]
    pub fn new(embedder: Arc<dyn SupportsEmbed>, store: Arc<dyn VectorStore>) -> Self {
        Self {
            embedder,
            store,
            reranker: None,
        }
    }

    /// Add a second stage: the store answers more candidates than asked, and
    /// `reranker` picks the best of them.
    #[must_use]
    pub fn with_reranker(mut self, reranker: Arc<dyn SupportsRerank>) -> Self {
        self.reranker = Some(reranker);
        self
    }

    /// Embed `chunks` as passages and store them; returns how many came in.
    ///
    /// # Errors
    ///
    /// What the embedder or the store raised.
    pub async fn index(&self, chunks: &[Chunk]) -> Result<usize, RagError> {
        if chunks.is_empty() {
            return Ok(0);
        }
        let texts: Vec<String> = chunks.iter().map(|chunk| chunk.text.clone()).collect();
        let vectors: Vec<Vec<f64>> = self.embedder.embed_passages(&texts, None).await?;
        self.store.add(chunks, &vectors).await?;
        Ok(chunks.len())
    }

    /// The chunks most relevant to `query`, best first, with their `score`.
    ///
    /// Runs in a [`GenAiSpan`] named `retrieve` and the embedder's
    /// [`model_id`](SupportsEmbed::model_id), or `rag` without one.
    ///
    /// # Errors
    ///
    /// What the embedder, the store or the reranker raised.
    pub async fn search(
        &self,
        query: &str,
        options: RetrieverSearchOptions,
    ) -> Result<Vec<Chunk>, RagError> {
        GenAiSpan::new("retrieve", self.embedder.model_id().unwrap_or("rag"))
            .attribute("gen_ai.request.top_k", options.top_k)
            .run(self.ranked(query, options))
            .await
    }

    /// [`search`](Self::search), inside its span.
    async fn ranked(
        &self,
        query: &str,
        options: RetrieverSearchOptions,
    ) -> Result<Vec<Chunk>, RagError> {
        let vector: Vec<f64> = embed_one(self.embedder.as_ref(), query).await?;
        let Some(reranker) = &self.reranker else {
            return Ok(self.store.search(&vector, options.top_k).await?);
        };
        let wanted: usize = options.top_k.max(options.rerank_candidates);
        let candidates: Vec<Chunk> = self.store.search(&vector, wanted).await?;
        Ok(reranker
            .rerank(query, candidates, Some(options.top_k))
            .await?)
    }

    /// Search, then render the chunks with [`build_context`].
    ///
    /// # Errors
    ///
    /// As [`search`](Self::search).
    pub async fn retrieve(
        &self,
        query: &str,
        options: RetrieveOptions,
    ) -> Result<String, RagError> {
        let search: RetrieverSearchOptions = RetrieverSearchOptions {
            top_k: options.top_k,
            ..RetrieverSearchOptions::default()
        };
        let chunks: Vec<Chunk> = self.search(query, search).await?;
        Ok(build_context(query, &chunks, options.context))
    }
}

impl SupportsRetrieve for Retriever {
    fn retrieve<'a>(&'a self, query: &'a str, top_k: Option<usize>) -> GenAiFuture<'a, String> {
        Box::pin(async move {
            let defaults: RetrieveOptions = RetrieveOptions::default();
            let options: RetrieveOptions = RetrieveOptions {
                top_k: top_k.unwrap_or(defaults.top_k),
                ..defaults
            };
            Ok(Self::retrieve(self, query, options).await?)
        })
    }
}
