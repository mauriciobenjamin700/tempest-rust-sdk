# Fakes e verificações de teste

Um teste que chama o WhatsApp, o LinkedIn ou um servidor de e-mail de verdade
é lento, falha sem motivo e pode mandar mensagem para alguém. O módulo
`testing::fakes` traz um substituto em memória para cada terceiro: você diz o
que ele responde, roda o seu código e confere o que saiu. Nenhum pede
credencial nem abre conexão.

```toml
[dev-dependencies]
tempest-rust-sdk = { version = "0.0.0", features = ["testing"] }
```

A feature `testing` não liga nenhuma integração. Cada fake aparece quando a
feature da integração dele também está ligada:

| Fake | Features além de `testing` | Entra no lugar de |
| --- | --- | --- |
| `FakeEmailUtils` | `email` | `EmailUtils`, por `mailer()` |
| `FakeObjectStorageClient` | `storage` | `SubjectStorageClient`, `DownloadableStore` |
| `FakePushDispatcher` | `webpush` | `PushDispatcher` |
| `FakeZapClient` | `http` | `ZapClient`, por `client()` |
| `FakeLinkedInClient` | `http` | `LinkedInClient`, por `client()` |
| `FakeRevenueCatClient` | `http` | `RevenueCatClient`, por `client()` |
| `FakeApifyClient` | `http` | `ApifyClientProtocol` |
| `FakeGeocodingBackend` | `geo` | `GeocodingBackend` |
| `FakeRoutingBackend` | `geo` | `RoutingBackend` |
| `FakePlacesBackend` | `geo` | `PlacesBackend`, `BoundingBoxPlacesBackend` |
| `FakeGmapsScraperClient` | `geo`, `http` | `PlacesBackend`, ou `GmapsScraperClient` por `client()` |
| `FakeTextBackend` | nenhuma | `TextBackend`, `ChatBackend` |
| `FakeToolStreamingBackend` | nenhuma | `ToolCallingBackend`, `ToolStreamingBackend` |
| `FakeStructuredBackend` | nenhuma | `StructuredTextBackend` |
| `FakeModerationBackend` | nenhuma | `ModerationBackend` |
| `FakeWebSearchBackend` | `http` | `WebSearchBackend` |
| `FakePixProvider` | nenhuma | `PixProvider`, `PixRefundProvider` |
| `FakeCardProvider` | nenhuma | `CardProvider` |
| `FakePayoutProvider` | nenhuma | `PayoutProvider` |

## Quando a aplicação recebe um trait

O fake implementa o trait, então ele mesmo vai no lugar do backend. Um clone
divide o estado com o original: dê um para o serviço e fique com o outro.

```rust
use std::sync::Arc;

use tempest_rust_sdk::geo::{Coordinate, GeocodingBackend};
use tempest_rust_sdk::testing::fakes::{FakeGeocodingBackend, FakePlaceOptions};

struct StoreService {
    geocoder: Arc<dyn GeocodingBackend>,
}

impl StoreService {
    async fn locate(&self, address: &str) -> Option<Coordinate> {
        let place = self.geocoder.geocode(address).await.ok()??;
        Some(place.coordinate)
    }
}

# tokio::runtime::Runtime::new().unwrap().block_on(async {
let fake = FakeGeocodingBackend::default();
let paulista = Coordinate::new(-23.5614, -46.6559);
fake.add_place("Avenida Paulista", paulista, FakePlaceOptions::default());
let service = StoreService { geocoder: Arc::new(fake.clone()) };

assert_eq!(service.locate("avenida paulista").await, Some(paulista));
assert_eq!(fake.queries(), ["avenida paulista"]);
# });
```

## Quando a aplicação recebe um cliente concreto

`ZapInbox`, por exemplo, pede um `ZapClient`. Aí o fake entrega o cliente
**de verdade**, por `client()`. As requisições dele são respondidas dentro do
processo, sem rede. A validação, a montagem da URL e a leitura da resposta que
rodam no teste são as de produção.

```rust
use tempest_rust_sdk::integrations::messaging::zap::{SendTextRequest, ZapClient, ZapClientError};
use tempest_rust_sdk::testing::fakes::FakeZapClient;

async fn notify(zap: &ZapClient, phone: &str, order: &str) -> Result<(), ZapClientError> {
    let text = SendTextRequest {
        to: phone.to_owned(),
        text: format!("Order {order} left"),
        ..SendTextRequest::default()
    };
    zap.send_text(&text, Some(order)).await.map(|_| ())
}

# tokio::runtime::Runtime::new().unwrap().block_on(async {
let fake = FakeZapClient::default();
notify(&fake.client(), "5511999999999", "42").await.expect("accepted");
notify(&fake.client(), "5511999999999", "42").await.expect("deduplicated");

let sent = fake.sent_to("5511999999999");
assert_eq!(sent.len(), 1);
assert_eq!(sent[0].body.text, "Order 42 left");
# });
```

O segundo envio usou a mesma chave de idempotência, então o fake respondeu
`deduped` e não guardou outra mensagem, como o gateway.

!!! note "O que o cliente recusa não chega ao fake"
    Um telefone inválido é recusado pelo `ZapClient` antes do envio. Essa
    chamada não aparece em `calls()` e não gasta uma falha da fila.

## Fazer a próxima chamada falhar

`fail_next` põe uma falha na fila; cada chamada consome uma. Nos fakes com
`client()`, a falha é um `FakeHttpFailure`: um status, um timeout de leitura ou
uma conexão recusada. O cliente a traduz para o erro que daria em produção.

```rust
use serde_json::json;
use tempest_rust_sdk::integrations::subscriptions::revenuecat::RevenueCatClientError;
use tempest_rust_sdk::testing::fakes::{FakeHttpFailure, FakeRevenueCatClient};

# tokio::runtime::Runtime::new().unwrap().block_on(async {
let fake = FakeRevenueCatClient::default();
fake.set_subscriber("user-1", Default::default());
fake.fail_next(FakeHttpFailure::status(503, json!({"message": "down"})));
fake.fail_next(FakeHttpFailure::ReadTimeout);

let client = fake.client();
assert!(matches!(
    client.get_subscriber("user-1").await,
    Err(RevenueCatClientError::Status(response)) if response.status == 503
));
assert!(client.get_subscriber("user-1").await.is_err());
assert!(client.get_subscriber("user-1").await.is_ok());
assert_eq!(fake.calls().len(), 3);
# });
```

Nos fakes que implementam um trait, a falha é o erro do próprio trait
(`GeocodingError`, `PushError`, `StorageError`...). Para ver o serviço de push
apagar um aparelho morto, use `PushError::gone`.

`calls()` lista os métodos chamados, os que falharam também. O cliente do fake
não repete uma chamada nem abre o circuito: uma falha na fila é uma chamada
que falha.

## E-mail e arquivos

```rust
use tempest_rust_sdk::email::SendOptions;
use tempest_rust_sdk::storage::PutObjectOptions;
use tempest_rust_sdk::testing::fakes::{FakeEmailUtils, FakeObjectStorageClient};

# tokio::runtime::Runtime::new().unwrap().block_on(async {
let email = FakeEmailUtils::default();
email
    .mailer()
    .send(["ana@example.test"], "Activation", "Your link", SendOptions::default())
    .await
    .expect("sent");
assert_eq!(email.sent_to("ana@example.test")[0].subject, "Activation");

let storage = FakeObjectStorageClient::default();
storage.put_object("a.txt", "hello", PutObjectOptions::default()).await.expect("stored");
storage.fail_delete(["a.txt"]);
assert!(storage.remove_object("a.txt", None).await.is_err());
assert_eq!(storage.objects()["a.txt"], "hello");
# });
```

`FakeEmailUtilsOptions::template_dir` aponta para os seus templates:
`render_template` gera o mesmo HTML de produção.

## Pagamentos

`FakePixProvider`, `FakeCardProvider` e `FakePayoutProvider` guardam tudo em memória.
`advance` leva a cobrança a qualquer estado, até aos que nenhum sandbox alcança, e devolve o
evento que o provedor mandaria. `fail_after_next_refund` estorna e **perde a resposta**, para
você ver se o retry estorna duas vezes:

```rust
use tempest_rust_sdk::integrations::payment::{
    PaymentError, PaymentStatusEnum, PixChargeRequest, PixProvider, PixRefund, PixRefundProvider,
};
use tempest_rust_sdk::testing::fakes::FakePixProvider;

async fn refund_ticket(
    provider: &dyn PixRefundProvider,
    charge_id: &str,
) -> Result<PixRefund, PaymentError> {
    let mut last: Result<PixRefund, PaymentError> =
        Err(PaymentError::Failed("never tried".into()));
    for _ in 0..3 {
        last = provider
            .refund_pix_charge(charge_id, Some(4_500), "ticket-42-refund")
            .await;
        if !matches!(last, Err(PaymentError::Failed(_))) {
            break;
        }
    }
    last
}

# tokio::runtime::Runtime::new().unwrap().block_on(async {
let fake = FakePixProvider::default();
let request = PixChargeRequest::new(12_000, "order-42").unwrap();
let charge = fake.create_pix_charge(&request).await.unwrap();
let id = &charge.provider_charge_id;
fake.advance(id, PaymentStatusEnum::Paid).unwrap();

fake.fail_after_next_refund(PaymentError::Failed("a resposta se perdeu".into()));
let refund = refund_ticket(&fake, id).await.unwrap();

assert_eq!(refund.refunded_cents, 4_500);
assert_eq!(fake.refunds()[id].len(), 1);
# });
```

- `FakeCardProvider::decline_next` recusa o próximo cartão. Recusa é resposta, não erro.
- No `FakePayoutProvider`, enfileire `PayoutError::Rejected` para ver o saldo voltar e
  `PayoutError::Failed` para ver o débito ficar.
- O webhook do `FakePixProvider` é um `FakePixWebhookEvent`, com o id da cobrança e o estado.

!!! warning "O que muda de provedor para provedor"
    Cobrança estornada por inteiro fica `Refunded` no fake e continua `Paid` na OpenPix:
    confira o estorno com `get_refunded_cents`, não com o status. O cancelamento devolve a
    cobrança toda no fake e só o id na OpenPix.

## Modelos de linguagem

`FakeTextBackend` responde da fila de `queue` e, vazia, ecoa o prompt
(`"[fake] ..."`). O stream sai palavra por palavra. `FakeToolStreamingBackend`
também sabe pedir ferramentas:

```rust
use serde_json::json;
use tempest_rust_sdk::genai::{ChatMessage, GenAiError, GenerationOptions, TextBackend, ToolCall};
use tempest_rust_sdk::testing::fakes::FakeToolStreamingBackend;

async fn asks_for_a_tool(backend: &dyn TextBackend, question: &str) -> Result<bool, GenAiError> {
    let Some(caller) = backend.tool_calling() else {
        return Ok(false);
    };
    let reply = caller
        .chat_with_tools(&[ChatMessage::user(question)], &[], GenerationOptions::default())
        .await?;
    Ok(!reply.tool_calls.is_empty())
}

# tokio::runtime::Runtime::new().unwrap().block_on(async {
let fake = FakeToolStreamingBackend::default();
let call = ToolCall::from_value(&json!({"function": {"name": "clock", "arguments": {}}}));
fake.queue_tool_calls([call], "");
fake.queue(["São 10h."]);

assert!(asks_for_a_tool(&fake, "Que horas são?").await.unwrap());
assert!(!asks_for_a_tool(&fake, "Obrigado").await.unwrap());
assert_eq!(fake.prompts(), ["Que horas são?", "Obrigado"]);
# });
```

`FakeStructuredBackend` devolve os structs que você enfileirou, validados pelo
`Schema`. Não há resposta padrão: com a fila vazia, a chamada falha e diz qual
struct faltou. Ele também tem o `generate_structured` do `OllamaGenerator`.
`FakeModerationBackend` marca os textos com os trechos que você deu a `flag` ou
`flag_as`, e deixa passar os outros. `FakeWebSearchBackend` devolve o que `add_results` guardou para
aquela pergunta, e nada para as outras.

## Webhooks do WhatsApp

`make_zap_inbound` e `make_zap_status` montam o corpo que o gateway mandaria, e
`sign_zap_webhook` assina:

```rust
use tempest_rust_sdk::integrations::messaging::zap::webhook_verifier;
use tempest_rust_sdk::testing::fakes::{ZapInboundOptions, make_zap_inbound, sign_zap_webhook};

let message = make_zap_inbound(ZapInboundOptions {
    text: Some("Where is my order?".to_owned()),
    ..ZapInboundOptions::default()
});
let body = serde_json::to_vec(&message).unwrap();
let signature = sign_zap_webhook(&body, "webhook-secret").unwrap();
assert!(webhook_verifier("webhook-secret").unwrap().verify(&body, &signature));
```

## Entrar no painel admin

O login do painel exige o token CSRF do formulário. `admin_login` faz o que o
navegador faz: abre a página, guarda o cookie, lê o campo escondido e envia.
Use o `cookie` da resposta nas próximas requisições. Precisa da feature `admin`.

```rust
use axum::Router;
use axum::http::StatusCode;
use tempest_rust_sdk::testing::{AdminLoginOptions, admin_login};

async fn sign_in(app: &Router) -> String {
    let login = admin_login(app, "root@example.test", "secret", AdminLoginOptions::default())
        .await
        .expect("the login form");
    assert_eq!(login.status, StatusCode::SEE_OTHER);
    login.cookie
}
```

Senha errada não é erro: olhe o `status`. `admin_csrf_token` lê só o token de
qualquer página do painel com formulário.

## Schemas documentados

`assert_schema_metadata` falha quando um campo do documento OpenAPI não tem
descrição ou exemplo. Um campo que guarda outro schema só precisa da
descrição. Precisa da feature `openapi`.

```rust
use tempest_rust_sdk::testing::{assert_schema_metadata, schema_metadata_findings};
use utoipa::{OpenApi, ToSchema};

#[derive(ToSchema)]
struct ProductSchema {
    /// Name shown in the catalog.
    #[schema(examples("Coffee"))]
    name: String,
}

#[derive(ToSchema)]
struct DraftSchema {
    price: i64,
}

#[derive(OpenApi)]
#[openapi(components(schemas(ProductSchema)))]
struct ApiDoc;

#[derive(OpenApi)]
#[openapi(components(schemas(DraftSchema)))]
struct DraftDoc;

assert_schema_metadata(&ApiDoc::openapi());
let findings = schema_metadata_findings(&DraftDoc::openapi());
assert_eq!(findings[0].render(), "DraftSchema.price: missing description, examples");
```

!!! note "Diferente do Python"
    O Python percorre as classes de um módulo e também exige `title`. O Rust
    não lista os tipos de um módulo, então a verificação lê o documento, e o
    `derive(ToSchema)` não aceita `title` em campo. Schema fora do documento
    não é verificado.

## Exclusão de dados do titular

`assert_subject_graph_valid` falha quando uma chave estrangeira nova impediria
apagar um titular. Num serviço, monte as tabelas com
`TableMetadata::of::<user::Entity>()`; veja [Privacidade](privacy.md).

```rust
use sea_orm::ColumnType;
use tempest_rust_sdk::privacy::{
    ColumnMetadata, ForeignKeyMetadata, OnDeleteAction, SubjectGraph, SubjectGraphOptions,
    TableMetadata,
};
use tempest_rust_sdk::testing::assert_subject_graph_valid;

let id = ColumnMetadata {
    name: "id".to_owned(),
    column_type: ColumnType::Uuid,
    nullable: false,
    primary_key: true,
    secret: false,
};
let users = TableMetadata {
    name: "users".to_owned(),
    columns: vec![id.clone()],
    foreign_keys: Vec::new(),
};
let owner = ColumnMetadata { name: "user_id".to_owned(), primary_key: false, ..id.clone() };
let orders = TableMetadata {
    name: "orders".to_owned(),
    columns: vec![id, owner],
    foreign_keys: vec![ForeignKeyMetadata::new(
        "user_id",
        "users",
        "id",
        Some(OnDeleteAction::Cascade),
    )],
};
let graph = SubjectGraph::new([users, orders], "users", SubjectGraphOptions::default()).unwrap();
assert_subject_graph_valid(&graph);
```

## Recapitulando

- Trait: passe o fake. Cliente concreto: passe `fake.client()` ou
  `fake.mailer()`.
- `fail_next` faz a próxima chamada falhar; `calls()` mostra o que rodou.
- `admin_login`, `assert_schema_metadata` e `assert_subject_graph_valid` cobrem
  o painel, a documentação da API e a exclusão de dados.
