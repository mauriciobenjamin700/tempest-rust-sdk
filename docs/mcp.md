# MCP: ferramentas para outros agentes, e de outros agentes

O Model Context Protocol é como um cliente de IA (Claude, um editor, outro serviço)
descobre e chama ferramentas. Este módulo faz os dois lados:

- **Servidor.** `mount_mcp` serve suas ferramentas numa rota do seu app axum.
- **Cliente.** `McpToolset` conecta num servidor MCP e entrega as ferramentas dele a
  um `Agent`.

É o porte de `tempest_fastapi_sdk.mcp`, comparado com o Python v1.0.0 em
`tests/mcp_contract.rs` e `tests/mcp_client_contract.rs`.

```toml
[dependencies]
tempest-rust-sdk = { version = "0.1.0", features = ["mcp"] }
```

## O primeiro servidor

A ferramenta é a mesma que você daria a um [agente](agents.md). `McpAccess` diz quem
entra, e é obrigatório: não existe endpoint aberto por esquecimento.

```rust
use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::Request;
use axum::http::request::Parts;
use serde_json::{Value, json};
use tempest_rust_sdk::Schema;
use tempest_rust_sdk::agents::{AgentTool, typed_tool};
use tempest_rust_sdk::exceptions::{AppError, UnauthorizedException};
use tempest_rust_sdk::mcp::{
    AddAgentToolsOptions, McpAccess, McpServer, MountMcpOptions, add_agent_tools,
    mcp_principal, mount_mcp,
};
use tower::ServiceExt;

/// Quem chama.
struct User {
    id: String,
}

/// Consulta os pedidos de quem chama.
#[derive(Schema)]
struct OrdersQuery {
    #[schema(description = "Só os pedidos deste status.")]
    status: String,
}

fn orders_tool() -> AgentTool {
    typed_tool(
        "list_orders",
        "Lista os pedidos de quem chama.",
        |query: OrdersQuery, _context| async move {
            let user = mcp_principal::<User>()?;
            Ok(format!("pedidos {} de {}", query.status, user.id))
        },
    )
}

/// Troque pela verificação do seu token.
async fn user_of(token: Option<String>) -> Result<Option<User>, AppError> {
    match token.as_deref() {
        Some("Bearer token-da-ana") => Ok(Some(User { id: "ana".to_owned() })),
        _ => Err(UnauthorizedException::default().into()),
    }
}

fn app() -> Router {
    let mut server: McpServer =
        McpServer::new("pedidos", "1.0.0").with_instructions("Pergunte sobre pedidos.");
    add_agent_tools(&mut server, [orders_tool()], AddAgentToolsOptions::default());
    let access: McpAccess = McpAccess::principal(|parts: &Parts| {
        let token: Option<String> = parts
            .headers
            .get("authorization")
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned);
        user_of(token)
    });
    mount_mcp(Router::new(), server, access, MountMcpOptions::default())
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let message: Value = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "tools/call",
        "params": {"name": "list_orders", "arguments": {"status": "abertos"}},
    });
    let request: Request<Body> = Request::post("/mcp")
        .header("host", "localhost:8000")
        .header("authorization", "Bearer token-da-ana")
        .header("accept", "application/json, text/event-stream")
        .header("content-type", "application/json")
        .body(Body::from(message.to_string()))
        .expect("um request válido");
    let response = app().oneshot(request).await.expect("infalível");
    let body = to_bytes(response.into_body(), 10_000).await.expect("um corpo");
    assert!(String::from_utf8_lossy(&body).contains("pedidos abertos de ana"));
}
```

O resolvedor roda em todo request. `Err` sai como no resto da API (`401`, `403`), e
`Ok(None)` também é `401`. `mcp_principal` devolve o que ele resolveu, então a
ferramenta filtra pelo dono sem confiar num argumento que o modelo escreveu.

| Acesso | Quem entra |
| --- | --- |
| `McpAccess::principal(f)` | quem `f` reconhece |
| `McpAccess::optional_principal(f)` | todos; `mcp_principal` falha para o anônimo |
| `McpAccess::guard(g)` | quem passa por `g`, sem dizer quem é |
| `McpAccess::open()` | qualquer um |

`and_guard` soma uma verificação, como um limite de requisições. Ela roda antes do
resolvedor.

!!! warning "Publicou num domínio? Diga qual"
    Por padrão o endpoint só aceita `Host` local e recusa todo `Origin`, para uma
    página aberta no navegador não alcançar um servidor na sua rede. Em produção,
    preencha `allowed_hosts` com `AllowedHosts::Only(vec!["api.exemplo.com".into()])`.
    Um cliente que roda no navegador entra em `allowed_origins`, com a porta:
    `https://app.exemplo.com:443`.

## Rotas que já existem

`add_axum_routes` lê o documento OpenAPI 3.1 do app e transforma em ferramentas as
rotas que você escolher, por `operation_id` ou por tag. Não existe "todas".

```rust
use axum::extract::Path;
use axum::routing::get;
use axum::{Json, Router};
use serde_json::{Value, json};
use tempest_rust_sdk::mcp::{
    AddAxumRoutesOptions, McpAccess, McpRoutesError, McpServer, MountMcpOptions,
    add_axum_routes, mount_mcp,
};

async fn get_order(Path(id): Path<i64>) -> Json<Value> {
    Json(json!({"id": id}))
}

fn main() -> Result<(), McpRoutesError> {
    let api: Router = Router::new().route("/orders/{id}", get(get_order));
    let document: Value = json!({
        "openapi": "3.1.0",
        "paths": {"/orders/{id}": {"get": {
            "operationId": "get_order",
            "summary": "Busca um pedido.",
            "parameters": [
                {"name": "id", "in": "path", "required": true, "schema": {"type": "integer"}},
            ],
            "responses": {"200": {"description": "O pedido."}},
        }}},
    });

    let mut server: McpServer = McpServer::new("pedidos", "1.0.0");
    let operations: Vec<String> = add_axum_routes(
        &mut server,
        &api,
        &document,
        &AddAxumRoutesOptions {
            operations: vec!["get_order".to_owned()],
            ..AddAxumRoutesOptions::default()
        },
    )?;
    assert_eq!(operations, ["get_order"]);

    let app: Router = mount_mcp(api, server, McpAccess::open(), MountMcpOptions::default());
    let _ = app;
    Ok(())
}
```

Com o [`utoipa`](openapi.md), o documento é
`serde_json::to_value(ApiDoc::openapi())?`.

A chamada roda dentro do processo, no mesmo `Router`, com middlewares e autenticação.
Vão junto o `Authorization` e o `Cookie` **de quem chamou**: o modelo não os vê nem
consegue escrevê-los. Outro header de credencial entra em `forward_headers`.
`McpAccess::open()` serve quando cada rota escolhida confere o token sozinha.

!!! note "O router vai pronto"
    A ferramenta chama o `Router` como ele estava em `add_axum_routes`. Um `.layer()`
    aplicado depois não vale para ela.

Só corpo JSON: uma rota de formulário ou upload é um erro ao registrar. A resposta
vai até 16 MiB, e a rota tem 30 segundos (`timeout`).

## Usar o servidor dos outros

```rust
use std::sync::Arc;

use tempest_rust_sdk::agents::{
    Agent, AgentContext, AgentOptions, AgentRun, AgentTool,
};
use tempest_rust_sdk::genai::ChatBackend;
use tempest_rust_sdk::mcp::{McpHttpOptions, McpToolset, McpToolsetError};

async fn ask(model: Arc<dyn ChatBackend>, token: String) -> Result<AgentRun, McpToolsetError> {
    let orders: McpToolset = McpToolset::http(
        "https://api.exemplo.com/mcp",
        "pedidos",
        McpHttpOptions {
            token: Some(token),
            prefix: "pedidos_".to_owned(),
            ..McpHttpOptions::default()
        },
    )?;
    orders.connect().await?;
    let tools: Vec<AgentTool> = orders.tools().await?;
    let agent: Agent = Agent::new(
        model,
        AgentOptions {
            tools,
            ..AgentOptions::default()
        },
    );
    let run: AgentRun = agent.run("O que está atrasado?", AgentContext::default()).await;
    orders.disconnect().await;
    Ok(run)
}
```

Um servidor local sobe como subprocesso:
`McpToolset::stdio("uvx", ["mcp-server-time"], "time", McpStdioOptions::default())`.
Ele não herda o ambiente do seu serviço, só o básico (`PATH`, `HOME`). A chave que ele
precisa vai em `env`.

- `include` limita quais ferramentas entram; `prefix` separa o `search` de um servidor
  do `search` de outro.
- Imagem, áudio e arquivo viram artefatos da execução, com nome simples de arquivo.
- Uma chamada tem 30 segundos (`timeout`) ou o que sobrar do orçamento do agente.
- Servidor fora do ar, lento ou que recusa vira um texto que o modelo lê.

!!! danger "O servidor é um estranho"
    A descrição das ferramentas e as respostas entram no prompt. Um servidor hostil
    pode tentar convencer o modelo a usar as suas outras ferramentas. Conecte só no que
    você confia, e use `include`.

## O que sai em caso de erro

- `AgentToolError` chega ao cliente com o texto que você escreveu. Qualquer outro erro
  vira `tool failed: <Tipo>`, e um `panic`, `tool failed: panic`.
- A rota que responde erro vira `Error calling tool 'nome'`, sem o corpo. O status vai
  para o log.
- O token, os headers e a URL nunca aparecem em erro, em log ou no `Debug`.
- O corpo de uma mensagem vai até 4 MiB (`max_body_bytes`), e uma ferramenta roda até
  120 segundos (`AddAgentToolsOptions::timeout`).

!!! note
    O crate `rmcp`, que fala o protocolo, registra as mensagens inteiras no nível
    `TRACE`. Não ligue esse nível para ele em produção.

## Diferenças do Python

- `add_fastapi_routes` virou `add_axum_routes`, que recebe o `Router` e o documento.
- `principal=`, `dependencies=` e `allow_unauthenticated=` viraram o `McpAccess`.
- `Host` e `Origin` são conferidos; no Python qualquer um passa.
- O `timeout` das rotas vale. No Python v1.0.0 ele não tem efeito.
- O servidor só tem ferramentas: sem *resources*, *prompts* nem sessão.

## Recapitulando

- `McpServer` guarda as ferramentas, `McpAccess` diz quem entra, `mount_mcp` serve.
- `mcp_principal::<T>()` é quem está chamando.
- `add_axum_routes` expõe rotas escolhidas, com a credencial de quem chamou.
- `McpToolset` traz as ferramentas de outro servidor para o seu agente.
