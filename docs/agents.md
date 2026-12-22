# Agentes: um modelo com ferramentas

Um agente recebe um objetivo, pergunta ao modelo o que fazer, roda as ferramentas
que ele escolher, devolve os resultados e repete até ter a resposta ou acabar o
orçamento. Tudo o que aconteceu fica num `AgentRun`. É o porte de
`tempest_fastapi_sdk.agents`, comparado com o Python v1.0.0 em
`tests/agents_contract.rs` e `tests/agents_storage_contract.rs`.

```toml
[dependencies]
tempest-rust-sdk = { version = "0.1.0", features = ["api", "sse", "sqlite"] }

[dev-dependencies]
tempest-rust-sdk = { version = "0.1.0", features = ["testing"] }
```

O laço, as ferramentas e a memória não pedem feature nenhuma: não dependem de
crate opcional. `DbFactStore` e `DbAgentRunSink` pedem `db` (`sqlite` ou
`postgres`), `RedisFactStore` pede `cache`, e o router pede `api` e `sse`.

## O primeiro agente

Os argumentos da ferramenta são um struct com `Schema`: o JSON Schema que o modelo
lê e a validação do que ele escreve saem do mesmo lugar.

```rust
use std::sync::Arc;

use serde_json::json;
use tempest_rust_sdk::Schema;
use tempest_rust_sdk::agents::{
    Agent, AgentContext, AgentOptions, AgentRun, AgentTool, AgentToolError, typed_tool,
};
use tempest_rust_sdk::testing::{ScriptedBackend, replies, replies_with_tool};

/// Consulta o preço de um produto.
#[derive(Schema)]
struct PriceQuery {
    #[schema(description = "O código do produto.", min_length = 2)]
    sku: String,
    #[schema(default = 1, ge = 1, le = 100)]
    quantity: i64,
}

fn price_tool() -> AgentTool {
    typed_tool(
        "price",
        "Consulta o preço de um produto.",
        |query: PriceQuery, _context| async move {
            if query.sku != "BIKE" {
                return Err(AgentToolError::new("produto desconhecido").into());
            }
            Ok(format!("{} centavos", 90_000 * query.quantity))
        },
    )
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let model: ScriptedBackend = ScriptedBackend::new(vec![
        replies_with_tool("price", json!({"sku": "BIKE", "quantity": 2})),
        replies("Duas bicicletas custam R$ 1.800,00."),
    ]);
    let agent: Agent = Agent::new(
        Arc::new(model),
        AgentOptions {
            tools: vec![price_tool()],
            ..AgentOptions::default()
        },
    );

    let run: AgentRun = agent
        .run("Quanto custam duas bicicletas?", AgentContext::for_owner("user-42"))
        .await;

    assert!(run.succeeded());
    assert_eq!(run.output, "Duas bicicletas custam R$ 1.800,00.");
    assert_eq!(run.tool_calls(), ["price"]);
    assert_eq!(run.steps[1].output, "180000 centavos");
}
```

O `ScriptedBackend` responde o que você escreveu: serve para testar as ferramentas
sem modelo. Em produção, passe qualquer `Arc<dyn ChatBackend>`.

O que o modelo lê quando algo dá errado:

| Situação | Texto |
| --- | --- |
| ferramenta que não existe | `unknown tool 'x'; available: price` |
| argumentos que não são JSON | `invalid call to 'price': arguments are not valid JSON: …` |
| argumentos que o struct recusa | `AgentToolError: invalid arguments for price: sku: Field required` |
| `AgentToolError` do handler | o texto que você escreveu |
| qualquer outro erro | só o nome do tipo: `tool failed: DbErr` |

O modelo costuma se corrigir sozinho a partir desses textos. O último caso esconde
a mensagem porque ela pode levar uma URL com chave. `expose_tool_errors` a mostra,
com as credenciais de formato conhecido mascaradas.

## Orçamento

`AgentBudget` limita passos (12), segundos (120) e, se você quiser, chamadas de
ferramenta. Um modelo ou uma ferramenta que trava é interrompido no prazo. O
`stop_reason` diz por que a execução acabou; só `Completed` significa que o modelo
deu o trabalho por terminado.

!!! note
    Não existe um passo de aprovação humana, no Python também não. Para pedir
    confirmação, faça a ferramenta devolver `ToolResult::into_final()`: a execução
    termina ali com a pergunta, e a resposta da pessoa abre outra.

## Resposta com formato

`run_structured` pede um struct em vez de texto. Quando não dá, `parse_error` diz o
motivo.

```rust
use std::sync::Arc;

use serde::Serialize;
use serde_json::json;
use tempest_rust_sdk::Schema;
use tempest_rust_sdk::agents::{Agent, AgentContext, AgentOptions, StructuredRun};
use tempest_rust_sdk::testing::{ScriptedBackend, replies_with_tool};

/// Uma nota fiscal.
#[derive(Debug, PartialEq, Schema, Serialize)]
struct Invoice {
    number: String,
    total_cents: i64,
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let model: ScriptedBackend = ScriptedBackend::new(vec![replies_with_tool(
        "final_answer",
        json!({"number": "NF-1", "total_cents": 1990}),
    )]);
    let agent: Agent = Agent::new(Arc::new(model), AgentOptions::default());

    let answer: StructuredRun<Invoice> = agent
        .run_structured("Leia a nota.", AgentContext::default())
        .await;

    assert_eq!(answer.data.unwrap().number, "NF-1");
    assert_eq!(answer.parse_error, None);
}
```

## Mais de uma tentativa, mais de um agente

- `run_until(&agent, objetivo, veredito, opções)` repete até o veredito aceitar;
  `refine(&autor, &revisor, …)` usa outro agente como revisor.
- `agent_tool(especialista, …)` transforma um agente em ferramenta de outro. O filho
  corre no relógio do pai, a profundidade tem limite (3) e o trace dele fica em
  `step.children`.
- `Skill` é uma capacidade carregada sob demanda. `discover_skills(dir)` lê os
  `*/SKILL.md` de um diretório.

## Buscar numa lista

O usuário escreve "camizeta basica" e o catálogo diz "Camiseta básica".
`name_search_tool` recebe um índice de nomes e devolve ao modelo o nome, o valor e o
motivo de cada achado.

```rust
use serde_json::{Map, json};
use tempest_rust_sdk::agents::{
    AgentContext, AgentTool, NameSearchToolOptions, name_search_tool,
};
use tempest_rust_sdk::text::FuzzyIndex;

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let products: FuzzyIndex<&str> =
        FuzzyIndex::new([("Camiseta básica", "SKU-1"), ("Tênis de corrida", "SKU-2")]);
    let tool: AgentTool = name_search_tool(
        products,
        NameSearchToolOptions {
            name: "search_products".to_owned(),
            description: "Busca um produto do catálogo pelo nome.".to_owned(),
            ..NameSearchToolOptions::default()
        },
    );

    let asked = Map::from_iter([("query".to_owned(), json!("camizeta basica"))]);
    let found = tool.invoke(asked, AgentContext::default()).await.unwrap();
    assert_eq!(found.text, "camiseta basica -> SKU-1 (score 0.93)");
}
```

O índice pode ser um `FuzzyIndex` (grafia), um `SemanticNameIndex` (significado) ou
um `HybridNameIndex` (os dois), estes do [RAG](rag.md). Com a feature `geo`,
`municipality_search_tool` acha a cidade brasileira citada numa frase, sem rede. As
duas aceitam até 2000 caracteres.

## Memória

O bloco de anotações (`scratchpad_tools`) vive uma execução. Os fatos
(`fact_tools`) ficam. A lembrança (`recall_prompt`) busca conversas
parecidas: passe um `PgChatMemory`, que só lê as mensagens do usuário informado.

```rust
use std::sync::Arc;

use tempest_rust_sdk::agents::{
    AgentOptions, FactStore, FactToolsOptions, InMemoryFactStore, fact_tools, facts_prompt,
    scratchpad_tools,
};

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let store: Arc<InMemoryFactStore> = Arc::new(InMemoryFactStore::default());
    store.put("plano", "pro", Some("user-42")).await.unwrap();

    let known: String = facts_prompt(store.as_ref(), Some("user-42"), "O que você já sabe")
        .await
        .unwrap();
    assert_eq!(known, "\n\nO que você já sabe:\n- plano: pro");

    let mut tools = scratchpad_tools("note");
    tools.extend(fact_tools(store, Some("user-42"), FactToolsOptions::default()));
    let options: AgentOptions = AgentOptions {
        tools,
        system_prompt: format!("Você ajuda clientes.{known}"),
        ..AgentOptions::default()
    };
    assert_eq!(options.tools.len(), 7);
}
```

!!! warning
    O segundo argumento é de quem são os fatos. Use o id de quem está autenticado:
    `None` é um espaço só, compartilhado por todas as execuções.

Troque o `InMemoryFactStore` por `DbFactStore` (tabela `#[model(..., agent_fact)]`)
ou por `RedisFactStore`, que lê e grava as mesmas chaves do Python.

## Guardar e servir

`#[model(..., agent_run)]` declara a tabela das execuções, e o `DbAgentRunSink`
grava uma linha por execução. Crie `fact_indexes` junto com a tabela de fatos.

```rust
use std::sync::Arc;

use axum::Router;
use axum::http::request::Parts;
use tempest_rust_sdk::AppError;
use tempest_rust_sdk::agents::{
    Agent, AgentOptions, AgentOwner, AgentRouterOptions, DbAgentRunSink, InMemoryAgentRunSink,
    make_agent_router,
};
use sea_orm::DatabaseConnection;
use tempest_rust_sdk::exceptions::UnauthorizedException;
use tempest_rust_sdk::testing::ScriptedBackend;

mod run {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "AgentRunModel", agent_run)]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "agent_runs")]
    pub struct Model {}

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

fn audit(db: DatabaseConnection) -> DbAgentRunSink<run::Entity> {
    DbAgentRunSink::new(db)
}

fn current_user(parts: &Parts) -> Result<String, AppError> {
    parts
        .headers
        .get("x-user")
        .and_then(|user| user.to_str().ok())
        .map(str::to_owned)
        .ok_or_else(|| UnauthorizedException::default().into())
}

fn router() -> Router {
    let store: Arc<InMemoryAgentRunSink> = Arc::new(InMemoryAgentRunSink::default());
    let agent: Agent = Agent::new(
        Arc::new(ScriptedBackend::new(Vec::new())),
        AgentOptions {
            run_sink: Some(store.clone()),
            ..AgentOptions::default()
        },
    );
    let owner: AgentOwner =
        Arc::new(|parts: &Parts| Box::pin(std::future::ready(current_user(parts))));
    make_agent_router(
        agent,
        AgentRouterOptions {
            run_store: Some(store),
            owner: Some(owner),
            ..AgentRouterOptions::default()
        },
    )
}
```

| Rota | Resposta |
| --- | --- |
| `POST /api/agent/run` | a execução inteira |
| `POST /api/agent/run/stream` | SSE: um `step` por passo e um `done` com o `run_id` |
| `GET /api/agent/runs?limit=20` | as execuções de quem chama |
| `GET /api/agent/runs/{run_id}/artifacts/{nome}` | um arquivo que a execução produziu |

!!! warning
    Sem `owner`, quem chega ao router vê as execuções de todos. Troque o `x-user`
    do exemplo pela sua autenticação e ponha um limite de requisições na frente:
    cada chamada custa dinheiro.

## Segurança

Quem escreve os argumentos é um modelo que lê o que usuários, documentos e páginas
dizem. Trate cada um como entrada de um estranho.

- **Arquivos.** Uma ferramenta só lê do disco com um `PathRoot`. Caminho absoluto
  de fora, `..`, link simbólico que sai do diretório, URL e arquivo que não é
  regular são recusados, todos com o mesmo texto.
- **Nomes.** O modelo não escolhe um nome de arquivo com `/`, `\` ou caractere de
  controle.
- **Tamanhos.** A saída de uma ferramenta é cortada em 100 mil caracteres, os
  arquivos de uma execução somam no máximo 64 MiB e uma busca traz até 50 itens.
- **Moderação.** Com um `moderator`, o objetivo e cada texto do modelo passam por
  ele antes de sair no stream ou no trace. Falhou ou demorou? Bloqueia. O
  `RuleModerator::new(&termos)?` é a lista de bloqueio; ela pode vir do banco, e uma
  acima de 16 MiB é um erro.
- **Arquivos por HTTP.** Vão com `nosniff`. Um tipo que pode rodar script, como HTML
  e SVG, vira download.
- **Fatos no prompt.** Cada um ocupa uma linha só, para um valor guardado não abrir
  uma seção nova no prompt.

Nenhuma ferramenta pronta roda comando, faz SQL ou abre uma URL escolhida pelo
modelo. Ao escrever uma que abre, use o `EgressGuard` do
[cliente HTTP](http-client.md).

## Diferenças do Python

- `@tool`, que lê a assinatura da função, virou `typed_tool` com um struct.
- `loop.py` se chama `repeat` por dentro, porque `loop` é palavra reservada. As
  funções têm os mesmos nomes.
- O stream termina com `AgentEvent::Finished`, que traz o `AgentRun`.
- A tabela de execuções ganhou `run_id` e `owner`. As duas aceitam `NULL`: o SDK
  Python continua gravando na mesma tabela.
