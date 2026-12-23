# Stripe: cartão, assinatura e Checkout

`tempest_rust_sdk::integrations::payment::stripe` é o porte de
`tempest_fastapi_sdk.integrations.payment.stripe` da 1.0.0: cliente, dinheiro
em qualquer moeda e webhook verificado.

```toml
[dependencies]
tempest-rust-sdk = { version = "0.3", features = ["http", "api"] }
```

O cliente pede `http`; o extrator do webhook, também `api`.

!!! info "Quando usar"
    Cartão internacional, assinatura ou Checkout hospedado. Para Pix, use o
    contrato de [Pagamentos](payment.md).

## 1. Cobrar

```rust
use serde_json::json;
use tempest_rust_sdk::integrations::payment::stripe::{
    StripeClient, StripeClientError, StripeHttpClientOptions, StripePaymentIntent,
    stripe_http_client, to_minor_units,
};

async fn charge(stripe: &StripeClient) -> Result<StripePaymentIntent, StripeClientError> {
    let amount: i64 = to_minor_units("199.90", "brl").unwrap();
    stripe
        .payment_intents
        .create(
            &json!({
                "amount": amount,
                "currency": "brl",
                "automatic_payment_methods": {"enabled": true},
                "metadata": {"order_id": "1042"},
            }),
            Some("order-1042"),
        )
        .await
}

let http = stripe_http_client("sk_test_...", StripeHttpClientOptions::default()).unwrap();
let stripe = StripeClient::new(http);
# let _ = (stripe, charge);
```

O SDK já fez três coisas por você:

- o corpo saiu **form-encoded** (`metadata[order_id]=1042`), porque a Stripe
  não aceita JSON em escrita;
- `Stripe-Version` fixou a versão da API;
- toda escrita levou um `Idempotency-Key`.

!!! danger "`client_secret` é credencial"
    Ele autoriza confirmar **aquele** pagamento. Vai na resposta para o dono
    do pedido e em mais lugar nenhum. O `Debug` do SDK o esconde; o seu log
    também precisa.

## 2. Idempotência: passe a sua chave

Com `None`, o SDK gera uma chave por chamada. Isso cobre as tentativas
automáticas **dessa** chamada. Se o seu handler roda de novo (o usuário clicou
duas vezes, a fila reentregou), a chave é outra e a cobrança se repete.

Passe uma chave sua, como o id do pedido. A Stripe responde de novo a primeira
resposta.

## 3. Dinheiro

A Stripe cobra um inteiro cuja escala depende da moeda. Para o iene, a menor
unidade **é** a unidade:

```rust
use tempest_rust_sdk::integrations::payment::stripe::{
    format_amount, from_minor_units, to_minor_units,
};

assert_eq!(to_minor_units("10.50", "brl"), Ok(1_050));
assert_eq!(to_minor_units(1_050, "jpy"), Ok(1_050));
assert_eq!(to_minor_units("10.500", "bhd"), Ok(10_500));

assert_eq!(from_minor_units(1_050, "brl").to_string(), "10.50");
assert_eq!(format_amount(1_050, "jpy"), "1050 JPY");
```

`to_minor_units` aceita texto, inteiro ou `Decimal`. Float não compila.

!!! warning "Nunca divida por 100 na mão"
    Em BRL funciona. Em JPY, cobra cem vezes errado, e nenhum teste em BRL
    pega.

## 4. Webhook

A Stripe assina `"{t}.{corpo}"`, não só o corpo. O extrator confere a
assinatura e a janela de 5 minutos antes do seu handler:

```rust
use axum::{Extension, Json, Router, routing::post};
use serde_json::{Value, json};
use tempest_rust_sdk::integrations::payment::stripe::{
    StripeEvent, StripeWebhookEvent, StripeWebhookVerification,
    StripeWebhookVerificationOptions,
};
use tempest_rust_sdk::webhooks::WebhookConfigError;

async fn stripe_webhook(delivery: StripeWebhookEvent) -> Json<Value> {
    match delivery.event {
        Some(StripeEvent::PaymentIntentSucceeded) => {
            Json(json!({"handled": true, "intent": delivery.data_object.get("id")}))
        }
        _ => Json(json!({"handled": false, "type": delivery.event_type})),
    }
}

fn router(secret: &str) -> Result<Router, WebhookConfigError> {
    let verification =
        StripeWebhookVerification::new(secret, StripeWebhookVerificationOptions::default())?;
    Ok(Router::new()
        .route("/webhooks/stripe", post(stripe_webhook))
        .layer(Extension(verification)))
}

assert!(router("whsec_...").is_ok());
assert!(router("").is_err());
```

- Assinatura ausente, inválida ou velha: **401**, sem chegar ao handler.
- Segredo vazio: erro na montagem, não em produção.
- Evento que esta versão não conhece: `event` é `None` e `event_type` guarda o
  nome.

!!! tip "A mesma entrega chega mais de uma vez"
    A Stripe repete até receber 2xx. Grave `event_id` com índice único antes
    de agir.

Num teste, `sign_payload(corpo, segredo, timestamp)` monta o cabeçalho.

## 5. Ler, listar, expandir

```rust
use serde_json::json;
use tempest_rust_sdk::integrations::payment::stripe::{
    StripeClient, StripeClientError, StripeCustomer, StripePaginateOptions,
};

async fn read(stripe: &StripeClient) -> Result<(), StripeClientError> {
    let expand = json!({"expand": ["customer"]});
    let intent = stripe.payment_intents.retrieve("pi_123", Some(&expand)).await?;
    if let Some(customer) = &intent.customer {
        println!("{}", customer.id());
        if let Some(Ok(full)) = customer.expanded::<StripeCustomer>() {
            println!("{:?}", full.email);
        }
    }

    let mut customers = stripe
        .customers
        .auto_paginate(None, StripePaginateOptions::default());
    while let Some(customer) = customers.next().await {
        println!("{}", customer?.id);
    }
    Ok(())
}
# let _ = read;
```

Campo que o SDK não nomeia continua em `extra`. Recurso que ele não traz é uma
linha:
`StripeResource::<StripeObject>::new(&stripe, "disputes", Some("dispute"))`.
Ação fora dos cinco verbos, como a captura, vai por `stripe.request(...)`.

## 6. Erros

| `StripeClientError` | Quando |
| --- | --- |
| `Api` | A Stripe recusou. `code`, `decline_code` e `request_id` vêm prontos. |
| `Http` | Sem resposta. A cobrança pode existir: repita com a **mesma** chave. |
| `ObjectMismatch` | Veio um objeto de outro tipo. |
| `Invalid` | O id mudaria o caminho da URL. Nada foi enviado. |
| `Decode` | O objeto não tem a forma esperada. |

## O que muda em relação ao Python

- Campo expansível é `StripeExpandable`: id ou objeto. No Python, o `expand`
  desta página falha na validação.
- Texto ou mapa `null` chega vazio, em vez de derrubar a leitura.
- Xelim ugandês (`ugx`) usa duas casas, como a Stripe pede. O Python cobra um
  centésimo.
- `make_stripe_webhook_dependency` virou `StripeWebhookVerification` mais o
  extrator.

## Recapitulando

- Valor passa por `to_minor_units`, sempre.
- A chave de idempotência é sua, não do acaso.
- O extrator verifica; você deduplica por `event_id`.
- `client_secret` não vai para log.
