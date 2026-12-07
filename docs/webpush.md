# Web Push no navegador

Notificação para o navegador sem serviço de terceiro: o servidor assina com
VAPID (ES256), cifra o corpo em `aes128gcm` (RFC 8291) e faz o `POST` no
endpoint que o navegador entregou no `PushManager.subscribe()`. É o porte do
`tempest_fastapi_sdk.webpush`; a cifra, o JWT e os headers são comparados
byte a byte com o `pywebpush` em `tests/webpush_contract.rs`.

```toml
[dependencies]
tempest-rust-sdk = { version = "0.0.0", features = ["webpush"] }
```

A feature `webpush` liga `api`, `db`, `http` e `settings`. O front do
`tempest-react-sdk` (`WebPushClient`) fala com as rotas desta página sem
adaptação.

## O despachante

`WebPushDispatcher` guarda a chave VAPID e o `sub` do JWT. A chave aceita o
escalar cru ou o DER em base64 URL-safe, ou o caminho de um PEM/DER; o
`sub` é `mailto:<e-mail>` ou `https://<host>`. Tudo isso é conferido na
construção:

```rust
use tempest_rust_sdk::webpush::{WebPushDispatcher, WebPushDispatcherOptions};

let dispatcher = WebPushDispatcher::new(
    "n2QSiqRWzt9Nzt_e925s_JD-YO8cRfPQyQS7F8vcd8o",
    "mailto:ops@example.com",
    WebPushDispatcherOptions::default(),
)
.unwrap();
assert_eq!(
    dispatcher.vapid_public_key(),
    "BAbH04cgBSaw03Ml4ciZOf0_y1wFeTWYeaJ2KFb4Xb4BA0qBlMc_kVpHqiG0OXd00w_0dmZPngvt_6FdrdRsTh4",
);

let error = WebPushDispatcher::new(
    "n2QSiqRWzt9Nzt_e925s_JD-YO8cRfPQyQS7F8vcd8o",
    "ops@example.com",
    WebPushDispatcherOptions::default(),
)
.unwrap_err();
assert!(error.0.contains("mailto:"));
```

A chave pública (`vapid_public_key()`) é o `applicationServerKey` que o
navegador pede na inscrição.

!!! note "Diferente do Python"
    O `pywebpush` só descobre uma chave inválida ou um `exp` não inteiro no
    primeiro envio. Aqui o construtor devolve `WebPushConfigurationError`
    antes de o serviço subir.

## O payload

`WebPushPayloadSchema` é o objeto que o service worker lê em
`event.data.json()`. Campo `None` fica de fora, para o navegador aplicar o
padrão dele; `data["url"]` vira o destino do clique quando `url` não vem:

```rust
use serde_json::json;
use tempest_rust_sdk::Schema;
use tempest_rust_sdk::webpush::WebPushPayloadSchema;

let payload = WebPushPayloadSchema::model_validate(&json!({
    "title": "Olá",
    "data": {"url": "/inbox"},
}))
.unwrap();
assert_eq!(payload.to_json(), r#"{"title":"Olá","url":"/inbox","data":{"url":"/inbox"}}"#);
```

`send` também aceita JSON solto (`WebPushBody::Json`), texto e bytes, como o
`send` do Python.

## Para onde ele não manda

O endpoint vem do navegador, ou seja, do cliente. Um endpoint forjado
apontando para a rede interna faria do servidor um proxy de SSRF, então todo
envio passa pela mesma checagem de saída do `HttpClient`: só `https`, só
endereço público, sem redirect, e a conexão vai para o IP que a checagem
resolveu. `check_endpoint` aplica a checagem sem enviar:

```rust
use tempest_rust_sdk::webpush::{WebPushDispatcher, WebPushDispatcherOptions, WebPushErrorKind};

# tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(async {
let dispatcher = WebPushDispatcher::new(
    "n2QSiqRWzt9Nzt_e925s_JD-YO8cRfPQyQS7F8vcd8o",
    "mailto:ops@example.com",
    WebPushDispatcherOptions::default(),
)
.unwrap();
for endpoint in ["http://push.example.com/a", "https://10.0.0.7/a", "https://[::1]/a"] {
    let error = dispatcher.check_endpoint(endpoint).await.unwrap_err();
    assert_eq!(error.kind, WebPushErrorKind::EndpointRefused { permanent: true });
}
# });
```

A recusa por endereço literal ou esquema é permanente: o endpoint nunca vai
funcionar e o `send_many` o devolve para poda. A recusa decidida pelo DNS
não é: o host pode voltar a resolver para endereço público. Ela só vira
poda depois de `prune_after_dns_refusals` recusas seguidas (padrão `3`)
espalhadas por `dns_refusal_window_seconds` (padrão uma hora); os hosts dos
serviços de push conhecidos (`KNOWN_PUSH_SERVICE_HOSTS`) nunca são
contados. Push service na rede interna: `allow_private_networks: true`.

## Enviar

`send` entrega uma notificação e devolve `WebPushError`:

| `kind` | Quando | O que fazer |
| --- | --- | --- |
| `Gone` | o push service respondeu `404`/`410` | apagar a inscrição |
| `EndpointRefused { permanent }` | a checagem de saída recusou; nada saiu | apagar se `permanent` |
| `Delivery` | qualquer outro erro: DNS, timeout, `5xx`, chave do navegador inutilizável | manter e tentar de novo |

`send_many` faz o fan-out com concorrência limitada
(`max_concurrency`) e devolve só os endpoints a podar; o resto vira log.
Uma inscrição com chave quebrada falha sozinha, sem derrubar as outras.

## Guardar inscrições e notificar

`web_push_subscription_model` é a tabela `web_push_subscriptions`
(endpoint único, chaves e endpoint como colunas secretas). Por cima dela,
`WebPushSubscriptionService` faz `subscribe` (idempotente por endpoint),
`unsubscribe`, `notify_user`, `notify_all` (paginado por cursor) e poda o
que o push service recusou:

```rust
use tempest_rust_sdk::db::BaseRepository;
use tempest_rust_sdk::webpush::{
    NotifyUserOptions, WebPushBody, WebPushDispatcher, WebPushPayloadSchema,
    WebPushSubscriptionService,
};
use uuid::Uuid;

async fn avisar(
    db: &sea_orm::DatabaseConnection,
    dispatcher: WebPushDispatcher,
    user_id: Uuid,
) -> Result<usize, tempest_rust_sdk::AppError> {
    let service = WebPushSubscriptionService::new(BaseRepository::new(db), dispatcher);
    let body = WebPushBody::Payload(WebPushPayloadSchema {
        title: Some("Pedido enviado".to_owned()),
        url: Some("/pedidos/42".to_owned()),
        ..WebPushPayloadSchema::default()
    });
    service.notify_user(user_id, &body, &NotifyUserOptions::default()).await
}
```

Um endpoint já cadastrado em outra conta fica com o dono original, e quem
pediu recebe a mesma resposta de uma inscrição nova: o endpoint é segredo do
navegador, e um `subscribe` não deve servir para tomar a inscrição de outra
pessoa. `transfer_ownership: true` muda isso.

## As rotas

`make_web_push_router` monta `POST {prefix}/subscribe`,
`POST {prefix}/unsubscribe` e, com `vapid_public_key`, o
`GET {prefix}/vapid-public-key` público. `current_user_id` resolve o
usuário antes de o corpo ser lido, então requisição anônima responde `401`
seja qual for o corpo:

```rust
use std::sync::Arc;
use tempest_rust_sdk::UnauthorizedException;
use tempest_rust_sdk::api::{ExceptionHandlerOptions, register_exception_handlers};
use tempest_rust_sdk::webpush::{
    CurrentUserId, VapidPublicKey, WebPushDispatcher, WebPushRouterOptions, make_web_push_router,
};

fn rotas(db: sea_orm::DatabaseConnection, dispatcher: WebPushDispatcher) -> axum::Router {
    let current_user_id: CurrentUserId =
        Arc::new(|_parts| Box::pin(async { Err(UnauthorizedException::default().into()) }));
    let key: String = dispatcher.vapid_public_key();
    register_exception_handlers(
        make_web_push_router(
            db,
            dispatcher,
            current_user_id,
            WebPushRouterOptions {
                vapid_public_key: Some(VapidPublicKey::Static(key)),
                ..WebPushRouterOptions::default()
            },
        ),
        ExceptionHandlerOptions::default(),
    )
}
```

Endpoint que a checagem de saída recusa responde `422
PUSH_ENDPOINT_NOT_PUBLIC` já no `subscribe`; host que não resolve é aceito,
porque o DNS pode estar só fora do ar.

## Recapitulando

- `WebPushDispatcher` assina, cifra e manda; chave e `sub` são conferidos na
  construção.
- Todo envio passa pela checagem de saída: só `https` e endereço público.
- `Gone` e recusa permanente são poda; o resto fica para a próxima.
- `WebPushSubscriptionService` e `make_web_push_router` são o lado do
  banco e das rotas. Para notificar também celulares, veja
  [Push unificado](push.md).
