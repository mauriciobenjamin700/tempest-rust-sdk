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
| `Status` | a OpenPix respondeu fora de `2xx`; `4xx` é recusa |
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

## Diferente do Python

- Argumentos opcionais vão numa struct por operação (`CreateChargeParams`).
- `get_receipt` funciona. No Python 1.0.0 o caminho começa com duas barras e perde o
  primeiro segmento.
- Data e hora são sempre em UTC (`DateTime<Utc>`).
- `upload_file` recebe um `FilePart`, com nome e tipo; o Python envia tudo como
  `application/octet-stream`.
- `event` igual a `null` vira `""`, não o texto `"None"`.
- Um corpo com metade de um emoji (`"\ud83d"` sozinho) não é lido pelo `serde_json`:
  `payload` fica vazio e `body` traz os bytes.
- O Python repete toda chamada até três vezes, inclusive `create_payment`. Aqui, o que pode
  ser aplicado duas vezes sai uma vez só. Conexão cortada nunca é repetida.
- O `Debug` esconde credencial, dado pessoal, conta, chave Pix, código de pagamento e texto
  livre. O dos `...Params` mostra só o nome dos argumentos usados.

## Recapitulando

- `OpenPixSettings` e `OpenPixClient` falam com o ambiente certo.
- Dinheiro é `i64` em centavos.
- `Http` e `UnexpectedBody` pedem consulta antes de repetir.
- `OpenPixWebhookEvent` só existe com a assinatura conferida; ainda assim, releia a cobrança.
