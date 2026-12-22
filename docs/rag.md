# RAG: contexto para o modelo

Um modelo só sabe o que treinou. O `genai::rag` busca o que falta (nos seus
documentos, na web, no que o usuário já disse) e monta o bloco que vai no
prompt. É o porte de `tempest_fastapi_sdk.genai.rag`, comparado com o Python
v1.0.0 em `tests/genai_rag_contract.rs`.

```toml
[dependencies]
tempest-rust-sdk = { version = "0.1.0", features = ["http", "postgres"] }
```

O núcleo compila sem feature nenhuma. `http` traz a busca web e a leitura de
páginas; `db` (com `postgres`) traz as tabelas pgvector. Nenhum modelo roda
dentro do processo: quem gera os vetores é você, pelo trait `SupportsEmbed`.

## Fatiar e montar o contexto

`chunk_text` corta o texto em pedaços que se sobrepõem, para que um fato na
divisa apareça inteiro em pelo menos um deles. `build_context` numera cada fonte
e diz de onde ela veio, para o modelo poder citar.

```rust
use tempest_rust_sdk::genai::rag::{ChunkTextOptions, ContextOptions, build_context, chunk_text};

let manual = "O reembolso sai em 7 dias. O pedido é feito pelo aplicativo.";
let options = ChunkTextOptions { max_chars: 40, overlap: 10, ..Default::default() };
let chunks = chunk_text(manual, "manual.pdf", options).unwrap();
assert_eq!(chunks.len(), 2);

let context = build_context("Quando sai o reembolso?", &chunks, ContextOptions::default());
assert!(context.contains("[1] manual.pdf"));
```

`SearchResult` e `Chunk` podem ir juntos na mesma chamada, como `ContextSource`.

## Buscar nos seus documentos

`Retriever` liga um embedder a um `VectorStore`. `HybridRetriever` soma a isso o
BM25, que acha o termo exato (sigla, código, nome próprio) que o vetor deixa
passar, e funde os dois rankings com `reciprocal_rank_fusion`.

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

!!! note "Indexar substitui"
    Cada `index` apaga o que as fontes do lote tinham antes. Passe todos os
    pedaços de uma fonte na mesma chamada.

Se o seu modelo separa pergunta de documento, implemente também `embed_query` e
`embed_passages`. Os prefixos do `nomic-embed-text` e da família E5 estão em
`genai::NOMIC_EMBED_TEXT_PREFIXES` e `genai::MULTILINGUAL_E5_PREFIXES`. Para reordenar os
candidatos com outro modelo, implemente `SupportsRerank` e chame
`Retriever::with_reranker`.

## Guardar no PostgreSQL

`InMemoryVectorStore` serve para teste e acervo pequeno. Em produção,
`PgVectorStore` usa a extensão pgvector do banco que o serviço já tem.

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

Sem `AnnIndex` a busca é exata. O índice aproximado troca precisão por
velocidade; pedir de novo com outros parâmetros é erro, nunca reconstrução
silenciosa. Crie o `IvfFlat` depois de carregar o acervo, porque os centros dele
saem das linhas que já existem.

!!! warning "`CREATE EXTENSION` pede permissão"
    O `ensure_schema` cria a extensão, a tabela e os índices. Se o usuário da
    aplicação não pode criar extensão, rode `CREATE EXTENSION vector` antes, com
    um que possa.

## Buscar numa lista de nomes

`SemanticNameIndex` procura pelo significado. `HybridNameIndex` junta
significado e grafia: acha `"rio de janiero"` pelo erro de digitação e
`"cidade maravilhosa"` pelo sentido.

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

## Buscar na web

`SearxngBackend` consulta o seu SearXNG (habilite `json` em `formats`, no
`settings.yml`). Sem extrator, o contexto usa os resumos do buscador. Com um,
cada página é baixada e lida.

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

O SDK não traz um extrator de texto: o Python usa o `trafilatura`, que não tem
equivalente aqui. O `main_text` acima só mostra a forma. Em produção, passe a
crate de extração em que você confia.

!!! danger "A URL vem de um estranho"
    Quem escolhe a página é o buscador ou o usuário. O `ContentExtractor` recusa
    esquema que não seja `http`/`https`, endereço privado (também depois de um
    redirecionamento, e mesmo que o DNS mude no meio do caminho), corpo acima de
    5 MiB e conteúdo que não seja texto. Só ligue `allow_private_networks` se as
    URLs forem suas.

Nenhuma página derruba a chamada: a que falha volta com `failed` e o contexto
usa o resumo dela.

## Lembrar do que o usuário disse

`PgChatMemory` guarda as mensagens de cada usuário e devolve as mais parecidas
com a pergunta, dando peso às recentes. Uma busca nunca lê as linhas de outro
usuário.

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

`delete_for_chat_in` e `delete_for_user_in` rodam na sua transação: a conversa e
a memória dela somem juntas, ou nenhuma some.

## Quando algo falha

Todo método devolve `RagError`. O erro do seu embedder, do reranker, do store ou
da busca web chega inteiro em `RagError::GenAi`, então um `429` do provedor
continua sendo um `429`:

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

Num handler, `?` converte `RagError` em `AppError`: um `500` registrado no log,
sem a pergunta e sem o texto das páginas.

A busca do `Retriever` abre um span `retrieve` (feature `otel`). Implemente
`SupportsEmbed::model_id` para ele levar o nome do modelo; sem isso, sai `rag`.

## Diferente do Python

- O extrator de texto é seu (`TextExtractor`). Chroma, leitura de PDF e o
  reranker local ficam de fora.
- `ContentExtractor` cria o próprio cliente HTTP, porque é nele que mora a
  proteção de rede, e recusa conteúdo que não é texto.
- O erro do SearXNG não mostra a URL, que leva a pergunta do usuário.
- Título ou resumo `null` do SearXNG vira texto vazio, não `"None"`.
- `SemanticNameIndex` soma em `f64`; o Python com NumPy usa `float32`. Os
  valores diferem por volta da sétima casa.
- Os parâmetros de cada índice aproximado ficam na variante do `AnnIndex`:
  misturar `lists` com HNSW não compila.

## Recapitulando

- `chunk_text` fatia, `build_context` monta o bloco do prompt.
- `HybridRetriever` busca por significado e por termo exato.
- `PgVectorStore` e `PgChatMemory` usam o PostgreSQL que você já tem.
- `WebSearch` com `ContentExtractor` lê páginas de estranhos sem abrir a sua
  rede.
