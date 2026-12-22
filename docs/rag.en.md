# RAG: context for the model

A model only knows what it was trained on. `genai::rag` finds what is missing
(in your documents, on the web, in what the user said before) and builds the
block that goes in the prompt. It is the port of `tempest_fastapi_sdk.genai.rag`,
compared with Python v1.0.0 in `tests/genai_rag_contract.rs`.

```toml
[dependencies]
tempest-rust-sdk = { version = "0.1.0", features = ["http", "postgres"] }
```

The core compiles with no feature at all. `http` brings the web search and the
page reader; `db` (with `postgres`) brings the pgvector tables. No model runs
inside the process: you produce the vectors, through the `SupportsEmbed` trait.

## Slice and build the context

`chunk_text` cuts the text into overlapping pieces, so a fact on a boundary is
whole in at least one of them. `build_context` numbers each source and says where
it came from, so the model can cite it.

```rust
use tempest_rust_sdk::genai::rag::{ChunkTextOptions, ContextOptions, build_context, chunk_text};

let manual = "O reembolso sai em 7 dias. O pedido é feito pelo aplicativo.";
let options = ChunkTextOptions { max_chars: 40, overlap: 10, ..Default::default() };
let chunks = chunk_text(manual, "manual.pdf", options).unwrap();
assert_eq!(chunks.len(), 2);

let context = build_context("Quando sai o reembolso?", &chunks, ContextOptions::default());
assert!(context.contains("[1] manual.pdf"));
```

`SearchResult` and `Chunk` can go in the same call, as `ContextSource`.

## Search your documents

`Retriever` ties an embedder to a `VectorStore`. `HybridRetriever` adds BM25,
which finds the exact term (an acronym, a code, a proper noun) that the vector
misses, and fuses both rankings with `reciprocal_rank_fusion`.

```rust
use std::sync::Arc;
use tempest_rust_sdk::genai::rag::{
    Chunk, HybridRetrieveOptions, HybridRetriever, InMemoryVectorStore,
};
use tempest_rust_sdk::genai::{GenAiFuture, SupportsEmbed};

struct LetterCount;

impl SupportsEmbed for LetterCount {
    fn embed<'a>(
        &'a self,
        texts: &'a [String],
        _batch_size: Option<usize>,
    ) -> GenAiFuture<'a, Vec<Vec<f64>>> {
        Box::pin(async move {
            let count = |text: &String, letter: char| text.matches(letter).count() as f64;
            Ok(texts
                .iter()
                .map(|text| ('a'..='z').map(|letter| count(text, letter)).collect())
                .collect())
        })
    }
}

# tokio::runtime::Builder::new_current_thread().build().unwrap().block_on(async {
let rag = HybridRetriever::new(Arc::new(LetterCount), Arc::new(InMemoryVectorStore::new()));
rag.index(&[
    Chunk::new("O BACEN regula o Pix.", "pix.md", 0),
    Chunk::new("Boleto vence em 3 dias.", "boleto.md", 0),
])
.await
.unwrap();

let context = rag.retrieve("quem é o BACEN?", HybridRetrieveOptions::default()).await.unwrap();
assert!(context.contains("[1] pix.md"));
# });
```

!!! note "Indexing replaces"
    Each `index` drops what the sources of the batch held before. Pass every
    chunk of a source in the same call.

If your model tells a question from a document, implement `embed_query` and
`embed_passages` too. The prefixes of `nomic-embed-text` and of the E5 family are
in `genai::NOMIC_EMBED_TEXT_PREFIXES` and
`genai::MULTILINGUAL_E5_PREFIXES`. To reorder the
candidates with another model, implement `SupportsRerank` and call
`Retriever::with_reranker`.

## Store in PostgreSQL

`InMemoryVectorStore` is for tests and small corpora. In production,
`PgVectorStore` uses the pgvector extension of the database the service already
has.

```rust
use std::num::NonZeroU32;
use sea_orm::DatabaseConnection;
use tempest_rust_sdk::genai::rag::{AnnIndex, PgSearchOptions, PgVectorStore, RagError};

# async fn run(db: DatabaseConnection, query: Vec<f64>) -> Result<(), RagError> {
let store = PgVectorStore::new(db, 768, "rag_chunks")?;
store
    .ensure_schema(Some(AnnIndex::Hnsw { m: NonZeroU32::new(16), ef_construction: None }))
    .await?;
let options = PgSearchOptions { top_k: 10, ef_search: NonZeroU32::new(100), ..Default::default() };
for chunk in store.search(&query, options).await? {
    println!("{:?} {}", chunk.score, chunk.source);
}
# Ok(())
# }
```

Without an `AnnIndex` the search is exact. The approximate index trades precision
for speed; asking again with other parameters is an error, never a silent
rebuild. Create the `IvfFlat` one after loading the corpus, because its centers
come from the rows that already exist.

!!! warning "`CREATE EXTENSION` needs permission"
    `ensure_schema` creates the extension, the table and the indexes. If the
    application's role cannot create an extension, run `CREATE EXTENSION vector`
    beforehand as one that can.

## Search a list of names

`SemanticNameIndex` searches by meaning. `HybridNameIndex` joins meaning and
spelling: it finds `"rio de janiero"` through the typo and
`"cidade maravilhosa"` ("marvelous city") through the sense.

```rust
use std::sync::Arc;
use tempest_rust_sdk::genai::SupportsEmbed;
use tempest_rust_sdk::genai::rag::{HybridNameIndex, HybridNameSearchOptions, RagError};

# async fn run(embedder: Arc<dyn SupportsEmbed>) -> Result<(), RagError> {
let index = HybridNameIndex::new(embedder, [("Rio de Janeiro", 3304557), ("Santos", 3548500)]);
let options = HybridNameSearchOptions::default();
let typo = index.search("rio de janiero", options).await?;
let meaning = index.search("cidade maravilhosa", options).await?;
# let _ = (typo, meaning);
# Ok(())
# }
```

## Search the web

`SearxngBackend` queries your SearXNG (enable `json` under `formats` in
`settings.yml`). Without an extractor, the context uses the search snippets. With
one, each page is downloaded and read.

```rust
use std::sync::Arc;
use tempest_rust_sdk::genai::rag::{
    ContentExtractor, ContentExtractorOptions, SearxngBackend, SearxngBackendOptions,
    WebRetrieveOptions, WebSearch,
};
use tempest_rust_sdk::http_client::{HttpClient, HttpClientOptions};

fn main_text(html: &str) -> Option<String> {
    let (_, rest) = html.split_once("<article>")?;
    Some(rest.split_once("</article>")?.0.to_owned())
}

# async fn run() -> Result<(), Box<dyn std::error::Error>> {
let http = HttpClient::new(HttpClientOptions::default())?;
let backend =
    SearxngBackend::new("http://localhost:8080", http, SearxngBackendOptions::default());
let web = WebSearch::new(Arc::new(backend));

let extractor = ContentExtractor::new(Arc::new(main_text), ContentExtractorOptions::default())?;
let options = WebRetrieveOptions { extractor: Some(extractor), ..Default::default() };
let context = web.retrieve("o que é Pix?", options).await?;
# let _ = context;
# Ok(())
# }
```

The SDK ships no text extractor: Python uses `trafilatura`, which has no
equivalent here. The `main_text` above only shows the shape. In production, pass
the extraction crate you trust.

!!! danger "The URL comes from a stranger"
    The search engine or the user picks the page. `ContentExtractor` refuses a
    scheme other than `http`/`https`, a private address (after a redirect too,
    and even if the DNS changes along the way), a body above 5 MiB and content
    that is not text. Turn `allow_private_networks` on only if the URLs are
    yours.

No page fails the call: one that cannot be read comes back as `failed`, and the
context uses its snippet.

## Remember what the user said

`PgChatMemory` keeps each user's messages and returns the closest ones to the
question, giving weight to the recent ones. A search never reads another user's
rows.

```rust
use std::sync::Arc;
use chrono::Utc;
use sea_orm::{DatabaseConnection, TransactionTrait};
use tempest_rust_sdk::genai::SupportsEmbed;
use tempest_rust_sdk::genai::rag::{
    MemoryMessage, MemorySearch, PgChatMemory, PgChatMemoryOptions,
};

# async fn run(
#     embedder: Arc<dyn SupportsEmbed>,
#     db: DatabaseConnection,
# ) -> Result<(), Box<dyn std::error::Error>> {
let memory = PgChatMemory::new(embedder, db.clone(), 768, PgChatMemoryOptions::default())?;
memory.ensure_schema(None).await?;
memory
    .index(MemoryMessage {
        user_id: "ana",
        chat_id: "chat-1",
        message_id: "msg-1",
        role: "user",
        content: "Moro em Teresina",
        created_at: Utc::now(),
    })
    .await?;

let hits = memory
    .search(MemorySearch { exclude_chat_id: Some("chat-2"), ..MemorySearch::new("ana", "onde moro?") })
    .await?;
# let _ = hits;

let transaction = db.begin().await?;
memory.delete_for_chat_in(&transaction, "ana", "chat-1").await?;
transaction.commit().await?;
# Ok(())
# }
```

`delete_for_chat_in` and `delete_for_user_in` run in your transaction: the chat
and its memory go together, or neither goes.

## When something fails

Every method returns `RagError`. The error of your embedder, reranker, store or
web search arrives whole in `RagError::GenAi`, so a `429` from the provider is
still a `429`:

```rust
use tempest_rust_sdk::genai::rag::RagError;
use tempest_rust_sdk::genai::{GenAiError, HostedErrorKind};

fn retry_after(error: &RagError) -> Option<f64> {
    match error {
        RagError::GenAi(GenAiError::Hosted(hosted)) if hosted.kind == HostedErrorKind::RateLimit => {
            hosted.retry_after
        }
        _ => None,
    }
}
# assert!(retry_after(&RagError::Invalid("x".to_owned())).is_none());
```

In a handler, `?` turns `RagError` into an `AppError`: a logged `500`, without
the question and without the text of the pages.

A `Retriever` search opens a `retrieve` span (feature `otel`). Implement
`SupportsEmbed::model_id` for it to carry the model's name; without it, the name
is `rag`.

## Different from Python

- The text extractor is yours (`TextExtractor`). Chroma, PDF reading and the
  local reranker are left out.
- `ContentExtractor` creates its own HTTP client, because the network protection
  lives in it, and refuses content that is not text.
- The SearXNG error does not show the URL, which carries the user's question.
- A `null` title or snippet from SearXNG becomes empty text, not `"None"`.
- `SemanticNameIndex` adds in `f64`; Python with NumPy uses `float32`. The values
  differ around the seventh decimal place.
- The parameters of each approximate index live in the `AnnIndex` variant: mixing
  `lists` with HNSW does not compile.

## Recap

- `chunk_text` slices, `build_context` builds the block of the prompt.
- `HybridRetriever` searches by meaning and by exact term.
- `PgVectorStore` and `PgChatMemory` use the PostgreSQL you already have.
- `WebSearch` with `ContentExtractor` reads strangers' pages without opening your
  network.
