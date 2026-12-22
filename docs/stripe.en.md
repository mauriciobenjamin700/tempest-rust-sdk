# Stripe: card, subscriptions and Checkout

`tempest_rust_sdk::integrations::payment::stripe` is the port of
`tempest_fastapi_sdk.integrations.payment.stripe` 1.0.0: a client, money in
any currency and a verified webhook.

```toml
[dependencies]
tempest-rust-sdk = { version = "0.2", features = ["http", "api"] }
```

The client needs `http`; the webhook extractor needs `api` too.

!!! info "When to use it"
    International cards, subscriptions or hosted Checkout. For Pix, use the
    [Payments](payment.md) contract.

## 1. Charge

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

The SDK already did three things for you:

- the body went out **form-encoded** (`metadata[order_id]=1042`), because
  Stripe takes no JSON on writes;
- `Stripe-Version` pinned the API version;
- every write carried an `Idempotency-Key`.

!!! danger "`client_secret` is a credential"
    It authorizes confirming **that** payment. It goes in the answer to the
    order's owner and nowhere else. The SDK's `Debug` hides it; your logs must
    too.

## 2. Idempotency: pass your own key

With `None`, the SDK generates one key per call. That covers the automatic
retries of **that** call. If your handler runs again (a double click, a queue
redelivery), the key is another one and the charge repeats.

Pass a key of yours, such as the order id. Stripe answers the first response
again.

## 3. Money

Stripe charges an integer whose scale depends on the currency. For the yen,
the smallest unit **is** the unit:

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

`to_minor_units` takes text, an integer or a `Decimal`. A float does not
compile.

!!! warning "Never divide by 100 yourself"
    It works in BRL. In JPY it is off by a factor of a hundred, and no test in
    BRL catches it.

## 4. Webhook

Stripe signs `"{t}.{body}"`, not the body alone. The extractor checks the
signature and the 5-minute window before your handler:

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

- Missing, invalid or old signature: **401**, without reaching the handler.
- Blank secret: an error at startup, not in production.
- An event this version does not know: `event` is `None` and `event_type`
  keeps the name.

!!! tip "The same delivery arrives more than once"
    Stripe repeats it until it gets a 2xx. Store `event_id` under a unique
    index before acting.

In a test, `sign_payload(body, secret, timestamp)` builds the header.

## 5. Read, list, expand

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

A field the SDK does not name stays in `extra`. A resource it does not bring
is one line:
`StripeResource::<StripeObject>::new(&stripe, "disputes", Some("dispute"))`.
An action outside the five verbs, such as a capture, goes through
`stripe.request(...)`.

## 6. Errors

| `StripeClientError` | When |
| --- | --- |
| `Api` | Stripe refused. `code`, `decline_code` and `request_id` come ready. |
| `Http` | No answer. The charge may exist: repeat with the **same** key. |
| `ObjectMismatch` | Another kind of object came back. |
| `Invalid` | The id would change the URL path. Nothing was sent. |
| `Decode` | The object does not have the expected shape. |

## What differs from Python

- An expandable field is a `StripeExpandable`: id or object. In Python, the
  `expand` of this page fails to validate.
- A `null` text or map reads as empty instead of failing the read.
- The Ugandan shilling (`ugx`) has two decimals, as Stripe asks. Python
  charges a hundredth.
- `make_stripe_webhook_dependency` became `StripeWebhookVerification` plus the
  extractor.

## Recap

- Amounts go through `to_minor_units`, always.
- The idempotency key is yours, not random.
- The extractor verifies; you deduplicate on `event_id`.
- `client_secret` does not go to a log.
