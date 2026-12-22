//! Role markers of asymmetric embedding models: the port of
//! `tempest_fastapi_sdk.genai.embedding_prefixes`.

use std::borrow::Cow;

/// The two role markers of an asymmetric embedding model.
///
/// Some models were trained with one string in front of the question and
/// another in front of the corpus passage. Without them the vectors still
/// come out, but retrieval is measurably worse. The preset is picked by the
/// caller, never guessed from the model name: the same weights ship under
/// many tags, and a wrong guess would silently change every stored vector.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EmbeddingPrefixes {
    /// Put in front of every search query.
    pub query_prefix: Cow<'static, str>,
    /// Put in front of every corpus passage.
    pub passage_prefix: Cow<'static, str>,
}

/// Prefixes of `nomic-embed-text`, from its model card, for the retrieval
/// task.
pub const NOMIC_EMBED_TEXT_PREFIXES: EmbeddingPrefixes = EmbeddingPrefixes {
    query_prefix: Cow::Borrowed("search_query: "),
    passage_prefix: Cow::Borrowed("search_document: "),
};

/// Prefixes of the `intfloat/multilingual-e5-*` and `intfloat/e5-*` family.
pub const MULTILINGUAL_E5_PREFIXES: EmbeddingPrefixes = EmbeddingPrefixes {
    query_prefix: Cow::Borrowed("query: "),
    passage_prefix: Cow::Borrowed("passage: "),
};
