# Salas de jogo online

Um servidor de *relay* para jogos multijogador: agrupa jogadores em salas
com um código curto, diz quem é o host, repassa as mensagens (JSON ou bytes
opacos do jogo) carimbadas com o remetente que o servidor conhece e guarda o
lugar de quem caiu por uma janela de reconexão. Ele nunca simula o jogo: a
autoridade fica com os clientes. É o porte do `tempest_fastapi_sdk.rooms`;
cada frame que o servidor TCP manda é comparado byte a byte com o Python.

```toml
[dependencies]
tempest-rust-sdk = { version = "0.0.0", features = ["rooms"] }
```

## A política e o registry

`RoomPolicy` tem as regras de todas as salas: lugares por sala, versão do
protocolo, janela de reconexão, limite de mensagens por segundo, quantas
salas cabem no processo, tamanho do código. `RoomRegistry::new` recusa a
política fora dos limites com a mensagem do Python:

```rust
use tempest_rust_sdk::rooms::{RoomPolicy, RoomRegistry, RoomRegistryOptions};

let registry = RoomRegistry::new(
    RoomPolicy {
        max_players: 2,
        protocol_version: Some("1.0".to_owned()),
        ..RoomPolicy::default()
    },
    RoomRegistryOptions::default(),
)
.unwrap();
assert_eq!(registry.room_count(), 0);

let error = RoomPolicy { code_length: 3, ..RoomPolicy::default() }.check().unwrap_err();
assert_eq!(error.to_string(), "code_length must be between 4 and 12");
```

O registry vive neste processo: todo jogador de uma sala precisa chegar na
mesma réplica (uma réplica só, ou *sticky session* pelo código da sala). Os
clones de um `RoomRegistry` compartilham as salas.

## O servidor TCP

`serve_game_rooms_tcp` serve o protocolo em TCP cru, para o cliente que não
fala WebSocket. Cada mensagem vai num frame
`[u32 tamanho, big-endian][u8 tipo][payload]`: tipo `FRAME_JSON` (`0`)
carrega uma mensagem de controle JSON; `FRAME_BINARY` (`1`), um frame de
relay `[u8 slot][payload]`.

```rust
use tempest_rust_sdk::rooms::{
    FRAME_JSON, RoomPolicy, RoomRegistry, RoomRegistryOptions, TcpRoomServerOptions,
    encode_frame, read_frame, serve_game_rooms_tcp,
};
use tokio::io::AsyncWriteExt;
use tokio::net::TcpStream;

# tokio::runtime::Builder::new_multi_thread().enable_all().build().unwrap().block_on(async {
let registry = RoomRegistry::new(RoomPolicy::default(), RoomRegistryOptions::default()).unwrap();
let server = serve_game_rooms_tcp(
    registry.clone(),
    TcpRoomServerOptions { port: 0, ..TcpRoomServerOptions::default() },
)
.await
.unwrap();

let mut stream = TcpStream::connect(server.local_addr()).await.unwrap();
let (kind, hello) = read_frame(&mut stream, 65_536).await.unwrap();
assert_eq!(kind, FRAME_JSON);
assert!(String::from_utf8(hello).unwrap().starts_with(r#"{"type":"hello""#));

stream
    .write_all(&encode_frame(FRAME_JSON, br#"{"type": "create", "name": "Ana"}"#))
    .await
    .unwrap();
let (_, welcome) = read_frame(&mut stream, 65_536).await.unwrap();
let welcome: serde_json::Value = serde_json::from_slice(&welcome).unwrap();
assert_eq!(welcome["type"], "welcome");
assert_eq!(welcome["room"]["players"][0]["name"], "Ana");
assert_eq!(registry.room_count(), 1);
server.close();
# });
```

O servidor manda `{"type": "ping"}` a cada `heartbeat_seconds`; qualquer
frame do cliente prova que ele está vivo (um `{"type": "pong"}` é engolido),
e o cliente calado por `heartbeat_timeout_seconds` é fechado. Os sockets vão
com `TCP_NODELAY`. Não há TLS: ponha atrás de um proxy TCP que termine TLS,
ou use numa rede confiável.

## O protocolo

Do cliente para o servidor: `create {name?, version?, token?}`,
`join {code, name?, version?, token?}`, `resume {code, player_id,
resume_token}`, `send {data, to?}`, `start`, `end`, `leave`, `echo {t?}`;
frames binários `[u8 slot de destino | 0xFF para todos os outros][payload]`.

Do servidor para o cliente: `hello`, `welcome`, `left`, `player_joined`,
`player_left`, `player_disconnected`, `player_reconnected`, `host_changed`,
`room_state`, `message {from, data}`, `echo`, `error {code, message,
request}` e `ping`; frames binários `[u8 slot de quem mandou][payload]`.

Uma recusa não derruba a conexão: vira `error` com um `code` estável
(`room_not_found`, `room_full`, `not_host`, `rate_limited`, …), que é o que o
cliente deve testar. A conexão substituída por um `resume` em outro lugar
recebe `{"type": "close", "code": 4409, "reason": "replaced"}` antes do fim
do stream.

## Outro transporte: `RoomPeer` e `RoomSession`

Um transporte é um `RoomPeer` (mandar JSON, mandar bytes, fechar) mais um
laço de leitura que entrega cada frame a uma `RoomSession`. É assim que o
servidor TCP é feito, e é a costura do endpoint WebSocket:

```rust
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};
use tempest_rust_sdk::rooms::{
    RoomPeer, RoomPeerFuture, RoomPolicy, RoomRegistry, RoomRegistryOptions, RoomSession,
};

#[derive(Default)]
struct Inbox(Mutex<Vec<Value>>);

impl RoomPeer for Inbox {
    fn send_json(&self, message: Value) -> RoomPeerFuture<'_> {
        self.0.lock().unwrap().push(message);
        Box::pin(async { Ok(()) })
    }

    fn send_bytes(&self, _data: Vec<u8>) -> RoomPeerFuture<'_> {
        Box::pin(async { Ok(()) })
    }

    fn close(&self, _code: u16, _reason: String) -> RoomPeerFuture<'_> {
        Box::pin(async { Ok(()) })
    }
}

# tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(async {
let registry = RoomRegistry::new(RoomPolicy::default(), RoomRegistryOptions::default()).unwrap();
let peer = Arc::new(Inbox::default());
let mut session = RoomSession::new(registry, peer.clone(), None);
session.handle_text(r#"{"type": "start"}"#).await;
assert_eq!(
    peer.0.lock().unwrap()[0],
    json!({
        "type": "error",
        "code": "not_in_room",
        "message": "create, join or resume a room first",
        "request": "start",
    })
);
# });
```

Quando a conexão cai, chame `session.close().await`: o lugar fica esperando
um `resume` pela janela `reconnect_grace_seconds` e os outros jogadores
recebem `player_disconnected`.

## Identidade

Sem resolvedor, todo jogador é convidado e ganha um `player_id` aleatório.
Com `RoomRegistryOptions::identity_resolver`, toda conexão precisa de um
token válido (no campo `token` do `create`/`join`, em TCP) e o `player_id`
vem dele; uma segunda conexão da mesma conta assume o lugar, como um
`resume`.

```rust
use std::sync::Arc;

use tempest_rust_sdk::rooms::{RoomIdentity, RoomPolicy, RoomRegistry, RoomRegistryOptions};

let registry = RoomRegistry::new(
    RoomPolicy::default(),
    RoomRegistryOptions {
        identity_resolver: Some(Arc::new(|token: String| async move {
            (token == "tok-alice").then(|| RoomIdentity {
                player_id: "user-alice".to_owned(),
                name: "Alice".to_owned(),
            })
        })),
        clock: None,
    },
)
.unwrap();
assert!(registry.requires_identity());
```

## Diferente do Python

- O endpoint WebSocket (`make_game_room_router`, `WebSocketRoomPeer`,
  `make_jwt_room_identity_resolver`, `UNAUTHORIZED_CLOSE_CODE`,
  `DEFAULT_GAME_ROOM_PATH`) chega com o porte de `websockets`, que traz o
  heartbeat e o resolvedor de bearer que ele usa (D50). O `RoomPeer` já é a
  costura.
- As classes de erro viram um `RoomError` com `RoomErrorKind`: o `code` de
  cada uma é o mesmo.
- `FRAME_HEADER` (um `struct.Struct`) vira `FRAME_HEADER_SIZE` (`5`).
- `serve_game_rooms_tcp` devolve um `TcpRoomServer` (`local_addr`, `close`)
  em vez de um `asyncio.Server`.
- Um `type` que não é texto numa sala com `allowed_message_types` é
  `message_not_allowed`. No Python, uma lista ou objeto ali levanta
  `TypeError` e derruba a conexão.
- `NaN`/`Infinity` num frame é recusado como JSON inválido; o Python aceita
  e devolve `NaN` no `echo`, que nenhum parser JSON lê.
- Um inteiro além de 64 bits no `data` é repassado como float.
- `reconnect_grace_seconds` é sempre float no `hello` e no
  `player_disconnected` (`0.0`); no Python sai `0` quando a política recebeu
  um inteiro.

## Recapitulando

- `RoomPolicy` + `RoomRegistry`: as salas deste processo.
- `serve_game_rooms_tcp`: o protocolo em TCP, com heartbeat e limite de frame.
- `RoomPeer` + `RoomSession`: o protocolo sobre qualquer transporte.
- `identity_resolver`: jogadores identificados por token em vez de
  convidados.
