//! Contract tests: the RAG layer answers as Python v1.0.0.
//!
//! `tests/fixtures/genai_rag.json` is recorded by
//! `scripts/python_genai_rag_fixtures.py`. Scores are compared as the exact
//! float Python printed. The network half is in `genai_rag_http_contract.rs`,
//! the database half in `genai_rag_pg_contract.rs`.

mod genai_rag_support;

use std::sync::Arc;

use chrono::{DateTime, Utc};
use genai_rag_support::{
    CountingEmbedder, chunks, count, dump, float, list, number, size, size_or, text,
};
use serde_json::{Value, json};
use tempest_rust_sdk::Schema;
use tempest_rust_sdk::exceptions::AppError;
use tempest_rust_sdk::genai::rag::{
    BM25_B, BM25_EPSILON, BM25_K1, Bm25Okapi, Chunk, ChunkTextOptions, ContextOptions,
    ContextSource, DEFAULT_RRF_K, Document, HybridNameIndex, HybridNameSearchOptions,
    HybridRetrieveOptions, HybridRetriever, HybridSearchOptions, InMemoryVectorStore,
    MIN_LEXICAL_WORD_LENGTH, MemoryCandidate, NameMatch, NameSearchOptions, RagError, RankOptions,
    RetrieveOptions, Retriever, RetrieverSearchOptions, SearchResult, SemanticNameIndex,
    SupportsRerank, VectorStore, build_context, chunk_text, rank_hits, reciprocal_rank_fusion,
};
use tempest_rust_sdk::genai::{
    GenAiError, GenAiFuture, HostedErrorKind, MULTILINGUAL_E5_PREFIXES, NOMIC_EMBED_TEXT_PREFIXES,
    SupportsEmbed, SupportsRetrieve, cosine_similarity, stream_error,
};
use tempest_rust_sdk::schemas::ValidateError;

fn fixtures() -> Value {
    serde_json::from_str(include_str!("fixtures/genai_rag.json")).expect("fixture is valid JSON")
}

fn context_options(kwargs: &Value) -> ContextOptions {
    let defaults: ContextOptions = ContextOptions::default();
    ContextOptions {
        long_text: kwargs
            .get("long_text")
            .map_or(defaults.long_text, |value| value == &json!(true)),
        max_chars: size_or(kwargs, "max_chars", defaults.max_chars),
    }
}

#[test]
fn defaults_match() {
    let fixture: Value = fixtures()["defaults"].take();
    let functions: &Value = &fixture["functions"];
    let chunking: ChunkTextOptions = ChunkTextOptions::default();
    assert_eq!(
        functions["chunk_text"],
        json!({"max_chars": chunking.max_chars, "overlap": chunking.overlap, "page": chunking.page, "start_index": chunking.start_index})
    );
    let context: ContextOptions = ContextOptions::default();
    let rendered: Value = json!({"long_text": context.long_text, "max_chars": context.max_chars});
    assert_eq!(functions["build_context"], rendered);
    assert_eq!(functions["fusion"]["k"], json!(DEFAULT_RRF_K));
    assert_eq!(functions["hybrid"]["k_rrf"], json!(DEFAULT_RRF_K));
    assert_eq!(functions["names"]["rrf_k"], json!(DEFAULT_RRF_K));
    assert_eq!(
        functions["bm25"],
        json!({"tokenizer": null, "k1": BM25_K1, "b": BM25_B, "epsilon": BM25_EPSILON})
    );
    let search: RetrieverSearchOptions = RetrieverSearchOptions::default();
    assert_eq!(
        functions["retriever_search"],
        json!({"top_k": search.top_k, "rerank_candidates": search.rerank_candidates})
    );
    let retrieve: RetrieveOptions = RetrieveOptions::default();
    assert_eq!(retrieve.context, context);
    assert_eq!(
        functions["retriever_retrieve"]["top_k"],
        json!(retrieve.top_k)
    );
    let hybrid: HybridRetrieveOptions = HybridRetrieveOptions::default();
    assert_eq!(hybrid.context, context);
    let searched: Value =
        json!({"top_k": hybrid.search.top_k, "candidates": hybrid.search.candidates});
    assert_eq!(functions["hybrid_search"], searched);
    assert_eq!(
        functions["hybrid_retrieve"],
        json!({"top_k": hybrid.search.top_k, "candidates": hybrid.search.candidates, "long_text": context.long_text, "max_chars": context.max_chars})
    );
    let semantic: NameSearchOptions = NameSearchOptions::default();
    assert_eq!(
        functions["semantic_search"],
        json!({"limit": semantic.limit, "min_score": semantic.min_score})
    );
    let names: HybridNameSearchOptions = HybridNameSearchOptions::default();
    assert_eq!(
        functions["names_search"],
        json!({"limit": names.limit, "cutoff": names.cutoff, "candidates": names.candidates, "min_semantic_score": names.min_semantic_score})
    );
    assert_eq!(
        fixture["min_lexical_word_length"],
        json!(MIN_LEXICAL_WORD_LENGTH)
    );
    for (preset, name) in [
        (NOMIC_EMBED_TEXT_PREFIXES, "nomic"),
        (MULTILINGUAL_E5_PREFIXES, "e5"),
    ] {
        assert_eq!(
            fixture[name],
            json!({"query_prefix": preset.query_prefix, "passage_prefix": preset.passage_prefix})
        );
    }
}

#[test]
fn chunking_matches() {
    for case in list(&fixtures()["chunking"]) {
        let kwargs: &Value = &case["kwargs"];
        let defaults: ChunkTextOptions = ChunkTextOptions::default();
        let options: ChunkTextOptions = ChunkTextOptions {
            max_chars: size_or(kwargs, "max_chars", defaults.max_chars),
            overlap: size_or(kwargs, "overlap", defaults.overlap),
            page: kwargs.get("page").and_then(Value::as_i64),
            start_index: kwargs
                .get("start_index")
                .and_then(Value::as_i64)
                .unwrap_or_default(),
        };
        match chunk_text(text(&case["text"]), " kb ", options) {
            Ok(chunks) => assert_eq!(dump(&chunks), case["ok"], "{case}"),
            Err(error) => assert_eq!(error.to_string(), case["error"], "{case}"),
        }
    }
}

fn parsed<T: Schema + serde::Serialize>(body: &Value) -> Result<Value, Value> {
    match T::model_validate(body) {
        Ok(model) => Ok(dump(&model)),
        Err(ValidateError::Fields(items)) => Err(items
            .iter()
            .map(|item| {
                let item: Value = dump(item);
                json!([item["type"], item["loc"], item["msg"]])
            })
            .collect()),
        Err(other) => panic!("{other:?}"),
    }
}

#[test]
fn schemas_match() {
    let fixture: Value = fixtures()["schemas"].take();
    for case in list(&fixture["bodies"]) {
        let body: &Value = &case["body"];
        let outcome: Result<Value, Value> = match text(&case["model"]) {
            "SearchResult" => parsed::<SearchResult>(body),
            "Chunk" => parsed::<Chunk>(body),
            "Document" => parsed::<Document>(body),
            other => panic!("{other}"),
        };
        match outcome {
            Ok(model) => assert_eq!(model, case["ok"], "{case}"),
            Err(items) => {
                let expected: Value = list(&case["errors"])
                    .iter()
                    .map(|item| json!([item["type"], item["loc"], item["msg"]]))
                    .collect();
                assert_eq!(items, expected, "{case}");
            }
        }
    }
    for pair in list(&fixture["identities"]) {
        let chunk: Chunk = Chunk::model_validate(&pair[0]).expect("chunk");
        assert_eq!(chunk.identity(), pair[1]);
    }
}

#[test]
fn context_matches() {
    for case in list(&fixtures()["context"]) {
        let web: Vec<Option<SearchResult>> = list(&case["sources"])
            .iter()
            .map(|pair| {
                (pair[0] == "SearchResult")
                    .then(|| SearchResult::model_validate(&pair[1]).expect("result"))
            })
            .collect();
        let corpus: Vec<Option<Chunk>> = list(&case["sources"])
            .iter()
            .map(|pair| {
                (pair[0] == "Chunk").then(|| Chunk::model_validate(&pair[1]).expect("chunk"))
            })
            .collect();
        let sources: Vec<ContextSource<'_>> = web
            .iter()
            .zip(&corpus)
            .filter_map(|(web, chunk)| {
                web.as_ref()
                    .map(Into::into)
                    .or_else(|| chunk.as_ref().map(Into::into))
            })
            .collect();
        let block: String = build_context(
            " Como peço reembolso? ",
            sources,
            context_options(&case["kwargs"]),
        );
        assert_eq!(block, case["block"], "{case}");
    }
}

#[test]
fn fusion_matches() {
    for case in list(&fixtures()["fusion"]) {
        let rankings: Vec<Vec<String>> =
            serde_json::from_value(case["rankings"].clone()).expect("rankings");
        let k: u32 = u32::try_from(size(&case["k"])).expect("u32");
        assert_eq!(dump(&reciprocal_rank_fusion(&rankings, k)), case["fused"]);
    }
}

#[test]
fn memory_ranking_matches() {
    let fixture: Value = fixtures()["memory"].take();
    let instant = |value: &Value| -> Option<DateTime<Utc>> {
        Some(value.as_str()?.parse().expect("instant"))
    };
    let candidates: Vec<MemoryCandidate> = list(&fixture["candidates"])
        .iter()
        .map(|row| MemoryCandidate {
            content: text(&row["content"]).to_owned(),
            role: text(&row["role"]).to_owned(),
            chat_id: text(&row["chat_id"]).to_owned(),
            created_at: instant(&row["created_at"]),
            distance: float(&row["distance"]),
        })
        .collect();
    let now: DateTime<Utc> = instant(&fixture["now"]).expect("now");
    for call in list(&fixture["calls"]) {
        let given: &Value = &call["options"];
        let options: RankOptions = RankOptions {
            floor: float(&given["floor"]),
            top_k: size(&given["top_k"]),
            recency_weight: float(&given["recency_weight"]),
            recency_halflife_days: float(&given["recency_halflife_days"]),
        };
        assert_eq!(
            dump(&rank_hits(candidates.clone(), options, now)),
            call["hits"],
            "{given}"
        );
    }
}

#[test]
fn bm25_matches_rank_bm25() {
    for case in list(&fixtures()["bm25"]) {
        let corpus: Vec<Vec<String>> =
            serde_json::from_value(case["tokens"].clone()).expect("tokens");
        let index: Bm25Okapi = Bm25Okapi::new(&corpus);
        for query in list(&case["queries"]) {
            let words: Vec<String> = serde_json::from_value(query[1].clone()).expect("tokens");
            assert_eq!(dump(&index.scores(&words)), query[2], "{}", query[0]);
        }
    }
}

struct ShortestFirst;

impl SupportsRerank for ShortestFirst {
    fn rerank<'a>(
        &'a self,
        _query: &'a str,
        mut chunks: Vec<Chunk>,
        top_k: Option<usize>,
    ) -> GenAiFuture<'a, Vec<Chunk>> {
        for chunk in &mut chunks {
            chunk.score = Some(1.0 / number(chunk.text.chars().count()));
        }
        chunks.sort_by_key(|chunk| chunk.text.chars().count());
        chunks.truncate(top_k.unwrap_or(usize::MAX));
        Box::pin(async move { Ok(chunks) })
    }
}

#[tokio::test]
async fn retriever_matches() {
    let fixture: Value = fixtures()["retrievers"].take();
    for name in ["dense", "roles", "reranked"] {
        let expected: &Value = &fixture[name];
        let embedder: Arc<CountingEmbedder> = CountingEmbedder::new(name == "roles");
        let store: Arc<InMemoryVectorStore> = Arc::new(InMemoryVectorStore::new());
        let mut rag: Retriever = Retriever::new(
            Arc::<CountingEmbedder>::clone(&embedder),
            Arc::<InMemoryVectorStore>::clone(&store),
        );
        if name == "reranked" {
            rag = rag.with_reranker(Arc::new(ShortestFirst));
        }
        for (batch, step) in list(&fixture["batches"])
            .iter()
            .zip(list(&expected["steps"]))
        {
            let indexed: usize = rag.index(&chunks(batch)).await.expect("index");
            assert_eq!(json!(indexed), step["indexed"]);
            assert_eq!(json!(store.len()), step["stored"]);
            for search in list(&step["searches"]) {
                let options: RetrieverSearchOptions = RetrieverSearchOptions {
                    top_k: size_or(&search[0], "top_k", 5),
                    rerank_candidates: size_or(&search[0], "rerank_candidates", 20),
                };
                let found: Vec<Chunk> = rag
                    .search("o que é o BACEN?", options)
                    .await
                    .expect("search");
                assert_eq!(dump(&found), search[1], "{name} {}", search[0]);
            }
            let options: RetrieveOptions = RetrieveOptions {
                top_k: 1,
                context: ContextOptions {
                    long_text: false,
                    max_chars: 10,
                },
            };
            assert_eq!(
                rag.retrieve("PIX", options).await.expect("block"),
                step["block"]
            );
        }
        assert_eq!(embedder.calls(), expected["embedder_calls"], "{name}");
    }
}

#[tokio::test]
async fn hybrid_retriever_matches() {
    let fixture: Value = fixtures()["retrievers"].take();
    let expected: &Value = &fixture["hybrid"];
    let embedder: Arc<CountingEmbedder> = CountingEmbedder::new(true);
    let rag: HybridRetriever = HybridRetriever::new(
        Arc::<CountingEmbedder>::clone(&embedder),
        Arc::new(InMemoryVectorStore::new()),
    )
    .with_k_rrf(3);
    for (batch, step) in list(&fixture["batches"])
        .iter()
        .zip(list(&expected["steps"]))
    {
        let indexed: usize = rag.index(&chunks(batch)).await.expect("index");
        assert_eq!(json!(indexed), step["indexed"]);
        for search in list(&step["searches"]) {
            let options: HybridSearchOptions = HybridSearchOptions {
                top_k: size_or(&search[1], "top_k", 5),
                candidates: size_or(&search[1], "candidates", 20),
            };
            let found: Vec<Chunk> = rag.search(text(&search[0]), options).await.expect("search");
            assert_eq!(dump(&found), search[2], "{} {}", search[0], search[1]);
        }
        let options: HybridRetrieveOptions = HybridRetrieveOptions {
            search: HybridSearchOptions {
                top_k: 2,
                candidates: 4,
            },
            context: ContextOptions {
                long_text: false,
                max_chars: 9,
            },
        };
        assert_eq!(
            rag.retrieve("boleto", options).await.expect("block"),
            step["block"]
        );
    }
    assert_eq!(embedder.calls(), expected["embedder_calls"]);
}

#[tokio::test]
async fn in_memory_store_refuses_what_python_refuses() {
    let fixture: Value = fixtures()["retrievers"].take();
    let store: InMemoryVectorStore = InMemoryVectorStore::new();
    let pair: [Chunk; 2] = [Chunk::new("a", "s", 0), Chunk::new("b", "s", 1)];
    let error: GenAiError = store.add(&pair, &[vec![1.0]]).await.expect_err("counts");
    assert_eq!(
        error.to_string(),
        fixture["store_errors"]["counts"]["error"]
    );
    assert!(store.is_empty());
    store.add(&pair[..1], &[vec![1.0, 0.0]]).await.expect("add");
    let error: GenAiError = store.search(&[1.0], 5).await.expect_err("dimensions");
    assert_eq!(
        error.to_string(),
        fixture["store_errors"]["dimensions"]["error"]
    );
    let zero: Vec<Chunk> = store.search(&[0.0, 0.0], 5).await.expect("search");
    assert_eq!(dump(&zero), fixture["store_zero"]);
}

fn matches(found: &[NameMatch<usize>]) -> Value {
    found
        .iter()
        .map(|entry| {
            json!([
                entry.key,
                entry.value,
                entry.score,
                entry.lexical_score,
                entry.semantic_score
            ])
        })
        .collect()
}

/// `limit` of a recorded call, where an explicit `null` means all.
fn limit(kwargs: &Value) -> Option<usize> {
    kwargs
        .get("limit")
        .map_or(Some(5), |limit| limit.as_u64().map(|_| size(limit)))
}

#[tokio::test]
async fn name_indexes_match() {
    let fixture: Value = fixtures()["names"].take();
    let entries: Vec<(&str, usize)> = list(&fixture["entries"])
        .iter()
        .map(text)
        .zip(0..)
        .collect();
    let (plain, roles) = (CountingEmbedder::new(false), CountingEmbedder::new(true));
    let mut semantic: SemanticNameIndex<usize> = SemanticNameIndex::new(
        Arc::<CountingEmbedder>::clone(&plain),
        entries[..4].iter().copied(),
    );
    for search in list(&fixture["semantic"]) {
        let options: NameSearchOptions = NameSearchOptions {
            limit: limit(&search[1]),
            min_score: search[1].get("min_score").map_or(0.0, float),
        };
        let found: Vec<NameMatch<usize>> = semantic
            .search(text(&search[0]), options)
            .await
            .expect("search");
        assert_eq!(matches(&found), search[2], "{} {}", search[0], search[1]);
    }
    for (name, value) in &entries[4..] {
        semantic.add(name, *value);
    }
    let all: NameSearchOptions = NameSearchOptions {
        limit: None,
        ..NameSearchOptions::default()
    };
    let grown: Vec<NameMatch<usize>> = semantic.search("sao paulo", all).await.expect("search");
    assert_eq!(matches(&grown), fixture["grown"]);
    assert_eq!(plain.calls(), fixture["semantic_calls"]);

    let hybrid: HybridNameIndex<usize> = HybridNameIndex::new(
        Arc::<CountingEmbedder>::clone(&roles),
        entries.iter().copied(),
    )
    .with_rrf_k(10);
    for search in list(&fixture["hybrid"]) {
        let kwargs: &Value = &search[1];
        let options: HybridNameSearchOptions = HybridNameSearchOptions {
            limit: limit(kwargs),
            cutoff: kwargs.get("cutoff").map_or(0.8, float),
            candidates: size_or(kwargs, "candidates", 20),
            min_semantic_score: kwargs.get("min_semantic_score").map_or(0.0, float),
        };
        let found: Vec<NameMatch<usize>> = hybrid
            .search(text(&search[0]), options)
            .await
            .expect("search");
        assert_eq!(matches(&found), search[2], "{} {kwargs}", search[0]);
    }
    let bad: HybridNameSearchOptions = HybridNameSearchOptions {
        cutoff: 1.5,
        ..HybridNameSearchOptions::default()
    };
    let error: RagError = hybrid.search("rio branco", bad).await.expect_err("cutoff");
    assert_eq!(error.to_string(), fixture["bad_cutoff"]["error"]);
    assert_eq!(roles.calls(), fixture["hybrid_calls"]);
    assert_eq!(json!([semantic.len(), hybrid.len()]), fixture["lengths"]);
}

/// Answers after yielding, as an embedder behind a network does.
struct Slow;

impl SupportsEmbed for Slow {
    fn embed<'a>(
        &'a self,
        texts: &'a [String],
        _batch_size: Option<usize>,
    ) -> GenAiFuture<'a, Vec<Vec<f64>>> {
        Box::pin(async move {
            tokio::task::yield_now().await;
            Ok(texts.iter().map(|text| count(text)).collect())
        })
    }
}

#[tokio::test]
async fn concurrent_first_searches_do_not_corrupt_the_index() {
    let bugs: Value = fixtures()["bugs"].take();
    assert!(text(&bugs["concurrent_first_search"][0]).starts_with("IndexError"));
    let index: SemanticNameIndex<i32> =
        SemanticNameIndex::new(Arc::new(Slow), [("Rio", 1), ("Santos", 2)]);
    let options: NameSearchOptions = NameSearchOptions::default();
    let (rio, santos) = tokio::join!(
        index.search("rio", options),
        index.search("santos", options)
    );
    let (rio, santos) = (rio.expect("rio"), santos.expect("santos"));
    assert_eq!((rio[0].value, rio.len()), (1, 2));
    assert_eq!((santos[0].value, santos.len()), (2, 2));
}

#[tokio::test]
async fn a_corpus_without_words_is_indexed() {
    let bugs: Value = fixtures()["bugs"].take();
    assert!(text(&bugs["corpus_without_words"]).starts_with("ZeroDivisionError"));
    let rag: HybridRetriever = HybridRetriever::new(
        CountingEmbedder::new(false),
        Arc::new(InMemoryVectorStore::new()),
    );
    rag.index(&[Chunk::new("--- !!!", "s", 0)])
        .await
        .expect("index");
    let block: String = SupportsRetrieve::retrieve(&rag, "pix", Some(3))
        .await
        .expect("block");
    assert!(block.contains("[1] s\n--- !!!"), "{block}");
}

/// Answers `self.0` vectors whatever it is asked, or fails.
struct Broken(Option<usize>);

impl SupportsEmbed for Broken {
    fn embed<'a>(
        &'a self,
        _texts: &'a [String],
        _batch_size: Option<usize>,
    ) -> GenAiFuture<'a, Vec<Vec<f64>>> {
        Box::pin(async move {
            self.0
                .map(|count| vec![vec![1.0]; count])
                .ok_or_else(|| GenAiError::Failed("model offline".into()))
        })
    }
}

#[tokio::test]
async fn a_broken_embedder_is_an_error() {
    let options: NameSearchOptions = NameSearchOptions::default();
    let index: SemanticNameIndex<i32> =
        SemanticNameIndex::new(Arc::new(Broken(Some(1))), [("a", 1), ("b", 2)]);
    let error: RagError = index.search("a", options).await.expect_err("count");
    assert!(matches!(&error, RagError::Invalid(_)), "{error:?}");
    let offline: Retriever =
        Retriever::new(Arc::new(Broken(None)), Arc::new(InMemoryVectorStore::new()));
    let error: RagError = offline
        .search("a", RetrieverSearchOptions::default())
        .await
        .expect_err("offline");
    assert!(matches!(&error, RagError::GenAi(_)), "{error:?}");
    assert_eq!(error.to_string(), "generation failed: model offline");
    for count in [0, 2] {
        let rag: Retriever = Retriever::new(
            Arc::new(Broken(Some(count))),
            Arc::new(InMemoryVectorStore::new()),
        );
        let error: RagError = rag
            .search("a", RetrieverSearchOptions::default())
            .await
            .expect_err("count");
        assert_eq!(
            error.to_string(),
            format!("the embedder returned {count} vectors for 1 query")
        );
    }
}

/// A provider that answers "slow down" whatever it is asked.
struct Limited;

fn limited() -> GenAiError {
    stream_error("openai", "rate_limit_error", "slow down").into()
}

impl SupportsEmbed for Limited {
    fn embed<'a>(
        &'a self,
        _texts: &'a [String],
        _batch_size: Option<usize>,
    ) -> GenAiFuture<'a, Vec<Vec<f64>>> {
        Box::pin(async { Err(limited()) })
    }
}

impl VectorStore for Limited {
    fn add<'a>(&'a self, _chunks: &'a [Chunk], _vectors: &'a [Vec<f64>]) -> GenAiFuture<'a, ()> {
        Box::pin(async { Err(limited()) })
    }

    fn search<'a>(&'a self, _vector: &'a [f64], _top_k: usize) -> GenAiFuture<'a, Vec<Chunk>> {
        Box::pin(async { Err(limited()) })
    }
}

impl SupportsRerank for Limited {
    fn rerank<'a>(
        &'a self,
        _query: &'a str,
        _chunks: Vec<Chunk>,
        _top_k: Option<usize>,
    ) -> GenAiFuture<'a, Vec<Chunk>> {
        Box::pin(async { Err(limited()) })
    }
}

fn assert_limited(error: &RagError) {
    let RagError::GenAi(GenAiError::Hosted(hosted)) = error else {
        panic!("{error:?}");
    };
    assert_eq!(
        (hosted.kind, hosted.status_code),
        (HostedErrorKind::RateLimit, 429)
    );
}

#[tokio::test]
async fn a_provider_error_arrives_with_its_type() {
    let options: RetrieverSearchOptions = RetrieverSearchOptions::default();
    let chunk: [Chunk; 1] = [Chunk::new("a", "s", 0)];
    let store: Arc<InMemoryVectorStore> = Arc::new(InMemoryVectorStore::new());
    let embedder: Arc<CountingEmbedder> = CountingEmbedder::new(false);

    let rag: HybridRetriever = HybridRetriever::new(Arc::new(Limited), store.clone());
    assert_limited(&rag.index(&chunk).await.expect_err("index"));
    assert_limited(
        &rag.search("a", HybridSearchOptions::default())
            .await
            .expect_err("search"),
    );
    let through: GenAiError = SupportsRetrieve::retrieve(&rag, "a", None)
        .await
        .expect_err("retrieve");
    assert!(matches!(through, GenAiError::Hosted(_)), "{through:?}");

    let stored: Retriever = Retriever::new(embedder.clone(), Arc::new(Limited));
    assert_limited(&stored.index(&chunk).await.expect_err("store"));
    let reranked: Retriever = Retriever::new(embedder, store).with_reranker(Arc::new(Limited));
    assert_limited(&reranked.search("a", options).await.expect_err("reranker"));

    let names: HybridNameIndex<i32> = HybridNameIndex::new(Arc::new(Limited), [("Rio", 1)]);
    assert_limited(
        &names
            .search("rio", HybridNameSearchOptions::default())
            .await
            .expect_err("names"),
    );
}

#[test]
fn a_rag_error_crosses_the_traits_and_becomes_a_500() {
    let failed: GenAiError = RagError::Failed("no extension".to_owned()).into();
    assert!(matches!(&failed, GenAiError::Failed(_)), "{failed:?}");
    let back: RagError = failed.into();
    assert!(
        matches!(&back, RagError::Failed(message) if message == "no extension"),
        "{back:?}"
    );
    let invalid: GenAiError = RagError::Invalid("bad".to_owned()).into();
    assert!(matches!(RagError::from(invalid), RagError::Invalid(_)));
    for error in [
        RagError::Invalid("bad".to_owned()),
        RagError::Failed("bad".to_owned()),
        RagError::from(limited()),
        RagError::Database("closed".into()),
    ] {
        assert_eq!(AppError::from(error).status_code, 500);
    }
}

#[test]
fn cosine_similarity_refuses_two_dimensions() {
    let error: GenAiError = cosine_similarity(&[1.0], &[1.0, 0.0]).expect_err("dimensions");
    assert!(matches!(&error, GenAiError::Invalid(_)));
    assert_eq!(error.to_string(), "vectors differ in length: 1 vs 2");
}

/// The attributes of `genai_span("retrieve", getattr(embedder, "model_id",
/// "rag"), **{"gen_ai.request.top_k": top_k})`, read in `retriever.py`.
#[cfg(feature = "otel")]
#[tokio::test]
async fn a_search_opens_the_retrieve_span() {
    use opentelemetry::{Key, Value as OtelValue, global};
    use opentelemetry_sdk::trace::{InMemorySpanExporter, SdkTracerProvider, SpanData};

    struct Named;

    impl SupportsEmbed for Named {
        fn embed<'a>(
            &'a self,
            texts: &'a [String],
            _batch_size: Option<usize>,
        ) -> GenAiFuture<'a, Vec<Vec<f64>>> {
            Box::pin(async move { Ok(texts.iter().map(|text| count(text)).collect()) })
        }

        fn model_id(&self) -> Option<&str> {
            Some("span-test-model")
        }
    }

    let exporter: InMemorySpanExporter = InMemorySpanExporter::default();
    let provider: SdkTracerProvider = SdkTracerProvider::builder()
        .with_simple_exporter(exporter.clone())
        .build();
    global::set_tracer_provider(provider);
    let options: RetrieverSearchOptions = RetrieverSearchOptions {
        top_k: 7,
        ..RetrieverSearchOptions::default()
    };
    let named: Retriever = Retriever::new(Arc::new(Named), Arc::new(InMemoryVectorStore::new()));
    named.search("segredo", options).await.expect("search");
    let unnamed: Retriever = Retriever::new(
        CountingEmbedder::new(false),
        Arc::new(InMemoryVectorStore::new()),
    );
    unnamed.search("segredo", options).await.expect("search");
    let spans: Vec<SpanData> = exporter.get_finished_spans().expect("spans");
    for name in ["retrieve span-test-model", "retrieve rag"] {
        let span: &SpanData = spans
            .iter()
            .find(|span| {
                span.name == name
                    && span.attributes.iter().any(|attribute| {
                        attribute.key == Key::from_static_str("gen_ai.request.top_k")
                            && attribute.value == OtelValue::I64(7)
                    })
            })
            .expect(name);
        assert!(!format!("{span:?}").contains("segredo"));
    }
}
