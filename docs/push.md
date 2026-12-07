# Push unificado (navegador e celular)

Uma API para "notifique este usuário", seja qual for o aparelho. O
`DeviceService` guarda um registro por aparelho e escolhe o transporte pela
plataforma: `WebPushTransport` para o navegador (por cima do
[Web Push](webpush.md)), `FcmTransport` para iOS e Android pelo Firebase
Cloud Messaging. Aparelho que o provedor renegou (`404`/`410` na web,
`UNREGISTERED` no FCM) é apagado. É o porte do `tempest_fastapi_sdk.push`;
as requisições ao Google (token OAuth e envio FCM v1) são comparadas byte a
byte com o `firebase-admin` em `tests/push_contract.rs`.

```toml
[dependencies]
tempest-rust-sdk = { version = "0.0.0", features = ["webpush", "firebase"] }
```

A feature `webpush` já traz o `DeviceService`, as rotas e o transporte web;
`firebase` acrescenta o `FcmTransport` (assinatura RS256 com o crate `rsa`,
sem SDK do Google).

## O payload e o mascaramento

`PushPayloadSchema` é o mínimo comum aos provedores: `title`, `body`,
`image`, `tag` e `data` (só strings, como o FCM exige). Token de aparelho é
segredo; logs e erros mostram `plataforma/sha256[..12]`:

```rust
use serde_json::json;
use tempest_rust_sdk::Schema;
use tempest_rust_sdk::push::{PushDevice, PushPayloadSchema, PushPlatformEnum, mask_push_token};

let payload = PushPayloadSchema::model_validate(&json!({"title": "Oi", "data": {"pedido": "42"}})).unwrap();
assert_eq!(payload.data["pedido"], "42");
assert!(PushPayloadSchema::model_validate(&json!({"data": {"n": 1}})).is_err());

assert_eq!(mask_push_token("tok"), "1a7674eb4ee7");
let device = PushDevice::new(PushPlatformEnum::Ios, "tok");
assert_eq!(device.masked_token(), "ios/1a7674eb4ee7");
```

## Os transportes

Cada transporte implementa `PushDispatcher`: diz que plataformas atende e
entrega uma notificação a um aparelho. O primeiro transporte da lista que
atende uma plataforma fica com ela; aparelho sem transporte é pulado e
aparece em `skipped`.

```rust
use std::sync::Arc;
use tempest_rust_sdk::push::{FcmTransport, FcmTransportOptions, PushDispatcher, WebPushTransport};
use tempest_rust_sdk::settings::FirebaseSettings;
use tempest_rust_sdk::webpush::WebPushDispatcher;

fn transportes(
    dispatcher: WebPushDispatcher,
    settings: &FirebaseSettings,
) -> Vec<Arc<dyn PushDispatcher>> {
    let fcm = FcmTransport::from_settings(settings, FcmTransportOptions::default()).unwrap();
    vec![Arc::new(WebPushTransport::new(dispatcher)), Arc::new(fcm)]
}
```

`FcmTransport::from_settings` lê `FIREBASE_CREDENTIALS_JSON` ou
`FIREBASE_CREDENTIALS_PATH` (a conta de serviço) e `FIREBASE_PROJECT_ID`.
Com `FIREBASE_ENABLED=false` ele não atende plataforma nenhuma, então
aparelhos iOS e Android são pulados em vez de falhar:

```rust
use tempest_rust_sdk::push::{FcmTransport, PushDispatcher};

let fcm = FcmTransport::disabled();
assert!(!fcm.enabled());
assert!(fcm.platforms().is_empty());
```

O token OAuth é cacheado e renovado 225 s antes de vencer; `500` e `503` do
FCM têm até cinco tentativas, e um `401` renova o token e tenta de novo.

!!! note "Diferente do Python"
    No Python, uma falha do endpoint de token do Google
    (`google.auth.exceptions.RefreshError`) escapa do `FCMTransport`, e o
    `asyncio.gather` do `notify_user` aborta a notificação de **todos** os
    aparelhos, os web inclusive. Aqui ela é um `PushError`
    (`"FCM delivery failed for ios/...: RefreshError"`) daquele aparelho e o
    resto segue.

## Guardar aparelhos e notificar

`device_token_model` é a tabela `device_tokens` (token único, token e
chaves como colunas secretas, `last_seen_at`). `DeviceService::register` é
idempotente por token e confere endpoint web com a mesma checagem de saída
do Web Push; `notify_user` entrega em paralelo e devolve um
`PushFanoutResult`:

```rust
use std::sync::Arc;
use tempest_rust_sdk::db::BaseRepository;
use tempest_rust_sdk::push::{
    DeviceService, NotifyDevicesOptions, PushDispatcher, PushFanoutResult, PushPayloadSchema,
};
use uuid::Uuid;

async fn avisar(
    db: &sea_orm::DatabaseConnection,
    transports: &[Arc<dyn PushDispatcher>],
    user_id: Uuid,
    aparelho_atual: String,
) -> Result<PushFanoutResult, tempest_rust_sdk::AppError> {
    let service = DeviceService::new(BaseRepository::new(db), transports);
    let payload = PushPayloadSchema {
        title: Some("Sincronizado".to_owned()),
        ..PushPayloadSchema::default()
    };
    let options = NotifyDevicesOptions {
        exclude_tokens: vec![aparelho_atual],
        ..NotifyDevicesOptions::default()
    };
    service.notify_user(user_id, &payload, &options).await
}
```

`delivered()`, `pruned()` e `failed()` resumem o resultado, e `as_dict()` é o
mesmo JSON do Python. Uma entrega que falha nunca derruba as outras.

## As rotas

`make_push_router` monta `POST {prefix}/register` (`201
{"status":"registered"}`), `POST {prefix}/unregister` (só apaga aparelho do
próprio usuário) e, com `vapid_public_key`, o
`GET {prefix}/vapid-public-key` que o navegador precisa para se inscrever:

```rust
use std::sync::Arc;
use tempest_rust_sdk::UnauthorizedException;
use tempest_rust_sdk::api::{ExceptionHandlerOptions, register_exception_handlers};
use tempest_rust_sdk::push::{PushDispatcher, PushRouterOptions, make_push_router};
use tempest_rust_sdk::webpush::{CurrentUserId, VapidPublicKey};

fn rotas(
    db: sea_orm::DatabaseConnection,
    transports: Vec<Arc<dyn PushDispatcher>>,
    chave_publica: String,
) -> axum::Router {
    let current_user_id: CurrentUserId =
        Arc::new(|_parts| Box::pin(async { Err(UnauthorizedException::default().into()) }));
    register_exception_handlers(
        make_push_router(
            db,
            transports,
            current_user_id,
            PushRouterOptions {
                vapid_public_key: Some(VapidPublicKey::Static(chave_publica)),
                ..PushRouterOptions::default()
            },
        ),
        ExceptionHandlerOptions::default(),
    )
}
```

Como no Web Push, token já registrado em outra conta fica com o dono
original (`transfer_ownership` muda isso), e endpoint web privado responde
`422 PUSH_ENDPOINT_NOT_PUBLIC`.

## Recapitulando

- `DeviceService` escolhe o transporte pela plataforma; aparelho sem
  transporte é pulado.
- `WebPushTransport` usa o `WebPushDispatcher`; `FcmTransport` fala direto
  com a API HTTP v1 do FCM.
- Aparelho renegado pelo provedor é apagado; outras falhas ficam em
  `failed()` e o registro continua.
- Falha de token do Google é falha daquele aparelho, não do fan-out.
