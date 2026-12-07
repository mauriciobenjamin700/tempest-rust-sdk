# WebSockets

A feature `websocket` (o nome do extra `[websocket]` do Python) traz o
`tempest_fastapi_sdk.websockets` sobre o `ws` do axum, com o mesmo protocolo
no fio: os mesmos frames JSON e os mesmos códigos de fechamento.

- `heartbeat`: ping periódico e fechamento do par que sumiu.
- `WebSocketHub`: o registro das conexões vivas, com entrega por usuário,
  por tópico e para todos.
- `make_websocket_router`: um endpoint com bearer no handshake, heartbeat,
  frame `hello` e registro no hub antes do seu handler.
- `make_jwt_bearer_resolver` (com `auth`): o token checado como os guards
  HTTP checam.

```toml
[dependencies]
tempest-rust-sdk = { version = "0.1", features = ["websocket", "auth"] }
```

## O envelope

Todo frame que o SDK manda tem a mesma forma, então o cliente despacha pelo
`type`:

```rust
use serde_json::{Map, json};
use tempest_rust_sdk::websockets::WsEnvelope;

let mut data = Map::new();
data.insert("pedido".to_owned(), json!(42));
let frame = WsEnvelope::with_data("pedido.pago", data);
assert_eq!(frame.to_json(), r#"{"type":"pedido.pago","data":{"pedido":42},"request_id":null}"#);
```

`ping` e `pong` são do heartbeat; o resto é da aplicação.

## O endpoint

```rust
use std::sync::Arc;
use axum::Router;
use axum::extract::ws::Message;
use tempest_rust_sdk::auth::{JwtOptions, JwtUtils};
use tempest_rust_sdk::websockets::{
    JwtBearerResolverOptions, LiveSocket, WebSocketConnection, WebSocketHub, WebSocketHubOptions,
    WebSocketRouterOptions, WsEnvelope, make_jwt_bearer_resolver, make_websocket_router,
};

async fn chat(mut socket: LiveSocket, conexao: WebSocketConnection, hub: WebSocketHub) {
    hub.subscribe(conexao.connection_id, "sala-geral");
    while let Some(mensagem) = socket.recv().await {
        if let Message::Text(texto) = mensagem {
            let mut data = serde_json::Map::new();
            data.insert("texto".to_owned(), texto.as_str().into());
            hub.broadcast(&WsEnvelope::with_data("chat.mensagem", data), Some("sala-geral")).await;
        }
    }
}

let tokens = Arc::new(JwtUtils::new("um-segredo-com-pelo-menos-32-bytes!!", JwtOptions::default()));
let ws: Router = make_websocket_router(
    chat,
    WebSocketHub::new(WebSocketHubOptions::default()),
    make_jwt_bearer_resolver(tokens, JwtBearerResolverOptions::default()),
    WebSocketRouterOptions::default(),
);
```

O que acontece antes do seu handler, nesta ordem:

1. **Bearer no handshake.** O token vem de
   `Sec-WebSocket-Protocol: bearer, <jwt>` (preferido: query string vai para
   log de proxy) ou de `?token=<jwt>` (o único jeito do `new WebSocket()` do
   navegador mandar credencial). Sem token, ou com o resolver devolvendo
   `None`, o handshake é **aceito e depois fechado** com `4401`: fechar antes
   de aceitar vira um `403` HTTP, e o navegador só mostraria `1006`.
2. **Subprotocolo.** Cliente que ofereceu `bearer` em primeiro recebe
   `bearer` de volta (nunca o token), senão o navegador dá o handshake por
   falho.
3. **Heartbeat.** Ping a cada `heartbeat_seconds` (30); fechamento `4408`
   depois de `heartbeat_timeout_seconds` (60) sem frame nenhum do cliente;
   fechamento `1009` para frame maior que `max_message_bytes` (64 KiB).
4. **Hello.** O primeiro frame é
   `{"type":"hello","data":{"heartbeat_seconds":30},"request_id":null}`: o
   cliente calibra o próprio watchdog pelo valor do servidor, em vez de um
   número fixo no código.
5. **Hub.** A conexão entra no hub e sai sozinha quando o handler termina;
   aí o router fecha o socket com `1000`.

O handler recebe um `LiveSocket` no lugar do socket cru: `recv` devolve
`None` quando o cliente saiu (o Python levanta `WebSocketDisconnect`),
`send`/`send_json` escrevem, `close(código, motivo)` fecha.

### Qualquer frame prova vida

O heartbeat conta **todo** frame de texto ou binário que chega, não só o
`pong`. Um cliente no meio de uma troca está presente; exigir a resposta
exata derrubaria quem ainda não chegou nela. O `{"type": "pong"}` também
conta e é engolido, sem chegar ao handler.

!!! info "Quando fecha"
    O silêncio é medido no instante agendado da batida e precisa
    **passar** do limite. Com 30 / 60, um cliente mudo recebe pings em 30 e
    60 segundos e é fechado na batida de 90.

### Heartbeat sem o router

`heartbeat` funciona sozinho em qualquer socket já aceito, para um endpoint
que não quer o bearer nem o hub (uma sala anônima, por exemplo):

```rust
use axum::extract::ws::{WebSocket, WebSocketUpgrade};
use axum::response::Response;
use serde_json::json;
use tempest_rust_sdk::websockets::{HeartbeatOptions, heartbeat};

async fn sinalizacao(upgrade: WebSocketUpgrade) -> Response {
    upgrade.on_upgrade(|socket: WebSocket| async move {
        let mut vivo = heartbeat(socket, HeartbeatOptions {
            max_message_bytes: Some(16 * 1024),
            ping_message: json!({"type": "ping"}).as_object().cloned(),
            ..HeartbeatOptions::default()
        });
        let intervalo = vivo.liveness().interval_seconds;
        let _ = vivo.send_json(&json!({"type": "hello", "heartbeat_seconds": intervalo})).await;
        while let Some(_frame) = vivo.recv().await {}
    })
}
```

`liveness().touch()` marca o par como vivo por uma prova que o socket não
vê (uma mensagem que chegou por outro canal).

## O hub

| Método | Entrega |
| --- | --- |
| `send_to(usuario, &envelope)` | todos os sockets do usuário |
| `send_many(&mapa)` | um envelope diferente por usuário |
| `broadcast(&envelope, Some(topico))` | os inscritos no tópico |
| `broadcast(&envelope, None)` | todas as conexões |

Cada um devolve quantos sockets receberam; conexão morta sai do hub e não
conta. `subscribe`/`unsubscribe` mexem nos tópicos de uma conexão;
`online_users`, `connection_count` e `topic_count` leem o estado.

`max_per_user` (5) limita conexões simultâneas por usuário: a sexta fecha a
mais velha com `4429`.

O hub é de um processo. Com várias réplicas, rode uma só ou use sticky
session até a ponte por barramento existir.

## Configuração pelo ambiente

Com a feature `settings`, as três opções saem do `WebSocketSettings`
(`WS_HEARTBEAT_SECONDS`, `WS_HEARTBEAT_TIMEOUT_SECONDS`,
`WS_MAX_CONNECTIONS_PER_USER`, `WS_MAX_MESSAGE_BYTES`), como o Python lê o
`settings=`:

```rust
use tempest_rust_sdk::settings::WebSocketSettings;
use tempest_rust_sdk::websockets::{HeartbeatOptions, WebSocketHubOptions, WebSocketRouterOptions};

let settings = WebSocketSettings {
    ws_heartbeat_seconds: 20,
    ws_heartbeat_timeout_seconds: 45,
    ws_max_connections_per_user: 3,
    ws_max_message_bytes: 16_384,
};
let router = WebSocketRouterOptions::from(&settings);
let hub = WebSocketHubOptions::from(&settings);
let batida = HeartbeatOptions::from(&settings);
assert_eq!((router.heartbeat_seconds, router.max_message_bytes), (20, 16_384));
assert_eq!(hub.max_per_user, 3);
assert_eq!(batida.timeout_seconds, 45);
```

## O resolver JWT

`make_jwt_bearer_resolver` recusa token que não decodifica, cujo tipo não
está em `accepted` (só o access token, por padrão) ou cujo `sub` não é UUID.
`strict` vem ligado: token sem marca de tipo também é recusado. É isso que
impede o refresh token e o token de MFA pendente, assinados com o mesmo
segredo, de abrirem sessão.

## Diferente do Python

| Onde | Python | Rust |
| --- | --- | --- |
| socket do handler | O `WebSocket` do Starlette, com o `receive` embrulhado pelo heartbeat. | `LiveSocket`: uma task é dona do socket e o heartbeat roda enquanto o handler está ocupado. `recv` devolve `None` onde o Python levanta `WebSocketDisconnect`. |
| prazo do heartbeat | `time.monotonic()` na hora em que o `sleep` acorda: o atraso do timer pode fechar uma batida antes (com 30 / 60, o cliente mudo cai em 60 s em vez de 90 s). | Medido no instante agendado da batida: o fechamento não depende do atraso do timer. A fixture do Python usa relógio controlado e dá o mesmo resultado. |
| `settings: WebSocketSettings` | Lido pelo router, pelo hub e pelo `heartbeat`. | `WebSocketRouterOptions`, `WebSocketHubOptions` e `HeartbeatOptions`, cada um com `From<&WebSocketSettings>` (feature `settings`). |
| `tags` | Tags do OpenAPI. | Rota WebSocket não entra no OpenAPI. |
| `WebSocketConnection.topics` | Atributo do handle. | `hub.topics_of(connection_id)`. |
| `subscribe` / `unsubscribe` / `unregister` | `async`. | Síncronos: só mexem no registro. |
| `send_many` | Usuários em paralelo (`asyncio.gather`). | Em ordem; cada envio só enfileira o frame. Mesma contagem. |
| frames de protocolo `ping`/`pong` | O servidor ASGI nunca os mostra. | Também não chegam ao handler nem contam como prova de vida. |

## Recapitulando

- `make_websocket_router` entrega ao handler só sockets autenticados, com
  heartbeat, `hello` e registro no hub.
- O fechamento diz o motivo: `4401` sem credencial, `4408` silêncio, `4429`
  excesso de conexões, `1009` frame grande, `1000` fim normal.
- `heartbeat` e `WebSocketHub` servem sozinhos, fora do router.
- `make_jwt_bearer_resolver` aceita só access token com `sub` UUID.
