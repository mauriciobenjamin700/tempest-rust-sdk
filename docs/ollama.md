# Ollama: LLM e embeddings na sua máquina

Gera texto, chama ferramentas, preenche structs e cria embeddings num daemon
[Ollama](https://ollama.com), por HTTP. É o porte de
`tempest_fastapi_sdk.genai.ollama`, comparado byte a byte com o Python v1.0.0
em `tests/genai_ollama_contract.rs`.

```toml
[dependencies]
tempest-rust-sdk = { version = "0.1.0", features = ["genai-ollama"] }
```

O daemon baixa, quantiza e descarrega os modelos. Aqui não há `load()`: basta o
modelo já ter sido baixado.

```bash
ollama pull llama3.2
ollama pull nomic-embed-text
```

## Gerar texto

O `OllamaGenerator` implementa os traits de `genai`, então o serviço que recebe
um `dyn TextBackend` troca de provedor sem mudar de código.

```rust
use tempest_rust_sdk::genai::ollama::{OllamaGenerator, OllamaGeneratorOptions};
use tempest_rust_sdk::genai::{
    ChatBackend, ChatMessage, ChatStreamingBackend, GenAiError, GenerationConfig,
    GenerationOptions, SupportsGenerate,
};

# async fn run() -> Result<(), GenAiError> {
let generator = OllamaGenerator::new(OllamaGeneratorOptions::new("llama3.2"))?;

let config = GenerationConfig { max_new_tokens: Some(128), ..GenerationConfig::default() };
let texto: String = generator.generate("Explique Pix em uma frase.", config.into()).await?;

let conversa = [
    ChatMessage::system("Você responde em PT-BR."),
    ChatMessage::user("O que é Pix?"),
];
let resposta: String = generator.chat(&conversa, GenerationOptions::default()).await?;

let mut pedacos = generator.stream_chat(&conversa, GenerationOptions::default());
while let Some(pedaco) = pedacos.next().await {
    print!("{}", pedaco?);
}
# let _ = (texto, resposta);
# Ok(())
# }
```

O `GenerationConfig` vira as `options` do Ollama: `max_new_tokens` é
`num_predict`, `repetition_penalty` é `repeat_penalty` e `do_sample: false` é
temperatura `0`. O que for só do Ollama (`mirostat`, `num_thread`) vai em
`overrides`.

A requisição do stream sai no primeiro `next()`. Largar o stream fecha a conexão,
e o daemon para de gerar.

!!! warning "Stream que acaba antes da hora é erro"
    A última linha do daemon traz `done: true`. Se a conexão fechar sem ela, o
    stream termina em `OllamaErrorKind::Interrupted`. O Python termina como se a
    resposta estivesse completa.

## A janela de contexto

O daemon lê no máximo `num_ctx` tokens (4096 por padrão) e **corta o resto sem
avisar**. Fixe a janela no gerador. Para falhar em vez de cortar, use
`truncate: Some(false)`.

```rust
use std::num::NonZeroU32;

use tempest_rust_sdk::genai::GenAiError;
use tempest_rust_sdk::genai::ollama::{
    KeepAlive, OllamaErrorKind, OllamaGenerator, OllamaGeneratorOptions,
};

let generator = OllamaGenerator::new(OllamaGeneratorOptions {
    num_ctx: NonZeroU32::new(32_768),
    truncate: Some(false),
    keep_alive: Some(KeepAlive::from("10m")),
    ..OllamaGeneratorOptions::new("llama3.2")
})
.unwrap();
assert_eq!(generator.model(), "llama3.2");

fn explica(erro: &GenAiError) -> String {
    match erro {
        GenAiError::Ollama(ollama) => match ollama.kind {
            OllamaErrorKind::ContextExceeded { prompt_tokens, context_window } => {
                format!("{prompt_tokens:?} tokens não cabem em {context_window:?}")
            }
            OllamaErrorKind::Status(404) => "rode ollama pull".to_owned(),
            _ => ollama.to_string(),
        },
        outro => outro.to_string(),
    }
}
# let _ = explica;
```

Sem `truncate: Some(false)`, a contagem do daemon denuncia o corte: o SDK loga um
aviso no alvo `tempest_rust_sdk::genai::ollama` com o modelo, os tokens e a
janela.

## Raciocínio

`think` liga, desliga ou gradua o raciocínio. Vale para o gerador inteiro, ou para
uma chamada com `OllamaCallOptions`, que vira o `GenerationOptions` de qualquer
trait.

```rust
use tempest_rust_sdk::genai::GenerationOptions;
use tempest_rust_sdk::genai::ollama::{OllamaCallOptions, ThinkLevel};

let opcoes: GenerationOptions = OllamaCallOptions {
    think: Some(ThinkLevel::Low),
    ..OllamaCallOptions::default()
}
.into();
assert_eq!(opcoes.overrides["think"], "low");
```

O raciocínio não se mistura com a resposta. Só o `chat_with_tools` o devolve, em
`extra["thinking"]`. Modelo que não raciocina responde
`OllamaErrorKind::ThinkingUnsupported`.

## Ferramentas

`chat_with_tools` devolve o turno do modelo com as chamadas. Rode a ferramenta,
junte o resultado à conversa e pergunte de novo. No stream, o texto chega em
pedaços e as chamadas vêm juntas, no fim.

```rust
use serde_json::json;
use tempest_rust_sdk::genai::ollama::OllamaGenerator;
use tempest_rust_sdk::genai::{
    ChatMessage, ChatStreamEvent, GenAiError, GenerationOptions, ToolCallingBackend,
    ToolStreamingBackend,
};

# async fn run(generator: OllamaGenerator) -> Result<(), GenAiError> {
let ferramentas = [json!({"type": "function", "function": {
    "name": "hora",
    "description": "Hora atual.",
    "parameters": {"type": "object", "properties": {}},
}})];
let mut conversa = vec![ChatMessage::user("Que horas são?")];

let turno: ChatMessage = generator
    .chat_with_tools(&conversa, &ferramentas, GenerationOptions::default())
    .await?;
let chamada = turno.tool_calls.first().and_then(|chamada| chamada.id.clone());
conversa.push(turno);
conversa.push(ChatMessage::tool("10:00", chamada));

let mut eventos =
    generator.stream_chat_with_tools(&conversa, &ferramentas, GenerationOptions::default());
while let Some(evento) = eventos.next().await {
    match evento? {
        ChatStreamEvent::TextDelta(texto) => print!("{texto}"),
        ChatStreamEvent::ToolCalls(chamadas) => println!("{}", chamadas.len()),
    }
}
# Ok(())
# }
```

## Resposta em struct

O schema da struct vai no campo `format` e o daemon só deixa o modelo escrever
JSON nesse formato. Todo campo vai como obrigatório, até o que tem padrão: assim o
modelo não pula um campo e o padrão não passa por resposta.

```rust
use tempest_rust_sdk::Schema;
use tempest_rust_sdk::genai::ollama::OllamaGenerator;
use tempest_rust_sdk::genai::{GenAiError, GenerationOptions};

/// Uma nota fiscal.
#[derive(Schema)]
struct Nota {
    numero: String,
    total_centavos: i64,
    observacao: Option<String>,
}

# async fn run(generator: OllamaGenerator, documento: &str) -> Result<(), GenAiError> {
let nota: Nota = generator
    .generate_structured(documento, Some("Extraia os campos."), GenerationOptions::default())
    .await?;
println!("{} {} {:?}", nota.numero, nota.total_centavos, nota.observacao);
# Ok(())
# }
```

Com uma conversa pronta, use `chat_structured`. Se o modelo ignorar o formato, o
erro é `OllamaErrorKind::FormatIgnored`, com o começo da resposta em `content`.
Alguns modelos fazem isso com `think: Some(ThinkLevel::Off)`.

## Embeddings

```rust
use tempest_rust_sdk::genai::ollama::{OllamaEmbedder, OllamaEmbedderOptions};
use tempest_rust_sdk::genai::{GenAiError, SupportsEmbed};

# async fn run() -> Result<(), GenAiError> {
let embedder = OllamaEmbedder::new(OllamaEmbedderOptions {
    query_prefix: "search_query: ".to_owned(),
    passage_prefix: "search_document: ".to_owned(),
    ..OllamaEmbedderOptions::new("nomic-embed-text")
})?;
let trechos = vec!["Pix é instantâneo.".to_owned(), "Boleto compensa em um dia.".to_owned()];
let vetores: Vec<Vec<f64>> = embedder.embed_passages(&trechos, None).await?;
let busca: Vec<Vec<f64>> = embedder.embed_query(&["como pagar?".to_owned()], None).await?;
# let _ = (vetores, busca);
# Ok(())
# }
```

Cada requisição leva até 32 textos; o segundo argumento muda isso. `embed` não usa
prefixo nenhum. Trocar o prefixo muda todos os vetores: refaça o índice.

## Fala

`OllamaSpeech` transcreve e sintetiza no mesmo daemon: veja [Fala](genai-speech.md).

## Tempo limite e novas tentativas

O cliente refaz erro de conexão e status `429` e `5xx`, mas **não** refaz leitura
que estourou o tempo (`timeout`, 120 s): o daemon aborta a geração quando o
cliente desiste, e a nova tentativa começaria do zero. Passe a sua `retry_policy`
para mudar isso, ou o seu `http_client` para dividir as conexões.

## Diferente do Python

- `think` e `truncate` inválidos não compilam em `OllamaCallOptions`. Em
  `overrides`, dão o mesmo erro do Python.
- `images` fora do `generate` é erro. O Python manda para as `options`, onde o
  daemon ignora. Numa conversa, a imagem vai em `ChatMessage::extra`.
- Os erros são `OllamaError` com `kind`, no lugar das subclasses. Status de erro
  também é `OllamaError`, com a mensagem do daemon.
- Resposta `null` é texto vazio; no Python é `"None"`.
- Menos vetores do que textos é erro; o Python devolve a lista curta.
- Não existem `load`, `unload`, `is_loaded` nem `aclose`: nada é carregado aqui, e
  largar o gerador fecha as conexões.

## Recapitulando

- `OllamaGenerator` atende a todos os traits de texto; `OllamaEmbedder`, ao
  `SupportsEmbed`.
- Fixe `num_ctx`, e use `truncate: Some(false)` quando cortar o prompt é pior que
  falhar.
- `OllamaCallOptions` leva `think`, `truncate` e `images` de uma chamada.
- `GenAiError::Ollama` diz o que falhou, sem mostrar o que o modelo escreveu.
