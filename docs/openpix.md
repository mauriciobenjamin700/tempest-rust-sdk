# OpenPix: cobrança Pix, reembolso e webhook

`tempest_rust_sdk::integrations::payment::openpix` é o porte de
`tempest_fastapi_sdk.integrations.payment.openpix` da 1.0.0: o cliente completo
da API da OpenPix (Woovi), o dinheiro em centavos e o webhook verificado.

```toml
[dependencies]
tempest-rust-sdk = { version = "0.3", features = ["openpix", "api", "settings"] }
```

A feature `openpix` traz o cliente e liga a `http`. O extrator do webhook pede
também `api`; o `OpenPixSettings`, `settings`.

## 1. Criar o cliente

O `OpenPixSettings` lê `OPENPIX_APP_ID` e `OPENPIX_ENVIRONMENT`. O ambiente padrão
é `sandbox`: cobrar dinheiro de verdade por engano é pior do que falhar no teste.

```rust
use tempest_rust_sdk::http_client::HttpClient;
use tempest_rust_sdk::integrations::payment::openpix::{OpenPixClient, OpenPixEnvironmentEnum};
use tempest_rust_sdk::settings::{BaseAppSettings, OpenPixSettings, SettingsSources};

let settings = OpenPixSettings::load_from(
    SettingsSources::new().with_env("OPENPIX_APP_ID", "app-id-de-teste"),
)
.unwrap();
assert_eq!(settings.openpix_environment, OpenPixEnvironmentEnum::Sandbox);

let http = HttpClient::new(settings.openpix_kwargs().into()).unwrap();
let openpix = OpenPixClient::new(http);
# let _ = openpix;
```

## 2. Cobrar

O construtor pede só o que a API exige; o resto é um método por campo. Com
`return_existing`, repetir a chamada devolve a cobrança que já existe para o mesmo
`correlationID`.

```rust
use tempest_rust_sdk::integrations::payment::PaymentClientError;
use tempest_rust_sdk::integrations::payment::openpix::{
    ChargePayload, CreateChargeParams, OpenPixClient, reais_to_cents,
};

async fn charge(openpix: &OpenPixClient) -> Result<Option<String>, PaymentClientError> {
    let cents: i64 = reais_to_cents("19.90").unwrap();
    let payload = ChargePayload::new("pedido-1042", cents).comment("Pedido 1042");
    let mut params = CreateChargeParams::default();
    params.return_existing = Some(true);
    let created = openpix.create_charge(&params, &payload).await?;
    Ok(created.br_code)
}
# let _ = charge;
```

Todo valor da API é um número inteiro de **centavos**. `reais_to_cents` converte
reais; `to_cents` lê um `value` que já está em centavos, de um JSON cru.

```rust
use serde_json::json;
use tempest_rust_sdk::integrations::payment::openpix::{cents_to_reais, reais_to_cents, to_cents};

assert_eq!(reais_to_cents("19.90"), Ok(1990));
assert_eq!(to_cents(&json!(1990.0)), Ok(1990));
assert!(to_cents(19.9).is_err());
assert_eq!(cents_to_reais(1990).unwrap().to_string(), "19.90");
```

## 3. Tratar o erro

O `PaymentClientError` diz se vale a pena tentar de novo:

| Variante | O que aconteceu |
| --- | --- |
| `InvalidPathSegment`, `InvalidBody` | nada foi enviado |
| `Status` | a OpenPix respondeu fora de `2xx`; `4xx` é recusa, com as exceções da [transferência](#6-transferir) |
| `Http` | não houve resposta; a chamada **pode ter sido aplicada** |
| `UnexpectedBody` | a OpenPix respondeu `2xx`, mas o corpo não é o documentado |

```rust
use tempest_rust_sdk::integrations::payment::PaymentClientError;

fn refused(error: &PaymentClientError) -> bool {
    match error {
        PaymentClientError::Status { response, .. } => response.status < 500,
        PaymentClientError::InvalidBody(_) | PaymentClientError::InvalidPathSegment(_) => true,
        _ => false,
    }
}
# let _ = refused;
```

O status e o corpo ficam em `error.status()` e `error.response()`. O texto do erro e o
`Debug` não trazem o corpo, a URL nem o AppID.

!!! warning "Sem resposta não é recusa"
    Depois de um timeout ou de um `UnexpectedBody`, consulte a operação antes de repetir.
    Repetir às cegas cobra, reembolsa ou paga duas vezes.

### O que o cliente repete sozinho

O `HttpClient` tenta de novo depois de um timeout ou de um `503`, mas só quando repetir não
muda nada:

- leituras, exclusões, mudanças de estado e o que a OpenPix documenta como idempotente;
- `create_charge` e `create_anticipation_beneficiary`, só com `return_existing` em `true`;
- `create_stablecoin_deposit` e `create_stablecoin_payout`, só com `correlationId`, e
  `upload_file`, só com `correlationID`.

O resto sai **uma vez**, qualquer que seja a `RetryPolicy`: `create_payment`,
`refund_charge`, `create_transfer`, saques e toda criação sem chave. Ter `correlationID` não
basta: a OpenPix não documenta que recusa um pagamento ou reembolso com o mesmo valor. Para
repetir um reembolso, leia antes `list_charge_refunds`.

## 4. Receber o webhook

A OpenPix assina o corpo com RSA. O extrator `OpenPixWebhookEvent` confere a assinatura e
responde `401` quando ela não bate.

```rust
use axum::routing::post;
use axum::{Extension, Router};
use tempest_rust_sdk::integrations::payment::openpix::{
    OpenPixEventEnum, OpenPixWebhookEvent, OpenPixWebhookVerification,
    OpenPixWebhookVerifierOptions, webhook_verifier,
};

async fn webhook(event: OpenPixWebhookEvent) -> &'static str {
    match event.event {
        Some(OpenPixEventEnum::ChargeCompleted) => "reler a cobrança",
        _ => "ignorado",
    }
}

let verifier = webhook_verifier(OpenPixWebhookVerifierOptions::default()).unwrap();
let app: Router = Router::new().route(
    "/webhooks/openpix",
    post(webhook).layer(Extension(OpenPixWebhookVerification::new(verifier))),
);
# let _ = app;
```

Evento que esta versão não conhece chega com `event` em `None` e o nome em `event_name`.

!!! danger "Releia a cobrança antes de liberar o pedido"
    A chave pública da OpenPix é RSA-1024, abaixo dos 2048 bits recomendados. Trate a
    assinatura como indício de origem e confirme o pagamento com `get_charge`.

Se a OpenPix trocar a chave, passe a nova em `public_key_pem`. `decode_public_key`
converte o texto base64 que ela publica. Chave que não é RSA falha ao criar o verificador,
não na primeira entrega.

## 5. Cobrar pelo contrato comum

O `OpenPixPixProvider` põe a OpenPix atrás do `PixProvider` da página
[Pagamentos](payment.md). O seu serviço recebe `PixCharge` e não sabe quem está do outro
lado:

```rust
use tempest_rust_sdk::http_client::{HttpClient, HttpClientOptions};
use tempest_rust_sdk::integrations::payment::adapters::OpenPixPixProvider;
use tempest_rust_sdk::integrations::payment::openpix::{OpenPixClient, OpenPixWebhookEvent};
use tempest_rust_sdk::integrations::payment::{
    PaymentError, PixProvider, PixWebhookProvider, confirm_pix_payment,
};

/// O único lugar que conhece a OpenPix.
fn build_provider(http: HttpClient) -> OpenPixPixProvider {
    OpenPixPixProvider::new(OpenPixClient::new(http))
}

/// O aviso chegou: pergunte à OpenPix antes de liberar o pedido.
async fn settle(
    provider: &OpenPixPixProvider,
    event: &OpenPixWebhookEvent,
    stored_charge_id: &str,
) -> Result<bool, PaymentError> {
    let notice = provider.parse_webhook(event)?;
    if notice.charge.is_none() {
        return Ok(false);
    }
    let confirmation =
        confirm_pix_payment(provider, stored_charge_id, "pedido-1042", 1_990).await?;
    Ok(confirmation.paid())
}

let provider = build_provider(HttpClient::new(HttpClientOptions::default()).unwrap());
assert_eq!(provider.provider_name(), "openpix");
# let _ = settle;
```

| Na OpenPix | No contrato |
| --- | --- |
| `ACTIVE` | `Pending` |
| `COMPLETED` | `Paid` |
| `EXPIRED` | `Expired` |
| qualquer outro | `Unknown`, com a palavra dela em `provider_status` |

- A criação manda `return_existing=true`: repetir a mesma `reference` devolve a mesma cobrança.
- O pagador só é enviado com nome **e** um contato (`tax_id`, `email` ou `phone`), porque a
  OpenPix recusa menos que isso.
- Cobrança estornada continua `Paid`: a OpenPix não tem estado de estorno. Pergunte a
  `get_refunded_cents`.
- Cancelar devolve só o id: `reference` vem vazia e `amount_cents`, `0`.
- Webhook cujo Pix vale menos que a cobrança (já com o desconto) chega como `Unknown`, não
  como `Paid`.

### Estornar

A `refund_reference` vira o `correlationID` do estorno. Antes de enviar, o adapter lista os
estornos da cobrança: se a referência já está lá, devolve aquele. Se o envio falha, ele lista
de novo e acha o estorno cuja resposta se perdeu.

!!! warning "Uma referência por estorno, uma chamada por vez"
    A OpenPix não documenta o que faz com um `correlationID` repetido. Duas chamadas **ao
    mesmo tempo** com a mesma referência podem estornar duas vezes: ponha-as em fila. E não
    use a mesma referência em duas cobranças, porque ela vale para a conta inteira.

## 6. Transferir

O `OpenPixPayoutProvider` é o que a carteira usa no saque. A transferência sai **uma vez**,
qualquer que seja a `RetryPolicy`:

```rust
use tempest_rust_sdk::http_client::HttpClient;
use tempest_rust_sdk::integrations::payment::adapters::OpenPixPayoutProvider;
use tempest_rust_sdk::integrations::payment::{PayoutError, PayoutProvider, PayoutRequest};

async fn pay(http: HttpClient, request: &PayoutRequest) -> &'static str {
    match OpenPixPayoutProvider::new(http).transfer_to_pix_key(request).await {
        Ok(_) => "saiu, ou está a caminho",
        Err(PayoutError::Rejected(_)) => "não saiu: devolva o saldo",
        Err(PayoutError::Failed(_)) => "não se sabe: mantenha o débito e consulte",
    }
}
# let _ = pay;
```

`Rejected` devolve o dinheiro ao saldo, então só aparece quando a OpenPix com certeza não
pagou:

| Resposta | Resultado |
| --- | --- |
| `DENIED`, `FAILED` | `Rejected` |
| `400` a `406`, `411`, `413` a `415`, `422`, `431` | `Rejected` |
| as mesmas, com mensagem de `correlationID` repetido ou pagamento já existente | `Failed` |
| `408`, `409`, `425`, `429` e outros `4xx` | `Failed` |
| `5xx`, timeout, corpo ilegível | `Failed` |

!!! danger "Dúvida não é recusa"
    Um `409` pode ser o próprio pagamento, já aceito. Devolver o saldo nesse caso paga duas
    vezes. Com `Failed`, procure pelo `correlation_id` em `get_payment` antes de decidir.

## Diferente do Python

- Argumentos opcionais vão numa struct por operação (`CreateChargeParams`).
- `get_receipt` funciona. No Python 1.0.0 o caminho começa com duas barras e perde o
  primeiro segmento.
- Data e hora são sempre em UTC (`DateTime<Utc>`).
- `upload_file` recebe um `FilePart`, com nome e tipo; o Python envia tudo como
  `application/octet-stream`.
- `event` igual a `null` vira `""`, não o texto `"None"`.
- Metade de um emoji (`"\ud83d"` sozinho, num texto cortado) vira `U+FFFD`; `body` traz os
  bytes originais.
- O Python repete toda chamada até três vezes, inclusive `create_payment`. Aqui, o que pode
  ser aplicado duas vezes sai uma vez só. Conexão cortada nunca é repetida.
- O `OpenPixPayoutProvider` aceita qualquer `HttpClient`, e trata como dúvida os `4xx` que o
  Python toma por recusa.
- A referência do estorno é comparada sem os espaços das pontas; em branco, é recusada.
- O `Debug` esconde credencial, dado pessoal, conta, chave Pix, código de pagamento e texto
  livre. O dos `...Params` mostra só o nome dos argumentos usados.

## Recapitulando

- `OpenPixSettings` e `OpenPixClient` falam com o ambiente certo.
- Dinheiro é `i64` em centavos.
- `Http` e `UnexpectedBody` pedem consulta antes de repetir.
- `OpenPixPixProvider` e `OpenPixPayoutProvider` põem a OpenPix atrás do contrato comum.
- `OpenPixWebhookEvent` só existe com a assinatura conferida; ainda assim, releia a cobrança.
