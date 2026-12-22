# Chat completo: pipeline e rotas

Um chat de produto faz mais do que chamar o modelo: filtra a mensagem, lembra o que
a pessoa já disse, busca na web, roda ferramentas, responde em pedaços e guarda a
conversa. O `AiChatPipeline` faz tudo isso em um objeto, sobre qualquer
[backend do `genai`](genai.md). Duas funções o levam para o HTTP:
`make_ai_chat_router`, para o chat inteiro, e `make_genai_router`, para o modelo puro.

É o porte de `genai.pipeline` e da parte de texto de `genai.router`, comparado
com o Python v1.0.0 em `tests/genai_pipeline_contract.rs`.

```toml
[dependencies]
tempest-rust-sdk = { version = "0.1.0", features = ["genai-hosted", "http", "postgres", "sse"] }
```

O pipeline não pede feature. As rotas pedem `api` (ligada por padrão) e `sse`; a busca
na web, `http`; a memória pronta (`PgChatMemory`), `db`. Os exemplos usam os
[fakes](testing-fakes.md) da feature `testing`.

## Primeira resposta

Dê um backend e ligue só o que quiser. O que fica de fora não acontece:

```rust
use std::sync::Arc;

use tempest_rust_sdk::genai::{
    AiChatPipeline, AiChatPipelineOptions, AiChatRequest, RuleModerator, TextBackend,
};
use tempest_rust_sdk::testing::fakes::FakeTextBackend;

# tokio::runtime::Runtime::new().unwrap().block_on(async {
let fake = FakeTextBackend::default();
fake.queue(["Olá! Como posso ajudar?"]);
let generator: Arc<dyn TextBackend> = Arc::new(fake);

let pipeline = AiChatPipeline::new(
    generator,
    AiChatPipelineOptions {
        base_system_prompt: "Responda em uma frase.".to_owned(),
        moderator: Some(Arc::new(RuleModerator::new(&["senha"]).unwrap())),
        blocked_message: "Não posso ajudar com isso.".to_owned(),
        ..AiChatPipelineOptions::default()
    },
);

let answer = pipeline.respond(AiChatRequest::new("chat-1", "Oi")).await.unwrap();
assert_eq!(answer.reply, "Olá! Como posso ajudar?");

let answer = pipeline.respond(AiChatRequest::new("chat-1", "Qual é a senha do cofre?")).await.unwrap();
assert_eq!(answer.reply, "Não posso ajudar com isso.");
# });
```

A ordem é fixa:

1. A mensagem **e o histórico** passam pelo moderador, antes de qualquer outra coisa os ler.
2. A memória e a web entram no turno de `system`, depois da sua instrução.
3. O modelo responde, chamando ferramentas no caminho.
4. A resposta passa pelo moderador.
5. O turno vai para a memória.

Turno bloqueado, turno que falhou e stream abandonado não são lembrados. Se o
moderador cair, o turno falha: nada sai sem filtro.

!!! info "Quem guarda as mensagens é você"
    O pipeline não tem tabela de conversas. Mande os turnos anteriores em
    `history`, e grave a resposta onde preferir.

## Ferramentas

`Tool` é um nome, uma descrição, o JSON Schema dos argumentos e a função que roda:

```rust
use serde_json::{Map, Value, json};
use tempest_rust_sdk::genai::{AiChatPipelineOptions, Tool};

let clock = Tool::new(
    "clock",
    "A hora de agora.",
    json!({"type": "object", "properties": {}}),
    |_arguments: Map<String, Value>| async move { Ok("10:00".to_owned()) },
);
let options = AiChatPipelineOptions {
    tools: vec![clock],
    max_tool_iterations: 3,
    ..AiChatPipelineOptions::default()
};
assert_eq!(options.tools[0].name, "clock");
```

O resultado volta para o modelo, que pode responder ou chamar outra, até
`max_tool_iterations` vezes. Nome desconhecido ou argumento inválido também voltam
como texto, para o modelo se corrigir. Já uma ferramenta que devolve `Err` encerra o
turno com `AiChatToolError`: o log mostra o tipo da falha, e nunca a mensagem, que
pode ter um segredo. Se o modelo deve ler o erro, devolva `Ok` com um texto.

Modelo pequeno às vezes escreve a chamada como JSON no meio da resposta. Ela é
executada do mesmo jeito; `parse_text_tool_calls: false` desliga isso.

Precisa de orçamento, passos registrados ou permissão por ferramenta? Use um
[agente](agents.md).

## Memória e web

A memória é de cada pessoa. A web só é consultada quando o turno pede:

```rust
use std::sync::Arc;

use tempest_rust_sdk::genai::rag::{PgChatMemory, WebSearch};
use tempest_rust_sdk::genai::{AiChatPipeline, AiChatPipelineOptions, AiChatRequest, TextBackend};

fn assistant(
    generator: Arc<dyn TextBackend>,
    memory: PgChatMemory,
    web_search: WebSearch,
) -> AiChatPipeline {
    AiChatPipeline::new(
        generator,
        AiChatPipelineOptions {
            memory: Some(Arc::new(memory)),
            web_search: Some(web_search),
            ..AiChatPipelineOptions::default()
        },
    )
}

fn turn(user_id: String) -> AiChatRequest {
    AiChatRequest {
        user_id: Some(user_id),
        use_web_search: true,
        ..AiChatRequest::new("chat-1", "Vai chover amanhã?")
    }
}
```

A busca na memória usa só o que é de `user_id`, e deixa de fora o chat aberto, que já
está no `history`. Sem `user_id`, a memória não é lida nem escrita.

!!! danger "O `user_id` vem da sessão"
    Nunca do corpo do pedido: quem escolhe o id lê a memória dos outros. O
    `make_ai_chat_router` já faz isso por você, e o corpo dele nem tem esse campo.

Outra memória? Implemente `SupportsChatMemory`, com `search` e `index`. Se `index`
falhar, a falha vai para o log e a pessoa recebe a resposta.

## Resposta em pedaços

`stream` recebe o mesmo pedido:

```rust
use tempest_rust_sdk::genai::{AiChatPipeline, AiChatRequest, GenAiError};

async fn print(pipeline: &AiChatPipeline, question: &str) -> Result<(), GenAiError> {
    let mut pieces = pipeline.stream(AiChatRequest::new("chat-1", question));
    while let Some(piece) = pieces.next().await {
        print!("{}", piece?);
    }
    Ok(())
}
```

Nada começa antes do primeiro `next()`. Descartar o stream derruba a chamada ao modelo.

Com um moderador, escolha em `stream_moderation`:

| Valor | O que acontece | Preço |
| --- | --- | --- |
| `Incremental` (padrão) | cada pedaço espera o texto até ele ser filtrado | o que veio antes do trecho proibido já saiu |
| `Buffered` | a resposta é filtrada inteira e sai de uma vez | a pessoa espera até o fim |

## Rotas do chat

`current_user_id` diz quem está falando:

```rust
use std::sync::Arc;

use axum::Router;
use axum::http::request::Parts;
use tempest_rust_sdk::AppError;
use tempest_rust_sdk::exceptions::UnauthorizedException;
use tempest_rust_sdk::genai::{
    AiChatCaller, AiChatPipeline, AiChatRouterOptions, GenAiError, make_ai_chat_router,
};

fn current_user(parts: &Parts) -> Result<Option<String>, AppError> {
    let user = parts.extensions.get::<String>().cloned();
    user.map(Some).ok_or_else(|| UnauthorizedException::default().into())
}

fn routes(pipeline: AiChatPipeline) -> Result<Router, GenAiError> {
    let caller: AiChatCaller =
        Arc::new(|parts: &Parts| Box::pin(std::future::ready(current_user(parts))));
    make_ai_chat_router(
        pipeline,
        AiChatRouterOptions {
            current_user_id: Some(caller),
            ..AiChatRouterOptions::default()
        },
    )
}
```

| Rota | Resposta |
| --- | --- |
| `POST /api/ai-chat/chat` | `reply`, `sources`, `memory_hits`, `tool_calls_made` e `audio_base64` |
| `POST /api/ai-chat/chat/stream` | SSE: um evento por pedaço e um `done` no fim |

- Quem não é reconhecido recebe a sua resposta de erro **antes de o corpo ser lido**.
- `Ok(None)` é um visitante: conversa, mas não tem memória.
- Pipeline com memória e sem `current_user_id` é recusado na montagem.
- O `history` do corpo aceita só `user` e `assistant`: a instrução é sua.
- O corpo vai até 2 MB, o padrão do axum. Para imagens maiores, ponha um
  `DefaultBodyLimit` na rota.

!!! warning "Sem `done`, a resposta está incompleta"
    O status 200 já foi quando o modelo falha no meio. A falha vai para o log e a
    conexão é cortada. No cliente, trate um stream sem `done` como erro.

Cada turno custa dinheiro: ponha um [limite de requisições](rate-limit.md) na frente.

## Rotas do modelo

`make_genai_router` expõe os backends crus. Cada um traz as suas rotas:

```rust
use std::num::NonZeroUsize;
use std::sync::Arc;

use axum::Router;
use tempest_rust_sdk::genai::{
    GenAiError, GenAiRequestLimits, GenAiRouterOptions, SupportsEmbed, TextBackend,
    make_genai_router,
};

fn routes(
    generator: Arc<dyn TextBackend>,
    embedder: Arc<dyn SupportsEmbed>,
) -> Result<Router, GenAiError> {
    make_genai_router(GenAiRouterOptions {
        text_generator: Some(generator),
        embedder: Some(embedder),
        limits: GenAiRequestLimits {
            max_new_tokens: NonZeroUsize::new(1024).expect("above zero"),
            ..GenAiRequestLimits::default()
        },
        ..GenAiRouterOptions::default()
    })
}
```

| Backend | Rotas em `/api/genai` |
| --- | --- |
| `text_generator` | `POST /generate`, `POST /generate/stream` (SSE), `POST /chat` |
| `embedder` | `POST /embed` |
| `retriever` | `POST /rag` |
| `text_to_speech` | `POST /tts` ([Fala](genai-speech.md)) |
| `speech_to_text` (feature `storage`) | `POST /transcribe` ([Fala](genai-speech.md)) |

`GenAiRequestLimits` barra o pedido antes de o modelo rodar, com `422` e o campo em
`details`: 32000 caracteres, 100 mensagens, 4096 tokens de resposta, 256 textos,
`top_k` 50 e 5000 caracteres de fala. O áudio do `/transcribe` vai até 25 MiB, com `413`.

!!! danger "Este router não conhece usuários"
    Qualquer um que o alcance gasta a sua conta, e no `/chat` escreve até o turno de
    `system`. Monte-o atrás de uma camada que autentica.

## O que muda em relação ao Python

- O turno de ferramenta leva o `tool_call_id` da chamada. O Python v1.0.0 não manda, e
  a API da OpenAI recusa a conversa.
- A web é consultada uma vez por turno, e não duas: o contexto e o `sources` saem da
  mesma busca.
- Quando o cliente cai no meio do `/chat`, o turno é cancelado. O Python termina e
  grava na memória.
- Ferramenta que falha é sempre `500`. No Python, uma `AppException` dela vira a
  resposta.
- Ficam de fora as rotas de imagem e áudio gerado, e o inventário de modelos locais. O `speak` do chat existe, com o seu `SpeechSynthesizer`
  ([Fala](genai-speech.md) traz dois).

## Recapitulando

- `AiChatPipeline` faz um turno inteiro: filtro, memória, web, ferramentas, resposta.
- `respond` devolve tudo; `stream` devolve pedaços, e descartar cancela.
- O dono da memória vem de `current_user_id`, resolvido antes do corpo.
- `make_genai_router` expõe o modelo cru, com limites e sem autenticação.
