# Mercado Pago

`tempest_rust_sdk::integrations::payment::mercado_pago` porta o
`tempest_fastapi_sdk.integrations.payment.mercado_pago` da 1.0.0: o cliente da
API inteira (132 operações, geradas do cliente Python), a conversão de
dinheiro, os tópicos de notificação e a assinatura do webhook.

```toml
[dependencies]
tempest-rust-sdk = { version = "0.3", features = ["mercado-pago", "api", "settings"] }
```

A feature `mercado-pago` já liga a `http`. O extrator do webhook pede também
`api`; o `MercadoPagoSettings`, `settings`.

!!! info "Ainda não portado"
    Os adapters de Pix e cartão, a API de Orders simulada
    (`FakeMercadoPagoOrdersAPI`) e o comando `tempest mercado-pago fake-api`.

## 1. Falar com a API

```rust
use tempest_rust_sdk::http_client::HttpClient;
use tempest_rust_sdk::integrations::payment::PaymentClientError;
use tempest_rust_sdk::integrations::payment::mercado_pago::{
    DEFAULT_BASE_URL, MercadoPagoClient, Order, OrderPayer, OrderPayment, OrderPaymentMethod,
    OrderPaymentMethodType, OrderRequest, OrderRequestType, OrderTransactions, format_amount,
};
use tempest_rust_sdk::schemas::EmailStr;
use tempest_rust_sdk::settings::{BaseAppSettings, MercadoPagoSettings, SettingsSources};
use uuid::Uuid;

let settings = MercadoPagoSettings::load_from(
    SettingsSources::new().with_env("MERCADOPAGO_ACCESS_TOKEN", "TEST-token"),
)
.unwrap();
let kwargs = settings.mercado_pago_kwargs();
assert_eq!(kwargs.base_url, DEFAULT_BASE_URL);
let client = MercadoPagoClient::new(HttpClient::new(kwargs.into()).unwrap());

async fn create_pix(
    client: &MercadoPagoClient,
    attempt: Uuid,
    cents: i64,
) -> Result<Order, PaymentClientError> {
    let amount: String = format_amount(cents).expect("um valor em centavos");
    let pix = OrderPaymentMethod::new("pix", OrderPaymentMethodType::BankTransfer);
    let order = OrderRequest::new(
        OrderRequestType::Online,
        amount.clone(),
        OrderPayer::new(EmailStr::parse("comprador@example.com").expect("um email")),
        OrderTransactions::default().payments(vec![OrderPayment::new(amount, pix)]),
    )
    .external_reference("pedido-1");
    client.create_order(attempt, &order).await
}
# let _ = (client, create_pix);
```

- Argumento obrigatório vai na chamada; corpo nasce do `new` com os campos
  obrigatórios e ganha os opcionais por método.
- Filtro opcional vai num `...Params` com `Default`:
  `SearchCustomersParams::default().email("...")`.
- Campo que o provedor não documentou fica no `extra` da resposta.

!!! danger "Não existe host de teste"
    Teste e produção usam a mesma URL. O que separa uma cobrança de teste de
    uma real é **qual token** você manda. Token de produção move dinheiro de
    verdade.

## 2. Repetir sem cobrar duas vezes

O `HttpClient` tenta de novo depois de um `429`, `500`, `502`, `503`, `504`, de
uma falha de conexão ou de um timeout de leitura, mas só quando repetir não
muda nada:

- leituras, exclusões e mudanças de estado, como `update_store`;
- as escritas com `x_idempotency_key`: `create_advanced_payment` e as de
  `orders`.

Numa operação com chave, toda repetição leva **a mesma chave**, e o provedor
devolve o primeiro resultado. Guarde a chave junto do pedido: se o processo
cair e você tentar de novo com outra, são duas cobranças.

O resto sai **uma vez**, qualquer que seja a `RetryPolicy`: `create_payout`,
`create_point_payment_intent`, `create_point_refund_intent`,
`create_disbursement_refund`, `process_transaction_intent`, `create_preference`
e toda criação sem chave. `update_subscription` também: pode levar um token de
cartão, que só vale uma vez.

!!! danger "Sem chave, quem repete é você"
    Um timeout num `create_payout` não diz se o dinheiro saiu.

Depois de um timeout ou de um `5xx`, consulte a operação antes de mandar de
novo.

O erro é `PaymentClientError`. Nem o `Display` nem o `Debug` dele mostram o
corpo da resposta; leia em `error.response()`.

!!! note "O que o `Debug` esconde"
    Token, dado de cartão (número, CVV, validade, primeiros e últimos dígitos,
    portador), dado pessoal (nome, documento, email, telefone, endereço) e
    objeto livre (`metadata`, `data`) saem como `***`. Os `...Params` mostram
    só o nome dos argumentos usados. Serializar o tipo com `serde` mostra tudo:
    não mande isso para o log.

## 3. Dinheiro: o Mercado Pago fala em reais

O resto do SDK usa centavos inteiros. Converta na fronteira:

```rust
use tempest_rust_sdk::integrations::payment::mercado_pago::{
    format_amount, from_cents, to_cents,
};

assert_eq!(to_cents(19.9), Ok(1990));
assert_eq!(to_cents("19.90"), Ok(1990));
assert_eq!(from_cents(1990).unwrap().to_string(), "19.90");
assert_eq!(format_amount(1990).unwrap(), "19.90");

let error = to_cents(19.999).unwrap_err();
assert!(error.to_string().starts_with("amount 19.999 is not a whole number of cents"));
```

`to_cents` nunca arredonda. Fração de centavo ou valor negativo é erro: o campo
não é o que você pensa que é.

!!! warning "OpenPix é o contrário"
    Lá o valor vem em centavos. Trocar um pelo outro cobra cem vezes errado.

## 4. Receber o webhook

O extrator confere a assinatura antes do seu handler:

```rust
use axum::body::Body;
use axum::http::Request;
use axum::{Extension, Json, Router, routing::post};
use serde_json::{Value, json};
use tempest_rust_sdk::core::unix_time;
use tempest_rust_sdk::integrations::payment::mercado_pago::{
    MercadoPagoEventEnum, MercadoPagoWebhookEvent, MercadoPagoWebhookVerification,
    MercadoPagoWebhookVerificationOptions, SignedIds, sign_manifest,
};
use tower::ServiceExt;

async fn webhook(delivery: MercadoPagoWebhookEvent) -> Json<Value> {
    match delivery.event {
        Some(MercadoPagoEventEnum::Order) => Json(json!({"reread": delivery.data_id})),
        _ => Json(json!({"ignored": delivery.topic})),
    }
}

fn router(secret: &str) -> Router {
    let verification = MercadoPagoWebhookVerification::new(
        secret,
        MercadoPagoWebhookVerificationOptions::default(),
    );
    Router::new()
        .route("/webhooks/mercado-pago", post(webhook))
        .layer(Extension(verification))
}

# tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(async {
let ids = SignedIds { data_id: "ORD01M7B5", request_id: "req-1" };
let timestamp = format!("{:.0}", unix_time());
let digest = sign_manifest("segredo", ids, &timestamp).unwrap();
let request = Request::post("/webhooks/mercado-pago?data.id=ORD01M7B5&type=order")
    .header("x-request-id", "req-1")
    .header("x-signature", format!("ts={timestamp},v1={digest}"))
    .body(Body::empty())
    .unwrap();
assert_eq!(router("segredo").oneshot(request).await.unwrap().status(), 200);

let forged = Request::post("/webhooks/mercado-pago?data.id=ORD01M7B5&type=order")
    .body(Body::empty())
    .unwrap();
assert_eq!(router("segredo").oneshot(forged).await.unwrap().status(), 401);
# });
```

Num teste seu, `sign_manifest` monta a assinatura como acima.

!!! danger "O corpo não é assinado"
    A assinatura cobre `data.id` (da query), `x-request-id` e `ts`. O corpo e o
    tópico vêm de carona: quem capturar uma entrega pode trocá-los. **Releia o
    recurso na API pelo `data_id`** antes de liberar um pedido.

## 5. O que é recusado

Toda recusa é `401` com a mesma mensagem, sem dizer qual parte falhou:

- sem `x-signature`, ou com ele malformado;
- `ts` que não é só dígitos, ou a mais de 5 minutos do relógio;
- `data.id` ou `x-request-id` diferente do assinado, ou ausente quando a
  assinatura o cobria;
- só versões de hash que você não aceita (o default é `v1`).

!!! warning "Segredo vazio recusa tudo"
    Com `MERCADOPAGO_WEBHOOK_SECRET` vazio, o serviço sobe e toda entrega volta
    `401`. Se nenhuma notificação passa, confira o segredo primeiro.

!!! warning "QR Code não é assinado"
    Essas notificações chegam sem assinatura e nunca passam por aqui.
    Proteja-as de outro jeito.

`tolerance_seconds: None` desliga a janela. Não faça isso em produção: uma
entrega capturada passaria a valer para sempre.

## 6. O que chega no handler

| Campo | O que é |
| --- | --- |
| `data_id` | O id como veio na query. Num pedido é maiúsculo, e é assim que a API o encontra. |
| `topic`, `event` | O `type` do corpo ou, sem ele, o da query. Tópico novo: `event` é `Unknown`. |
| `payload` | O corpo decodificado; vazio se não for um objeto JSON. |
| `body` | Os bytes originais. |

## 7. Simular uma entrega

Com as features `cli` e `mercado-pago`, o `tempest` assina uma entrega e a
manda para o seu serviço local:

```bash
export MERCADOPAGO_WEBHOOK_SECRET=segredo-local
tempest mercado-pago simulate-webhook --order-id ORD01M7B5 --action order.processed
```

```text
POST http://127.0.0.1:8000/webhooks/mercado-pago?data.id=ORD01M7B5&type=order
action: order.processed
HTTP 200
{"reread":"ORD01M7B5"}
```

- `--order-json pedido.json` manda um pedido inteiro; `--url` troca a rota.
- `--fake-api` e `--transition pay` movem o pedido numa API simulada antes da
  entrega. Por enquanto, quem a serve é o `tempest mercado-pago fake-api` do
  Python.
- Sai com `1` se a rota não responder `2xx` e com `2` em erro de uso.

Não existe `--secret`: valor digitado na linha de comando fica no histórico e
no `ps`. Use a variável (`--secret-env` troca o nome) ou `--secret-file`.

## O que muda em relação ao Python

- `make_mercado_pago_webhook_dependency` virou `MercadoPagoWebhookVerification`
  mais o extrator.
- `data.id` com `;` ou letra não ASCII é recusado. No Python, uma assinatura
  capturada valida um id que ninguém assinou.
- Segredo só com espaços é recusado como o vazio.
- `ts` como `²` ou com milhares de dígitos é recusado. O Python levanta
  exceção, se a assinatura conferir.
- `to_cents` não arredonda nem depois da 28ª casa.
- Onze rotas saem com `//` no Python, e o `httpx` perde o primeiro segmento:
  `cancel_payout_transaction` chama `/payouts/...`, sem `/v1`. Aqui a rota é a
  documentada.
- O Python repete toda chamada até três vezes, inclusive `create_payout`. Aqui,
  o que pode ser aplicado duas vezes sai uma vez só. Conexão derrubada sem
  resposta nunca é repetida.
- No `simulate-webhook`, segredo só com espaços é erro de uso, e o id do pedido
  vai escapado na rota do `--fake-api`.

## Recapitulando

- Guarde a chave de idempotência com o pedido. Sem chave, a escrita sai uma
  vez só, e quem repete é você.
- Centavos dentro do seu código; reais só na fronteira.
- O extrator verifica; você relê o recurso pelo `data_id`.
- O `data.id` é assinado em minúsculas. O SDK cuida disso; não mude a caixa.
- Não existe ambiente de teste, só token de teste.
