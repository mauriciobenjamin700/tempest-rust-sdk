//! Retrieval-augmented generation: the port of
//! `tempest_fastapi_sdk.genai.rag`.
//!
//! - [`chunk_text`] slices any text, [`build_context`] renders what was
//!   retrieved into the block a prompt carries;
//! - [`Retriever`] ties an embedder ([`SupportsEmbed`]) to a
//!   [`VectorStore`]; [`HybridRetriever`] adds BM25 ([`Bm25Okapi`]) and
//!   fuses both with [`reciprocal_rank_fusion`];
//! - [`InMemoryVectorStore`] for tests and small corpora and, with `db`,
//!   `PgVectorStore` over pgvector;
//! - [`SemanticNameIndex`] and [`HybridNameIndex`] search a list of names by
//!   meaning, and by meaning plus spelling;
//! - with `http`, `WebSearch` over `SearxngBackend`, and
//!   `ContentExtractor`, which fetches untrusted pages behind the
//!   [egress guard](crate::http_client::EgressGuard);
//! - [`rank_hits`] is the recall order of a chat memory and, with `db`,
//!   `PgChatMemory` keeps one in PostgreSQL.
//!
//! Everything here is pure Rust and always compiled, except what needs the
//! network (`http`) or a database (`db`). No model runs in the process: the
//! embedder and the reranker are traits.

mod bm25;
mod chunking;
mod context;
mod error;
#[cfg(feature = "http")]
mod extract;
mod fusion;
mod hybrid;
mod memory;
mod name_search;
#[cfg(feature = "db")]
mod pg;
#[cfg(feature = "db")]
mod pg_memory;
#[cfg(feature = "db")]
mod pg_vectorstore;
mod protocols;
mod retriever;
mod schemas;
#[cfg(feature = "http")]
mod search;
mod vectorstore;

pub use bm25::{BM25_B, BM25_EPSILON, BM25_K1, Bm25Okapi};
pub use chunking::{ChunkTextOptions, chunk_text};
pub use context::{ContextOptions, ContextSource, build_context};
pub use error::RagError;
#[cfg(feature = "http")]
pub use extract::{
    ContentExtractor, ContentExtractorOptions, DEFAULT_EXTRACT_CONCURRENCY, DEFAULT_MAX_REDIRECTS,
    DEFAULT_MAX_RESPONSE_BYTES, ExtractionResult, REDIRECT_STATUSES, TextExtractor,
};
pub use fusion::{DEFAULT_RRF_K, reciprocal_rank_fusion};
pub use hybrid::{HybridRetrieveOptions, HybridRetriever, HybridSearchOptions};
pub use memory::{
    MemoryCandidate, MemoryHit, MemoryMessage, MemorySearch, RankOptions, SupportsChatMemory,
    rank_hits,
};
pub use name_search::{
    HybridNameIndex, HybridNameSearchOptions, MIN_LEXICAL_WORD_LENGTH, NameMatch,
    NameSearchOptions, SemanticNameIndex,
};
#[cfg(feature = "db")]
pub use pg::AnnIndex;
#[cfg(feature = "db")]
pub use pg_memory::{PgChatMemory, PgChatMemoryOptions};
#[cfg(feature = "db")]
pub use pg_vectorstore::{DEFAULT_VECTOR_TABLE, PgSearchOptions, PgVectorStore};
pub use protocols::SupportsRerank;
pub use retriever::{RetrieveOptions, Retriever, RetrieverSearchOptions};
pub use schemas::{Chunk, Document, PdfPage, SearchResult};
#[cfg(feature = "http")]
pub use search::{
    SearxngBackend, SearxngBackendOptions, WebRetrieveOptions, WebSearch, WebSearchBackend,
};
pub use vectorstore::{InMemoryVectorStore, VectorStore};

pub use super::{SupportsEmbed, SupportsRetrieve};
