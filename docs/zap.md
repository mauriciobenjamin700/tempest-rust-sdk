# zap-api: WhatsApp

Fala com o zap-api, um gateway de WhatsApp auto-hospedado: envia mensagens,
recebe o webhook assinado e guarda o que chegou e o que saiu. É o porte de
`tempest_fastapi_sdk.integrations.messaging.zap`, comparado com o Python v1.0.0
em `tests/zap_contract.rs`, `tests/zap_inbox_contract.rs` e
`tests/zap_stream_contract.rs`.

```toml
[dependencies]
tempest-rust-sdk = { version = "0.1.0", features = ["http", "api", "sqlite", "settings"] }
```

A feature `http` traz o cliente, os schemas e a verificação da assinatura. O
extractor `ZapWebhookDelivery` e o `make_zap_webhook_router` pedem `api`; o
`ZapInbox` pede `db` (`sqlite` ou `postgres`), e o `make_zap_inbox_router` pede
os dois. A conexão WebSocket `ZapStream` pede `websocket`, o mesmo extra do
Python.

## Enviar uma mensagem

`ZapSettings` lê `ZAP_BASE_URL`, `ZAP_API_KEY`, `ZAP_WEBHOOK_SECRET` e
`ZAP_TIMEOUT`. O `ZapClient` tem um método por rota do gateway.

```rust
use tempest_rust_sdk::integrations::messaging::zap::{
    SendTextRequest, ZapClient, ZapHttpClientOptions, zap_http_client,
};
use tempest_rust_sdk::settings::{BaseAppSettings, SettingsSources, ZapSettings};

# async fn run() -> Result<(), Box<dyn std::error::Error>> {
let settings = ZapSettings::load_from(
    SettingsSources::new()
        .with_env("ZAP_BASE_URL", "http://127.0.0.1:3000")
        .with_env("ZAP_API_KEY", "CHANGE_ME"),
)?;
let kwargs = settings.zap_http_kwargs();
let zap = ZapClient::new(zap_http_client(
    &kwargs.base_url,
    &kwargs.api_key,
    ZapHttpClientOptions {
        timeout: kwargs.timeout,
        ..ZapHttpClientOptions::default()
    },
)?);

let accepted = zap
    .send_text(
        &SendTextRequest {
            to: "5583999990000".to_owned(),
            text: "Pedido confirmado".to_owned(),
            reply_to: None,
        },
        Some("pedido-1042"),
    )
    .await?;
println!("{:?} {:?}", accepted.id, accepted.status);
# Ok(())
# }
```

O envio é assíncrono: a resposta é a linha que entrou na fila do gateway, não a
entrega. Os status seguintes chegam pelo webhook, com o mesmo `id`.

Passe uma `idempotency_key` nova por mensagem e repita a mesma ao tentar de novo
**aquela** mensagem. O gateway devolve a linha original com `deduped = true`,
sem enviar duas vezes.

O corpo é validado antes de sair. Para conferir sem enviar, use `validate`:

```rust
use tempest_rust_sdk::integrations::messaging::zap::SendTextRequest;
use tempest_rust_sdk::{Validate, ValidateError};

let request = SendTextRequest {
    to: "83 99999-0000".to_owned(),
    text: "oi".to_owned(),
    reply_to: None,
};
let Err(ValidateError::Fields(errors)) = request.validate() else {
    panic!("refused");
};
assert_eq!(errors[0].msg, r"String should match pattern '^\d{10,15}$'");
```

Um arquivo vai por URL (`send_image`), em base64 (`send_image_base64`) ou como
upload (`upload_image`).

!!! warning "O upload não é validado"
    Como no Python, `upload_*` envia os valores como estão. Chame `validate` no
    formulário se quiser o erro antes da requisição.

## Receber o webhook

Mensagens recebidas e mudanças de status chegam na mesma URL. O
`make_zap_webhook_router` confere a assinatura e entrega o corpo tipado ao
handler do evento.

```rust
use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use tempest_rust_sdk::integrations::messaging::zap::{
    ZapInboundMessage, ZapWebhookRouterOptions, ZapWebhookVerification, make_zap_webhook_router,
    webhook_verifier,
};
use tower::ServiceExt;

# tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(async {
let app = make_zap_webhook_router(
    ZapWebhookVerification::new("CHANGE_ME").unwrap(),
    ZapWebhookRouterOptions {
        on_inbound: Some(Arc::new(|message: ZapInboundMessage| {
            Box::pin(async move {
                println!("{:?}: {:?}", message.chat_key, message.text);
                Ok(())
            })
        })),
        ..ZapWebhookRouterOptions::default()
    },
);

let body = r#"{
    "event": "message.received",
    "messageId": "3EB0A",
    "from": "5583999990000@s.whatsapp.net",
    "chatKey": "5583999990000",
    "text": "oi",
    "timestamp": "2026-01-02T03:04:05Z"
}"#;
let digest = webhook_verifier("CHANGE_ME").unwrap().expected(body.as_bytes());
let signed = Request::post("/webhooks/zap")
    .header("x-zap-signature", format!("sha256={digest}"))
    .body(Body::from(body))
    .unwrap();
assert_eq!(app.clone().oneshot(signed).await.unwrap().status(), StatusCode::OK);

let unsigned = Request::post("/webhooks/zap").body(Body::from(body)).unwrap();
assert_eq!(app.oneshot(unsigned).await.unwrap().status(), StatusCode::UNAUTHORIZED);
# });
```

O gateway tenta de novo tudo o que não for `2xx`. Por isso:

- evento sem handler, ou que o SDK não conhece, responde `200` e vai para o log
  em `debug`, só com o nome dos campos;
- handler que devolve `Err` responde aquele erro, e a mesma mensagem volta. Use
  o `message_id` para não processar duas vezes.

Durante a troca do segredo, aceite os dois:
`ZapWebhookVerification::new(novo)?.or_verifier(webhook_verifier(antigo)?)`.

Se a rota precisa ser sua, coloque `Extension(ZapWebhookVerification)` nela e
receba `ZapWebhookDelivery` como extractor.

## Guardar e responder

O `ZapInbox` cuida das regras que todo serviço reescreve, sobre duas tabelas que
você declara:

- a mensagem recebida é gravada uma vez, mesmo entregue duas;
- o status da entrega só anda para frente, mesmo com callbacks fora de ordem;
- o envio é registrado uma vez por `idempotency_key`.

`make_zap_inbox_router` é a rota pronta em volta dele. O `on_reply` roda depois
que a mensagem foi gravada, fora da requisição.

```rust
use std::sync::Arc;

use axum::Router;
use sea_orm::DatabaseConnection;
use tempest_rust_sdk::AppError;
use tempest_rust_sdk::integrations::messaging::zap::{
    DEFAULT_REPLY_KEY_PREFIX, ZapClient, ZapInboundMessage, ZapInbox, ZapInboxRouterOptions,
    ZapWebhookVerification, make_zap_inbox_router,
};

mod message {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "ZapMessageModel", zap_inbound_message)]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "zap_messages")]
    pub struct Model {}

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

mod delivery {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "ZapDeliveryModel", zap_delivery)]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "zap_deliveries")]
    pub struct Model {}

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

type Inbox = ZapInbox<'static, message::Entity, delivery::Entity>;

async fn answer(message: ZapInboundMessage, inbox: Inbox) -> Result<(), AppError> {
    let chat_key = message.chat_key.unwrap_or_default();
    inbox
        .send_reply(&chat_key, &message.message_id, "Recebemos!", DEFAULT_REPLY_KEY_PREFIX)
        .await?;
    Ok(())
}

fn webhook(db: DatabaseConnection, zap: ZapClient, secret: &str) -> Router {
    make_zap_inbox_router(
        db,
        zap,
        ZapWebhookVerification::new(secret).expect("a webhook secret"),
        ZapInboxRouterOptions {
            on_reply: Some(Arc::new(|message: ZapInboundMessage, inbox: Inbox| {
                Box::pin(answer(message, inbox))
            })),
            ..ZapInboxRouterOptions::default()
        },
    )
}
# let _ = webhook;
```

Responda sempre para `chat_key`, nunca para `from_`, que pode ser um endereço
`@lid`. Mensagem de grupo, lista de transmissão ou canal é `skipped` por padrão:
mude com `accepted_servers`.

!!! warning "O `on_reply` não sobrevive a uma queda"
    Se o processo cair durante a resposta, ela se perde: a nova entrega já é
    `duplicate`. Quando isso importa, enfileire a resposta no `on_reply`.

## WebSocket

O `ZapStream` recebe as mensagens por uma conexão que o seu serviço abre, sem URL
pública. Ele pede as features `http` e `websocket`.

```rust
use tempest_rust_sdk::integrations::messaging::zap_ws::{
    SubscribeFrame, ZapStream, ZapStreamClientFrame, ZapStreamError, ZapStreamOptions,
    ZapStreamServerFrame,
};

# async fn run() -> Result<(), ZapStreamError> {
let stream = ZapStream::connect(ZapStreamOptions {
    url: "wss://zap.example.com/ws".to_owned(),
    ..ZapStreamOptions::new("CHANGE_ME")
})
.await?;

let subscribe = ZapStreamClientFrame::Subscribe(SubscribeFrame { room: "*".to_owned() });
stream.send(&subscribe).await?;

while let Some(frame) = stream.next().await {
    match frame {
        Ok(ZapStreamServerFrame::Message(message)) => {
            println!("{}: {:?}", message.payload.remote_jid, message.payload.text);
        }
        Ok(ZapStreamServerFrame::Ack(ack)) => println!("{}", ack.event),
        Ok(ZapStreamServerFrame::Error(error)) => println!("{}", error.message),
        Err(ZapStreamError::Frame(error)) => println!("frame ignorado: {error}"),
        Err(error) => return Err(error),
    }
}
# Ok(())
# }
```

Uma sala (`room`) é um telefone, um JID ou `*`, que segue todas as conversas. Uma
conexão segue quantas salas você assinar. A resposta a cada `send` chega como
`Ack` ou `Error`, no meio dos outros frames.

- `next()` devolve `None` quando a conexão fecha bem (`1000`, `1001` ou sem
  código). Outro fim vem uma vez como `ZapStreamError::Closed`, e depois `None`.
- `receive()` lê um frame só, e qualquer fim é `ZapStreamError::Closed`.
- Um frame que o SDK não conhece é `ZapStreamError::Frame`, com a conexão ainda
  aberta: siga para o próximo.
- `close()` fecha e espera o gateway. Descartar o `ZapStream` também fecha, em
  segundo plano.

Com um `Arc<ZapStream>`, uma task pode enviar enquanto outra recebe.

!!! warning "O `ZapStream` não reconecta"
    Como no Python, quando a conexão cai é você quem chama `connect` de novo e
    refaz as assinaturas. O que chegou ao gateway nesse meio-tempo não volta: se
    nada pode se perder, use o webhook.

!!! warning "Consuma sem parar"
    A conexão guarda 16 frames e então para de ler. Se o consumidor ficar parado
    por mais tempo que o keepalive (ping a cada 20 s, 20 s para o pong), ela
    fecha com `1011`. Trabalho demorado vai para uma fila.

Abrir a conexão leva no máximo 10 segundos, e uma mensagem acima de 1 MiB fecha
com `1009`. Chave recusada é `ZapStreamError::Status(401)`. A chave vai no header
`x-api-key`: em `ws://` ela viaja sem criptografia, então use `wss://` fora de
uma rede confiável. O certificado é conferido com as raízes do sistema; numa
imagem mínima, instale o pacote `ca-certificates`.

### Só os frames

Com a feature `http` sozinha você tem os frames, para usar com outro cliente
WebSocket:

```rust
use tempest_rust_sdk::integrations::messaging::zap_ws::{
    SubscribeFrame, ZapStreamClientFrame, ZapStreamServerFrame,
};

let subscribe = ZapStreamClientFrame::Subscribe(SubscribeFrame { room: "*".to_owned() });
assert_eq!(subscribe.to_json().unwrap(), r#"{"action": "subscribe", "room": "*"}"#);

let frame = ZapStreamServerFrame::parse(r#"{"type":"error","message":"invalid room"}"#).unwrap();
assert!(matches!(frame, ZapStreamServerFrame::Error(error) if error.message == "invalid room"));
```

Nesse caso, conecte em `zap_ws::DEFAULT_URL` e envie a chave no header `x-api-key`.

## Diferente do Python

- `make_zap_webhook_dependency` vira o extractor `ZapWebhookDelivery` com
  `Extension(ZapWebhookVerification)` (D15).
- `delivery.content` é um enum (`Inbound`, `Status`, `Unmodeled`); `event()`,
  `inbound()` e `status()` leem como no Python.
- O corpo de `send_*` é obrigatório, e os uploads recebem um formulário.
- O `ZapInbox` só grava o status sobre o valor que leu. No Python, dois
  callbacks simultâneos podem voltar `read` para `delivered`.
- `ZapStream::connect` faz o papel do `async with`: não existe stream sem
  conexão. O URL e a chave vão em `ZapStreamOptions`.
- O `ZapStream` não segue redirect. O Python segue até para outro host, levando
  a chave junto.
- O `ZapStream` não oferece compressão (`permessage-deflate`), e em `ws://`
  ignora as variáveis de proxy.
- Os routers não têm `tags`, `include_in_schema` nem `docs_locale`, e o
  `make_zap_inbox_router` recebe a conexão e o cliente prontos.

## Recapitulando

- `ZapClient` envia; a resposta é a fila, não a entrega.
- `make_zap_webhook_router` verifica e distribui por evento.
- `ZapInbox` e `make_zap_inbox_router` gravam uma vez, sem voltar status.
- `ZapStream` recebe pelo WebSocket, sem reconectar sozinho.
