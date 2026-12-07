# Server-Sent Events

Um stream SSE é uma resposta HTTP que não termina: o servidor escreve um
evento quando quer, e o `EventSource` do navegador entrega cada um ao
JavaScript e reconecta sozinho quando a conexão cai. É o caminho mais curto
para notificação, progresso e painel ao vivo, sem WebSocket.

A feature `sse` traz as peças do `tempest_fastapi_sdk.sse`, com os mesmos
bytes no fio:

- `ServerSentEvent`: um frame no formato do protocolo.
- `EventStream`: a fila de uma conexão, com heartbeat e limite.
- `sse_response`: a resposta `text/event-stream` com os headers certos.
- `SseBroker`: entrega por canal, num processo ou entre workers.
- `make_sse_router` (com `auth`): o stream autenticado por ticket.

```toml
[dependencies]
tempest-rust-sdk = { version = "0.1", features = ["sse", "auth"] }
```

## Um frame

Cada evento vira linhas `campo: valor` e termina numa linha em branco. A
ordem é a do Python: comentário, `event`, `id`, `retry` e uma linha `data:`
por linha do payload. Texto vai como está; qualquer outro valor vai como o
`json.dumps` do Python o escreve (`", "` e `": "` entre os itens, não ASCII
escapado).

```rust
use serde_json::json;
use tempest_rust_sdk::sse::ServerSentEvent;

let event = ServerSentEvent {
    event: Some("pedido".to_owned()),
    id: Some("42".to_owned()),
    ..ServerSentEvent::new(json!({"status": "pago", "valor": 10.5}))
};
assert_eq!(
    event.encode(),
    "event: pedido\nid: 42\ndata: {\"status\": \"pago\", \"valor\": 10.5}\n\n"
);
```

O `id` é o `Last-Event-ID` que o navegador manda de volta no header ao
reconectar; o `retry` é o intervalo de reconexão em milissegundos.

!!! info "Frame de controle"
    Um frame sem payload e sem `event`, mas com comentário, `id` ou
    `retry`, sai **sem** linha `data:`. É ela que faz o navegador disparar
    `onmessage`: com ela, o `: keepalive` do heartbeat chegaria ao código
    como uma mensagem vazia.

## A fila de uma conexão

O handler cria um `EventStream` por cliente, publica de onde quiser (uma
task, outro handler) e devolve a resposta. `close` termina o stream depois
dos eventos que já estão na fila.

```rust
use axum::{Router, response::Response, routing::get};
use tempest_rust_sdk::sse::{EventStream, EventStreamOptions, PublishOptions, SseResponseOptions};

async fn progresso() -> Response {
    let stream = EventStream::new(EventStreamOptions::default());
    let producer = stream.clone();
    tokio::spawn(async move {
        for passo in 1..=3 {
            producer.publish(format!("passo {passo}"), PublishOptions::default()).await;
        }
        producer.close().await;
    });
    stream.response(SseResponseOptions::default())
}

let app: Router = Router::new().route("/api/progresso", get(progresso));
```

A resposta leva `Content-Type: text/event-stream; charset=utf-8`,
`Cache-Control: no-cache`, `Connection: keep-alive` e `X-Accel-Buffering: no`
(o nginx não segura os eventos num buffer). Esses três passam por cima de
qualquer header de mesmo nome que você mande em `SseResponseOptions.headers`.

### Heartbeat

Sem evento por `heartbeat_seconds` (15 por padrão), o stream escreve
`: keepalive`, um comentário que o navegador ignora e que impede o balanceador
de fechar a conexão ociosa. Para um cliente que usa a batida como prova de
vida, troque por um evento de verdade:

```rust
use std::sync::Arc;
use serde_json::json;
use tempest_rust_sdk::sse::{EventStream, EventStreamOptions, HeartbeatEvent, ServerSentEvent};

let stream = EventStream::new(EventStreamOptions {
    heartbeat_seconds: Some(30.0),
    heartbeat_event: Some(HeartbeatEvent::Build(Arc::new(|| ServerSentEvent {
        event: Some("ping".to_owned()),
        ..ServerSentEvent::new(json!({"ok": true}))
    }))),
    ..EventStreamOptions::default()
});
```

### Cliente lento

A fila tem limite (`max_queue`, 1000). Cheia, o `overflow` decide:

| `OverflowPolicy` | O que acontece |
| --- | --- |
| `DropOldest` (padrão) | Descarta o evento mais velho da fila. Bom para cotação e progresso. |
| `DropNewest` | Descarta o evento que chega. |
| `Block` | `publish` espera vaga. Só para produtor dedicado a uma conexão. |

`dropped_events()` conta o que se perdeu. `max_queue: 0` tira o limite. O
`close` sempre entra na fila, em qualquer política.

### Quando o cliente sai

`SseResponseOptions.on_disconnect` roda uma vez, quando o corpo da resposta
é descartado: o stream acabou ou o cliente desconectou. É o lugar de parar o
produtor daquela conexão. Para limpeza assíncrona, faça `tokio::spawn`
dentro dele.

## Canais com `SseBroker`

Para mandar o mesmo evento a todos os clientes de um canal (um usuário, uma
sala), use o broker. `response` registra o stream e o remove quando o
cliente sai.

```rust
# tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(async {
use tempest_rust_sdk::sse::{PublishOptions, SseBroker, SseBrokerOptions, SseResponseOptions};

let broker = SseBroker::new(SseBrokerOptions::default());
let resposta = broker.response("usuario-7", SseResponseOptions::default()).unwrap();
assert_eq!(broker.local_subscribers("usuario-7"), 1);

broker.publish("usuario-7", "nova mensagem", PublishOptions::default()).await.unwrap();
broker.broadcast("manutenção em 5 minutos", PublishOptions::default()).await.unwrap();

drop(resposta);
assert!(broker.local_channels().is_empty());
# });
```

`broadcast` chega a todos os streams de todos os canais, uma vez por stream.
O canal `BROADCAST_CHANNEL` (`"__broadcast__"`) é dele: `register` e
`publish` o recusam.

### Mais de um worker

Num processo só, o broker entrega direto. Com vários workers, cada um só vê
os próprios clientes; passe um barramento em `pubsub`. O `publish` vira um
`PUBLISH` de um envelope JSON em `<prefixo>:<canal>`, e `run` (iniciado no
startup) faz `PSUBSCRIBE <prefixo>:*` e entrega cada mensagem aos streams
locais.

```rust
# tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(async {
use std::sync::Arc;
use tempest_rust_sdk::sse::{MemoryPubSub, PublishOptions, SseBroker, SseBrokerOptions, SsePubSub};

let bus: Arc<dyn SsePubSub> = Arc::new(MemoryPubSub::new());
let opcoes = SseBrokerOptions {
    pubsub: Some(bus),
    channel_prefix: "pedidos-api:sse".to_owned(),
    heartbeat_seconds: None,
    ..SseBrokerOptions::default()
};
let worker_a = SseBroker::new(opcoes.clone());
let worker_b = SseBroker::new(opcoes);

let stream = worker_b.register("sala-1").unwrap();
let consumidor = worker_b.clone();
tokio::spawn(async move { consumidor.run().await });
tokio::task::yield_now().await;

worker_a.publish("sala-1", "oi", PublishOptions::default()).await.unwrap();
assert_eq!(stream.next_frame().await.as_deref(), Some(&b"data: oi\n\n"[..]));
worker_b.aclose();
# });
```

`SsePubSub` são os dois comandos do Redis que o broker usa (`PUBLISH` e
`PSUBSCRIBE`). `MemoryPubSub` é a versão em processo, para teste e para
vários brokers num processo. Em produção, com a feature `cache`, o próprio
`AsyncRedisManager` é o barramento:

```rust
use std::sync::Arc;
use tempest_rust_sdk::cache::AsyncRedisManager;
use tempest_rust_sdk::sse::{SseBroker, SseBrokerOptions, SsePubSub};

let redis = AsyncRedisManager::new("redis://127.0.0.1:6379/0");
let broker = SseBroker::new(SseBrokerOptions {
    pubsub: Some(Arc::new(redis.clone()) as Arc<dyn SsePubSub>),
    channel_prefix: "pedidos-api:sse".to_owned(),
    ..SseBrokerOptions::default()
});
```

O `publish` usa a conexão do manager, então o `connect()` do startup vem
antes; o `run` abre uma conexão própria para o `PSUBSCRIBE`, porque conexão
inscrita não aceita outro comando. Os envelopes no Redis são os mesmos do
Python: um worker Rust e um worker Python no mesmo prefixo se entendem.

!!! warning "Um prefixo por serviço"
    O pub/sub do Redis ignora o número do banco. Dois serviços na mesma
    instância com o prefixo padrão `"sse"` recebem os eventos um do outro;
    o broker loga um aviso quando é criado assim. Um envelope publicado por
    um prefixo aninhado (`app:chat` sob `app`) é descartado pelo receptor.

## Stream autenticado

O `EventSource` do navegador não manda header. Rota de stream que lê
`Authorization: Bearer` recusa todo navegador, e o access token na query
string vaza a credencial da API inteira para log e histórico.

`make_sse_router` resolve com um ticket. O cliente troca a sessão por um
ticket em `POST /sse/ticket` (chamada autenticada comum) e abre
`GET /sse/stream?ticket=...`. O ticket é um JWT com `typ="stream"` que leva o
canal na claim `ch` e vale 60 segundos. Os guards de access token recusam
esse `typ`, então um ticket copiado de um log abre um canal por um minuto e
não autoriza mais nada.

```rust
use std::sync::Arc;
use axum::Router;
use tempest_rust_sdk::auth::{JwtOptions, JwtUser, JwtUtils};
use tempest_rust_sdk::sse::{ChannelFor, SseBroker, SseBrokerOptions, SseRouterOptions, make_sse_router};

#[derive(Clone)]
struct Usuario {
    id: String,
}

let tokens = Arc::new(JwtUtils::new("um-segredo-com-pelo-menos-32-bytes!!", JwtOptions::default()));
let canal: ChannelFor<Usuario> = Arc::new(|usuario: &Usuario| usuario.id.clone());
let sse: Router = make_sse_router(
    SseBroker::new(SseBrokerOptions::default()),
    tokens,
    JwtUser::<Usuario>::getter(),
    canal,
    SseRouterOptions {
        fallback_user: Some(JwtUser::<Usuario>::soft_getter()),
        ..SseRouterOptions::default()
    },
)
.unwrap();
```

- `POST /sse/ticket` responde `{"ticket": "...", "expires_in": 60}`.
- `GET /sse/stream` sem ticket válido (ausente, expirado, assinado por outro
  segredo, de outro `typ`, sem `ch` texto) e sem `fallback_user` responde
  `401` com `{"detail":"SSE ticket is missing or invalid","code":"UNAUTHORIZED","details":{}}`.
- `fallback_user` é consultado só sem ticket: deixa um cliente que manda
  `Authorization` pular o ticket.
- O canal vem de dentro do ticket assinado, então a rota de stream não abre
  sessão de banco e o cliente não escolhe canal.

`JwtUser::getter` precisa do `Extension(JwtUserAuth)` na rota, como em
[Autorização](authz.md).

## Diferente do Python

| Onde | Python | Rust |
| --- | --- | --- |
| quebra de linha em `event`, `id` ou comentário | Vai para o fio: `event="a\ndata: x"` injeta uma linha `data:` no stream. | O comentário vira uma linha `: ` por linha; CR e LF saem de `event` e `id`. Nenhum valor abre campo novo. |
| `close` com a fila cheia em `Block` | Espera o consumidor liberar vaga; com o cliente parado, o `close` nunca volta. | O `close` sempre entra, como diz a documentação do Python. |
| header de resposta repetido | `headers={"cache-control": ...}` em minúsculas sai **junto** com o `Cache-Control: no-cache`: dois headers. | `HeaderMap` não diferencia caixa: fica só o `no-cache`. |
| `NaN` no envelope do pub/sub | `json.loads` aceita e o frame sai `data: NaN`. | `serde_json` recusa: `SseDispatchError::InvalidJson`, a mensagem é pulada. |
| payload `bytes` | Decodificado como UTF-8. | `SseData` é texto ou JSON: decodifique antes. |
| `on_disconnect` assíncrono | Aguardado. | Callback síncrono; para limpeza assíncrona, `tokio::spawn` dentro dele. |
| `redis=` do `SSEBroker` | Cliente Redis. | `pubsub: Arc<dyn SsePubSub>`: o `AsyncRedisManager` (feature `cache`) ou outro barramento. |
| `broker` / `tokens` como fábrica por requisição | Aceitos. | Só o valor (`SseBroker` e `Arc<JwtUtils>` já são compartilháveis). |
| `channel_for` | Padrão `str(user.id)`. | Obrigatório: o Rust não sabe ler um `id` de qualquer `U`. |
| `tag`, `docs_locale` | Texto do OpenAPI das duas rotas. | As rotas não entram no OpenAPI. |

## Recapitulando

- `ServerSentEvent::encode` escreve os mesmos bytes do Python, com frame de
  controle sem `data:`.
- `EventStream` é a fila de uma conexão: heartbeat, limite com política e
  `close` que sempre passa.
- `sse_response` põe os headers que impedem cache e buffer no caminho.
- `SseBroker` entrega por canal; com um `SsePubSub`, entre workers.
- `make_sse_router` abre o stream do navegador com um ticket de um minuto,
  sem pôr o access token na URL.
