# OpenPix: Pix charges, refunds and webhooks

`tempest_rust_sdk::integrations::payment::openpix` is the port of
`tempest_fastapi_sdk.integrations.payment.openpix` 1.0.0: the whole OpenPix (Woovi) API
client, money in cents and the verified webhook.

```toml
[dependencies]
tempest-rust-sdk = { version = "0.3", features = ["openpix", "api", "settings"] }
```

The `openpix` feature brings the client and turns `http` on. The webhook extractor also
needs `api`; `OpenPixSettings` needs `settings`.

## 1. Build the client

`OpenPixSettings` reads `OPENPIX_APP_ID` and `OPENPIX_ENVIRONMENT`. The default
environment is `sandbox`: charging real money by accident is worse than failing in a test.

```rust
use tempest_rust_sdk::http_client::HttpClient;
use tempest_rust_sdk::integrations::payment::openpix::{OpenPixClient, OpenPixEnvironmentEnum};
use tempest_rust_sdk::settings::{BaseAppSettings, OpenPixSettings, SettingsSources};

let settings = OpenPixSettings::load_from(
    SettingsSources::new().with_env("OPENPIX_APP_ID", "test-app-id"),
)
.unwrap();
assert_eq!(settings.openpix_environment, OpenPixEnvironmentEnum::Sandbox);

let http = HttpClient::new(settings.openpix_kwargs().into()).unwrap();
let openpix = OpenPixClient::new(http);
# let _ = openpix;
```

## 2. Charge

The constructor takes only what the API requires; the rest is one method per field. With
`return_existing`, repeating the call answers the charge that already exists for the same
`correlationID`.

```rust
use tempest_rust_sdk::integrations::payment::PaymentClientError;
use tempest_rust_sdk::integrations::payment::openpix::{
    ChargePayload, CreateChargeParams, OpenPixClient, reais_to_cents,
};

async fn charge(openpix: &OpenPixClient) -> Result<Option<String>, PaymentClientError> {
    let cents: i64 = reais_to_cents("19.90").unwrap();
    let payload = ChargePayload::new("order-1042", cents).comment("Order 1042");
    let mut params = CreateChargeParams::default();
    params.return_existing = Some(true);
    let created = openpix.create_charge(&params, &payload).await?;
    Ok(created.br_code)
}
# let _ = charge;
```

Every amount in the API is a whole number of **cents**. `reais_to_cents` converts from
reais; `to_cents` reads a `value` that is already in cents, from raw JSON.

```rust
use serde_json::json;
use tempest_rust_sdk::integrations::payment::openpix::{cents_to_reais, reais_to_cents, to_cents};

assert_eq!(reais_to_cents("19.90"), Ok(1990));
assert_eq!(to_cents(&json!(1990.0)), Ok(1990));
assert!(to_cents(19.9).is_err());
assert_eq!(cents_to_reais(1990).unwrap().to_string(), "19.90");
```

## 3. Handle the error

`PaymentClientError` tells whether trying again is safe:

| Variant | What happened |
| --- | --- |
| `InvalidPathSegment`, `InvalidBody` | nothing was sent |
| `Status` | OpenPix answered outside `2xx`; a `4xx` is a refusal |
| `Http` | there was no answer; the call **may have been applied** |
| `UnexpectedBody` | OpenPix answered `2xx`, but the body is not the documented one |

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

The status and the body are in `error.status()` and `error.response()`. Neither the error
text nor `Debug` carries the body, the URL or the AppID.

!!! warning "No answer is not a refusal"
    After a timeout or an `UnexpectedBody`, look the operation up before repeating it.
    Repeating blindly charges, refunds or pays twice.

### What the client repeats by itself

`HttpClient` tries again after a timeout or a `503`, but only when repeating changes nothing:

- reads, deletions, state changes and what OpenPix documents as idempotent;
- `create_charge` and `create_anticipation_beneficiary`, only with `return_existing` set to
  `true`;
- `create_stablecoin_deposit` and `create_stablecoin_payout`, only with a `correlationId`, and
  `upload_file`, only with a `correlationID`.

Everything else goes out **once**, whatever the `RetryPolicy`: `create_payment`,
`refund_charge`, `create_transfer`, withdrawals and every creation without a key. Having a
`correlationID` is not enough: OpenPix does not document that it refuses a payment or a refund
with the same one. To repeat a refund, read `list_charge_refunds` first.

## 4. Receive the webhook

OpenPix signs the body with RSA. The `OpenPixWebhookEvent` extractor checks the signature
and answers `401` when it does not match.

```rust
use axum::routing::post;
use axum::{Extension, Router};
use tempest_rust_sdk::integrations::payment::openpix::{
    OpenPixEventEnum, OpenPixWebhookEvent, OpenPixWebhookVerification,
    OpenPixWebhookVerifierOptions, webhook_verifier,
};

async fn webhook(event: OpenPixWebhookEvent) -> &'static str {
    match event.event {
        Some(OpenPixEventEnum::ChargeCompleted) => "read the charge again",
        _ => "ignored",
    }
}

let verifier = webhook_verifier(OpenPixWebhookVerifierOptions::default()).unwrap();
let app: Router = Router::new().route(
    "/webhooks/openpix",
    post(webhook).layer(Extension(OpenPixWebhookVerification::new(verifier))),
);
# let _ = app;
```

An event this release does not know arrives with `event` as `None` and its name in
`event_name`.

!!! danger "Read the charge again before releasing the order"
    OpenPix's public key is RSA-1024, below the recommended 2048 bits. Treat the signature
    as a hint of origin and confirm the payment with `get_charge`.

If OpenPix rotates the key, pass the new one in `public_key_pem`. `decode_public_key`
converts the base64 text it publishes. A key that is not RSA fails when the verifier is
built, not at the first delivery.

## Different from Python

- Optional arguments go in one struct per operation (`CreateChargeParams`).
- `get_receipt` works. In Python 1.0.0 its path starts with two slashes and loses the
  first segment.
- Dates and times are always UTC (`DateTime<Utc>`).
- `upload_file` takes a `FilePart`, with a name and a type; Python sends everything as
  `application/octet-stream`.
- An `event` that is `null` becomes `""`, not the text `"None"`.
- `serde_json` does not read a body with half an emoji (a lone `"\ud83d"`): `payload` is
  empty and `body` has the bytes.
- Python sends every call up to three times, `create_payment` included. Here, what could be
  applied twice goes out once. A dropped connection is never retried.
- `Debug` hides credentials, personal data, accounts, Pix keys, payment codes and free text.
  The one of a `...Params` shows only the names of the arguments that were set.

## Recap

- `OpenPixSettings` and `OpenPixClient` talk to the right environment.
- Money is an `i64` in cents.
- `Http` and `UnexpectedBody` call for a lookup before repeating.
- `OpenPixWebhookEvent` only exists once the signature was checked; read the charge again
  anyway.
