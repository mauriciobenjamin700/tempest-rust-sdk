# Mercado Pago

`tempest_rust_sdk::integrations::payment::mercado_pago` ports
`tempest_fastapi_sdk.integrations.payment.mercado_pago` 1.0.0: the client of
the whole API (132 operations, generated from the Python client), money
conversion, notification topics and the webhook signature.

```toml
[dependencies]
tempest-rust-sdk = { version = "0.3", features = ["mercado-pago", "api", "settings"] }
```

The `mercado-pago` feature turns `http` on. The webhook extractor also needs
`api`; `MercadoPagoSettings` needs `settings`.

To charge through the common contract, and to simulate payments without an
account, see [Pix and cards through the contract](mercado-pago-adapter.md).

## 1. Talking to the API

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
    let amount: String = format_amount(cents).expect("an amount in cents");
    let pix = OrderPaymentMethod::new("pix", OrderPaymentMethodType::BankTransfer);
    let order = OrderRequest::new(
        OrderRequestType::Online,
        amount.clone(),
        OrderPayer::new(EmailStr::parse("buyer@example.com").expect("an email")),
        OrderTransactions::default().payments(vec![OrderPayment::new(amount, pix)]),
    )
    .external_reference("order-1");
    client.create_order(attempt, &order).await
}
# let _ = (client, create_pix);
```

- A required argument goes in the call; a body is built by `new` with its
  required fields and takes the optional ones by method.
- Optional filters go in a `...Params` with `Default`:
  `SearchCustomersParams::default().email("...")`.
- A field the provider did not document stays in the answer's `extra`.

!!! danger "There is no test host"
    Test and production share one URL. What separates a test charge from a real
    one is **which token** you send. A production token moves real money.

## 2. Retrying without charging twice

`HttpClient` tries again after a `429`, `500`, `502`, `503`, `504`, a failed
connection or a read timeout, but only when repeating changes nothing:

- reads, deletes and changes of state, such as `update_store`;
- the writes with `x_idempotency_key`: `create_advanced_payment` and the ones of
  `orders`.

In an operation with a key, every retry carries **the same key**, and the
provider answers the first result. Store the key with your order: if the
process dies and you try again with another one, that is two charges.

Everything else goes out **once**, whatever the `RetryPolicy`: `create_payout`,
`create_point_payment_intent`, `create_point_refund_intent`,
`create_disbursement_refund`, `process_transaction_intent`, `create_preference`
and every creation without a key. So does `update_subscription`: it may carry a
card token, which works only once.

!!! danger "Without a key, repeating is up to you"
    A timeout on `create_payout` does not say whether the money left.

After a timeout or a `5xx`, look the operation up before sending it again.

The error is `PaymentClientError`. Neither its `Display` nor its `Debug` shows
the answer's body; read it from `error.response()`.

!!! note "What `Debug` hides"
    Tokens, card data (number, CVV, expiry, first and last digits, holder),
    personal data (name, document, email, phone, address) and free-form objects
    (`metadata`, `data`) print as `***`. The `...Params` print only the names of
    the arguments used. Serializing a type with `serde` shows everything: keep
    that out of the log.

## 3. Money: Mercado Pago speaks reais

The rest of the SDK uses integer cents. Convert at the boundary:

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

`to_cents` never rounds. A fraction of a cent or a negative amount is an error:
the field is not what you think it is.

!!! warning "OpenPix is the opposite"
    There the amount comes in cents. Mixing the two charges a hundred times the
    wrong price.

## 4. Receiving the webhook

The extractor checks the signature before your handler:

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
let digest = sign_manifest("secret", ids, &timestamp).unwrap();
let request = Request::post("/webhooks/mercado-pago?data.id=ORD01M7B5&type=order")
    .header("x-request-id", "req-1")
    .header("x-signature", format!("ts={timestamp},v1={digest}"))
    .body(Body::empty())
    .unwrap();
assert_eq!(router("secret").oneshot(request).await.unwrap().status(), 200);

let forged = Request::post("/webhooks/mercado-pago?data.id=ORD01M7B5&type=order")
    .body(Body::empty())
    .unwrap();
assert_eq!(router("secret").oneshot(forged).await.unwrap().status(), 401);
# });
```

In your own test, `sign_manifest` builds the signature as above.

!!! danger "The body is not signed"
    The signature covers `data.id` (from the query), `x-request-id` and `ts`.
    The body and the topic ride along: whoever captures a delivery can change
    them. **Read the resource again from the API by `data_id`** before
    releasing an order.

## 5. What is refused

Every refusal is a `401` with the same message, without saying which part
failed:

- no `x-signature`, or a malformed one;
- a `ts` that is not all digits, or more than 5 minutes from the clock;
- a `data.id` or `x-request-id` other than the signed one, or absent when the
  signature covered it;
- only hash versions you do not accept (the default is `v1`).

!!! warning "An empty secret refuses everything"
    With `MERCADOPAGO_WEBHOOK_SECRET` empty, the service boots and every
    delivery gets a `401`. If no notification gets through, check the secret
    first.

!!! warning "QR Code is not signed"
    Those notifications carry no signature and never pass here. Protect them
    some other way.

`tolerance_seconds: None` turns the window off. Do not do it in production: a
captured delivery would be valid forever.

## 6. What reaches the handler

| Field | What it is |
| --- | --- |
| `data_id` | The id as it came in the query. For an order it is uppercase, and that is how the API finds it. |
| `topic`, `event` | The `type` of the body or, without one, of the query. For a new topic, `event` is `Unknown`. |
| `payload` | The decoded body; empty when it is not a JSON object. |
| `body` | The original bytes. |

## 7. Simulating a delivery

With the `cli` and `mercado-pago` features, `tempest` signs a delivery and
posts it to your local service:

```bash
export MERCADOPAGO_WEBHOOK_SECRET=local-secret
tempest mercado-pago simulate-webhook --order-id ORD01M7B5 --action order.processed
```

```text
POST http://127.0.0.1:8000/webhooks/mercado-pago?data.id=ORD01M7B5&type=order
action: order.processed
HTTP 200
{"reread":"ORD01M7B5"}
```

- `--order-json order.json` sends a whole order; `--url` changes the route.
- `--fake-api` and `--transition pay` move the order in a simulated API before
  the delivery.
  [`tempest mercado-pago fake-api`](mercado-pago-adapter.md#more-than-one-process)
  serves it.
- It exits with `1` when the route does not answer `2xx`, and with `2` on a
  usage error.

There is no `--secret`: a value typed on the command line stays in the history
and in `ps`. Use the variable (`--secret-env` renames it) or `--secret-file`.

## What differs from Python

- `make_mercado_pago_webhook_dependency` became
  `MercadoPagoWebhookVerification` plus the extractor.
- A `data.id` with `;` or a non-ASCII letter is refused. In Python, a captured
  signature validates an id nobody signed.
- A secret of only whitespace is refused like the empty one.
- A `ts` such as `²`, or thousands of digits long, is refused. Python raises,
  when the signature matches.
- `to_cents` does not round, not even past the 28th digit.
- Eleven routes go out with `//` in Python, and `httpx` drops the first
  segment: `cancel_payout_transaction` calls `/payouts/...`, without `/v1`.
  Here the route is the documented one.
- Python sends every call up to three times, `create_payout` included. Here,
  what could be applied twice goes out once. A connection cut without an answer
  is never retried.
- In `simulate-webhook`, a secret of only whitespace is a usage error, and the
  order id is escaped in the `--fake-api` route.

## Recap

- Store the idempotency key with the order. Without a key the write goes
  out once, and repeating is up to you.
- Cents inside your code; reais only at the boundary.
- The extractor verifies; you read the resource again by `data_id`.
- The `data.id` is signed in lowercase. The SDK handles it; do not change the
  case.
- There is no test environment, only a test token.
