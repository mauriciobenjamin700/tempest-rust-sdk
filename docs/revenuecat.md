# RevenueCat: assinaturas in-app

Recebe, autentica e deduplica webhooks do RevenueCat (App Store e Google Play),
normaliza os vinte e um tipos de evento num estado único e reconcilia o cliente
pela REST API v1. É o porte de
`tempest_fastapi_sdk.integrations.subscriptions.revenuecat`, comparado byte a
byte com o Python v1.0.0 em `tests/revenuecat_contract.rs`.

```toml
[dependencies]
tempest-rust-sdk = { version = "0.1.0", features = ["http", "api", "sqlite", "settings"] }
```

A feature `http`, o mesmo extra do Python, traz os enums, os schemas, o `normalize`,
as funções de autenticação e o `RevenueCatClient`. O extractor
`RevenueCatWebhookDelivery` pede `api`; o router com `WebhookInbox` pede `api`
e `db` (`sqlite` ou `postgres`).

## Autenticar webhooks

O RevenueCat oferece duas camadas de verificação:

- um valor de `Authorization` configurado no painel (`verify_authorization`,
  aceitando ou dispensando o prefixo `Bearer ` em qualquer lado);
- assinatura HMAC-SHA256 opcional em `X-RevenueCat-Webhook-Signature: t=<ts>,v1=<hex>`
  sobre `"<timestamp>.<corpo_cru>"` (`verify_signature`, janela padrão de 300 s).

As duas comparações rodam em tempo constante, e segredo vazio falha fechado.

```rust
use tempest_rust_sdk::integrations::subscriptions::revenuecat::{
    VerifySignatureOptions, sign_payload, verify_authorization, verify_signature,
};

assert!(verify_authorization("Bearer segredo", "segredo"));
assert!(!verify_authorization("", ""));

let body: &[u8] = br#"{"api_version":"1.0","event":{"id":"evt-1","type":"RENEWAL"}}"#;
let header: String = sign_payload(body, "whsec_rc", 1_700_000_000).unwrap();
assert!(verify_signature(
    body,
    &header,
    "whsec_rc",
    VerifySignatureOptions {
        now: Some(1_700_000_060.0),
        ..VerifySignatureOptions::default()
    },
));
assert!(!verify_signature(
    body,
    &header,
    "whsec_rc",
    VerifySignatureOptions {
        now: Some(1_700_000_400.0),
        ..VerifySignatureOptions::default()
    },
));
```

## Normalizar eventos

`parse_webhook` valida o corpo (exige `event.id` e `event.type` não vazios,
preserva campos futuros em `extra` e deixa `subscriber_attributes` fora da
serialização) e `normalize` reduz qualquer evento num `SubscriptionSnapshot`.
Tipo de evento desconhecido vira `SubscriptionStatusEnum::Unknown` em vez de
falhar.

```rust
use tempest_rust_sdk::integrations::subscriptions::revenuecat::{
    SubscriptionStatusEnum, normalize, parse_webhook,
};

let raw: &[u8] = br#"{
    "api_version": "1.0",
    "event": {
        "id": "evt-42",
        "type": "CANCELLATION",
        "cancel_reason": "CUSTOMER_SUPPORT",
        "app_user_id": "user-7",
        "entitlement_ids": null,
        "subscriber_attributes": {"$email": {"value": "pessoa@exemplo.com"}}
    }
}"#;
let webhook = parse_webhook(raw).unwrap();
assert_eq!(webhook.event.entitlement_ids, Vec::<String>::new());
assert!(webhook.event.subscriber_attributes.contains_key("$email"));
assert!(serde_json::to_value(&webhook).unwrap()["event"].get("subscriber_attributes").is_none());

let snapshot = normalize(&webhook.event);
assert_eq!(snapshot.status, SubscriptionStatusEnum::Refunded);
assert_eq!(snapshot.reason.as_deref(), Some("CUSTOMER_SUPPORT"));
```

## Router com `WebhookInbox`

`make_revenuecat_webhook_router` monta `POST /webhooks/revenuecat`, autentica a
entrega, grava uma única vez no `WebhookInbox` sob `("revenuecat", event.id)`
sem persistir `subscriber_attributes` e responde `200` com
`RevenueCatWebhookAck` antes de rodar regra de negócio.

```rust
use axum::body::Body;
use axum::http::{Request, StatusCode};
use sea_orm::{ConnectionTrait, DbBackend, Schema};
use tempest_rust_sdk::api::{ExceptionHandlerOptions, register_exception_handlers};
use tempest_rust_sdk::db::{
    AsyncDatabaseManager, DatabaseOptions, WebhookInbox, WebhookInboxOptions,
    webhook_event_indexes,
};
use tempest_rust_sdk::integrations::subscriptions::revenuecat::{
    RevenueCatWebhookRouterOptions, make_revenuecat_webhook_router,
};
use tower::ServiceExt;

mod rc_inbox {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "RcInboxModel", webhook_event)]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "rc_inbox_events")]
    pub struct Model {}

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

# tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(async {
let manager = AsyncDatabaseManager::new("sqlite::memory:", DatabaseOptions::default());
manager.connect().await.unwrap();
let db = manager.connection().unwrap();
let schema = Schema::new(DbBackend::Sqlite);
db.execute(&schema.create_table_from_entity(rc_inbox::Entity)).await.unwrap();
for index in webhook_event_indexes::<rc_inbox::Entity>() {
    db.execute(&index).await.unwrap();
}

let inbox = WebhookInbox::<rc_inbox::Entity>::new(db, WebhookInboxOptions::default());
let app = register_exception_handlers(
    make_revenuecat_webhook_router(
        inbox,
        Some("whk-secret".into()),
        RevenueCatWebhookRouterOptions::default(),
    )
    .unwrap(),
    ExceptionHandlerOptions::default(),
);

let body = r#"{"api_version":"1.0","event":{"id":"evt-1","type":"RENEWAL"}}"#;
let req = Request::post("/webhooks/revenuecat")
    .header("Authorization", "whk-secret")
    .body(Body::from(body))
    .unwrap();
assert_eq!(app.oneshot(req).await.unwrap().status(), StatusCode::OK);
# });
```

Quando a rota precisa ser sua (sem `WebhookInbox`), coloque
`Extension(RevenueCatWebhookVerification)` na rota e receba
`RevenueCatWebhookDelivery` diretamente como extractor (D15).

## Reconciliação: `RevenueCatClient`

`RevenueCatClient::get_subscriber` chama `GET /v1/subscribers/{app_user_id}`
codificando o identificador (incluindo `$RCAnonymousID:...`) sem enviar
`X-Platform`, e aceita o `HttpClient` montado por `revenuecat_http_client` ou
direto de `RevenueCatSettings::revenuecat_kwargs()`.

```rust
use tempest_rust_sdk::http_client::HttpClient;
use tempest_rust_sdk::integrations::subscriptions::revenuecat::{
    RevenueCatClient, RevenueCatHttpClientOptions, revenuecat_http_client,
};
use tempest_rust_sdk::settings::{BaseAppSettings, RevenueCatSettings, SettingsSources};

# async fn run() -> Result<(), Box<dyn std::error::Error>> {
let http = revenuecat_http_client("sk_test", RevenueCatHttpClientOptions::default())?;
let client = RevenueCatClient::new(http);
let info = client.get_subscriber("user-1456").await?;
let _ = info.subscriber.entitlements.len();

let settings = RevenueCatSettings::load_from(
    SettingsSources::new().with_env("REVENUECAT_API_KEY", "sk_test"),
)?;
let from_settings = RevenueCatClient::new(HttpClient::new(settings.revenuecat_kwargs().into())?);
let _ = from_settings;
# Ok(())
# }
```

!!! warning "O endpoint é *Get or Create*"
    O RevenueCat cria o cliente e responde `201` quando nunca viu o
    `app_user_id`. Reconcilie apenas ids vindos de webhook ou da sua tabela de
    usuários.

## Diferente do Python

- `make_revenuecat_webhook_dependency` vira o extractor
  `RevenueCatWebhookDelivery` com `Extension(RevenueCatWebhookVerification)`
  (D15). `SecretSource` é um enum (`Static` / `Dynamic(&Parts)`).
- Em `RevenueCatEvent`, o campo JSON `type` se chama `event_type`
  (`#[serde(rename = "type")]`), porque `type` é palavra reservada em Rust.
- `RevenueCatSubscription::store_transaction_id` usa o enum fechado
  `StoreTransactionId` (`String` ou `Int`), preservando os dois formatos do
  RevenueCat.
- `RevenueCatWebhookRouterOptions` omite `tags`, `include_in_schema` e
  `docs_locale` (metadados OpenAPI do FastAPI).

## Recapitulando

- `verify_authorization` e `verify_signature` autenticam entregas em tempo
  constante e falham fechado sem segredo.
- `parse_webhook` preserva campos extras e nunca serializa
  `subscriber_attributes`; `normalize` reduz todos os 21 tipos de evento em
  `SubscriptionSnapshot`.
- `make_revenuecat_webhook_router` deduplica no `WebhookInbox` e responde `200`
  com `RevenueCatWebhookAck`.
- `RevenueCatClient::get_subscriber` reconcilia o assinante na REST API v1.
