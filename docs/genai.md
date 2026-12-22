# IA generativa: texto, ferramentas e embeddings

Gere texto, JSON tipado e vetores por Anthropic, OpenAI, Gemini, DeepSeek ou
qualquer servidor que fale a API da OpenAI (vLLM, TGI). É o porte de
`tempest_fastapi_sdk.genai`, comparado com o Python v1.0.0 em
`tests/genai_contract.rs` e `tests/genai_hosted_contract.rs`.

```toml
[dependencies]
tempest-rust-sdk = { version = "0.1.0", features = ["genai-hosted", "settings"] }
```

Os contratos (traits, mensagens, contagem de tokens, leitura de JSON, cache,
batching) compilam sempre. `genai-hosted` traz os provedores, `cache` traz o
`RedisGenerationCache` e `otel` exporta os spans.

!!! tip "Um chat completo"
    Moderação, memória, web, ferramentas e as rotas já montadas estão em
    [Chat completo](genai-chat.md).

## Primeira geração

`hosted_generator` escolhe o provedor pelo id do modelo. Trocar de provedor é
trocar o id:

```rust
use tempest_rust_sdk::genai::{
    GenAiError, GenerationConfig, HostedGenerator, HostedGeneratorOptions, SupportsGenerate,
    hosted_generator,
};

async fn summarize(text: &str, api_key: &str) -> Result<String, GenAiError> {
    let generator: HostedGenerator =
        hosted_generator(HostedGeneratorOptions::new("claude-opus-5-5", api_key))?;
    let config = GenerationConfig {
        max_new_tokens: Some(300),
        ..GenerationConfig::default()
    };
    generator.generate(text, config.into()).await
}
```

O id não diz o provedor? Passe `provider` nas opções.

## Chaves pelas settings

`HostedGenAiSettings` lê chave, URL e modelo de cada provedor do ambiente, e
cada `*_kwargs()` vira as opções do gerador com `.into()`. A chave não aparece
em `Debug`, erro nem log.

```rust
use tempest_rust_sdk::genai::{HostedGenerator, hosted_generator};
use tempest_rust_sdk::settings::{BaseAppSettings, HostedGenAiSettings, SettingsSources};

let settings = HostedGenAiSettings::load_from(SettingsSources::new().with_envs([
    ("GOOGLE_API_KEY", "chave"),
    ("GOOGLE_MODEL", "gemini-pro"),
]))
.unwrap();
let kwargs = settings.hosted_kwargs("gemini-pro", None).unwrap();
let generator: HostedGenerator = hosted_generator(kwargs.into()).unwrap();
assert!(matches!(generator, HostedGenerator::OpenAiCompat(_)));
assert!(!format!("{generator:?}").contains("chave"));
```

## Resposta em pedaços

Nada sai antes do primeiro `next()`. Descartar o stream fecha a conexão, e o
provedor para de gerar:

```rust
use tempest_rust_sdk::genai::{ChatMessage, GenAiError, GenAiStream, GenerationOptions, TextBackend};

async fn answer(backend: &dyn TextBackend, question: &str) -> Result<String, GenAiError> {
    let messages = [ChatMessage::system("Seja breve."), ChatMessage::user(question)];
    let Some(chat) = backend.chat_streaming() else {
        return backend.chat(&messages, GenerationOptions::default()).await;
    };
    let mut stream: GenAiStream<String> = chat.stream_chat(&messages, GenerationOptions::default());
    let mut reply = String::new();
    while let Some(piece) = stream.next().await {
        reply.push_str(&piece?);
    }
    Ok(reply)
}
```

Um erro que chega no meio do stream é um `Err`, nunca um fim silencioso.

## JSON tipado

O `derive(Schema)` gera o JSON Schema do struct, igual ao do Pydantic, e o
provedor responde nele. `complete_structured` devolve o valor junto do motivo
da parada e do custo; `chat_structured` devolve só o valor, ou o erro.

```rust
use tempest_rust_sdk::Schema;
use tempest_rust_sdk::genai::{
    ChatMessage, CompleteStructuredOptions, Effort, GenAiError, StopReason,
    StructuredCompletionBackend,
};

/// Uma nota fiscal.
#[derive(Schema)]
struct Invoice {
    #[schema(description = "Como impresso", min_length = 1)]
    number: String,
    #[schema(gt = 0)]
    total: f64,
}

async fn read_invoice(
    backend: &impl StructuredCompletionBackend,
    text: &str,
) -> Result<Option<Invoice>, GenAiError> {
    let reply = backend
        .complete_structured::<Invoice>(
            &[ChatMessage::user(text)],
            CompleteStructuredOptions {
                effort: Some(Effort::Low),
                ..CompleteStructuredOptions::default()
            },
        )
        .await?;
    match reply.stop_reason {
        StopReason::End => Ok(reply.output),
        _ => Ok(None),
    }
}

assert_eq!(Invoice::model_json_schema()["required"][0], "number");
```

## Ferramentas

Um agente guarda um `&dyn ChatBackend` e pergunta a ele, com
`tool_calling()`, se sabe chamar ferramentas:

```rust
use serde_json::json;
use tempest_rust_sdk::genai::{ChatBackend, ChatMessage, GenAiError, GenerationOptions};

async fn turn(
    backend: &dyn ChatBackend,
    history: &mut Vec<ChatMessage>,
) -> Result<(), GenAiError> {
    let tools = [json!({
        "type": "function",
        "function": {
            "name": "weather",
            "parameters": {"type": "object", "properties": {"city": {"type": "string"}}}
        }
    })];
    let reply: ChatMessage = match backend.tool_calling() {
        Some(caller) => {
            caller
                .chat_with_tools(history, &tools, GenerationOptions::default())
                .await?
        }
        None => ChatMessage::assistant(backend.chat(history, GenerationOptions::default()).await?),
    };
    history.push(reply);
    Ok(())
}
```

A mesma conversa e as mesmas ferramentas servem a todos: o `AnthropicGenerator`
traduz as duas para a Messages API.

## Erros e repetição

`429`, `500`, `502`, `503` e `504` (e `529`, na Anthropic) são repetidos com
backoff antes de virar erro. Uma leitura que estourou o `timeout` não é: a geração já foi cobrada. O que sobra é um
`GenAiError::Hosted`, com status, tipo e `retry_after`:

```rust
use tempest_rust_sdk::genai::{GenAiError, HostedErrorKind};

fn retry_in(error: &GenAiError) -> Option<f64> {
    match error {
        GenAiError::Hosted(error) if error.kind == HostedErrorKind::RateLimit => {
            Some(error.retry_after.unwrap_or(1.0))
        }
        _ => None,
    }
}

assert_eq!(retry_in(&GenAiError::Invalid("x".to_owned())), None);
```

!!! note
    A resposta do modelo e o corpo cru do provedor ficam fora do texto do erro.
    O `detail` do `HostedApiError` tem o corpo, sem a chave, para quem for
    investigar.

## Embeddings

```rust
use tempest_rust_sdk::genai::{
    GenAiError, OpenAiCompatEmbedder, OpenAiCompatEmbedderOptions, SupportsEmbed,
};

async fn embed(texts: &[String], api_key: &str) -> Result<Vec<Vec<f64>>, GenAiError> {
    let embedder = OpenAiCompatEmbedder::new(OpenAiCompatEmbedderOptions {
        dimensions: Some(256),
        ..OpenAiCompatEmbedderOptions::new("text-embedding-3-small", api_key)
    })?;
    embedder.embed_passages(texts, None).await
}
```

`query_prefix` e `passage_prefix` atendem modelos treinados com um prefixo para
a pergunta e outro para o documento.

## Cache de respostas

`cached_generate` guarda só a geração que se repete: `do_sample` em `false` ou
`temperature` em `0`. Fora disso, o modelo roda sempre.

```rust
use serde_json::{Map, Value, json};
use tempest_rust_sdk::genai::{
    CachedGenerateOptions, GenAiError, InMemoryGenerationCache, cached_generate,
};

# tokio::runtime::Builder::new_current_thread().build().unwrap().block_on(async {
let cache = InMemoryGenerationCache::default();
let params: Map<String, Value> = Map::from_iter([("do_sample".to_owned(), json!(false))]);
for _ in 0..2 {
    let text: String = cached_generate(
        Some(&cache),
        "claude-opus-5-5",
        "2 + 2?",
        &params,
        || async { Ok::<String, GenAiError>("4".to_owned()) },
        CachedGenerateOptions::default(),
    )
    .await
    .unwrap();
    assert_eq!(text, "4");
}
assert_eq!(cache.len(), 1);
# });
```

## Custo por usuário e métricas

`generate_with_usage` e `chat_with_usage` devolvem os tokens junto do texto.
[Uso e métricas](genai-usage.md) mostra como guardar o custo por usuário e
publicar as chamadas no Prometheus.

## Recapitulando

- `hosted_generator` monta o gerador pelo id do modelo.
- Peça a capacidade ao backend: `tool_calling()`, `chat_streaming()`,
  `tool_streaming()`.
- `derive(Schema)` basta para receber JSON tipado.
- Descartar o stream cancela a geração.
