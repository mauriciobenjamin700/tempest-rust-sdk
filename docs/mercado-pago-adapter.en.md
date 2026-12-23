# Mercado Pago: Pix and cards through the contract

The adapters plug Mercado Pago into the [payment contract](payment.md): your
code charges with `PixProvider` and `CardProvider` and knows nothing of the
Orders API. In development the same adapters run over a simulator in memory.

```toml
[dependencies]
tempest-rust-sdk = { version = "0.3", features = ["mercado-pago", "api"] }

[features]
simulate = ["tempest-rust-sdk/testing"]
```

`api` mounts the webhook route. `testing` brings the simulator: keep it behind
a feature of your own, like `simulate` above, and the production build does not
even compile it. In development, `cargo run --features simulate`.

## 1. A whole payment, without a Mercado Pago account

```rust
use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::http::Request;
use tempest_rust_sdk::integrations::payment::adapters::{
    MercadoPagoOrderDelivery, MercadoPagoPixProvider, MercadoPagoProviderForOptions,
    MercadoPagoRouterOptions, MercadoPagoSimulationSource, make_mercado_pago_router,
    mercado_pago_provider_for,
};
use tempest_rust_sdk::integrations::payment::{
    PaymentStatusEnum, PixChargeRequest, PixConfirmationOutcomeEnum, PixPayer, PixProvider,
    confirm_pix_payment,
};
use tempest_rust_sdk::settings::{
    AppEnvironment, BaseAppSettings, MercadoPagoSettings, SettingsSources,
};
use tower::ServiceExt;

# tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(async {
let settings = MercadoPagoSettings::load_from(
    SettingsSources::new().with_env("MERCADOPAGO_WEBHOOK_SECRET", "local-secret"),
)
.unwrap();
let environment = Some(AppEnvironment::Development);

let provider: MercadoPagoPixProvider = mercado_pago_provider_for(
    Some(&settings),
    MercadoPagoProviderForOptions {
        simulate: true,
        environment,
        ..MercadoPagoProviderForOptions::default()
    },
)
.unwrap();

let app: Router = make_mercado_pago_router(
    Arc::new(provider.clone()),
    Arc::new(|delivery: MercadoPagoOrderDelivery| {
        Box::pin(async move {
            println!("{:?}", delivery.order_status());
            Ok(())
        })
    }),
    MercadoPagoRouterOptions {
        settings: Some(settings),
        environment,
        simulation: Some(MercadoPagoSimulationSource::Provider),
        ..MercadoPagoRouterOptions::default()
    },
)
.unwrap();

let mut request = PixChargeRequest::new(1990, "order-1").unwrap();
request.payer = Some(PixPayer {
    email: Some("buyer@example.com".to_owned()),
    ..PixPayer::default()
});
let charge = provider.create_pix_charge(&request).await.unwrap();
assert_eq!(charge.status, PaymentStatusEnum::Pending);

let pay = Request::post("/dev/mercado-pago/orders/order-1/pay")
    .body(Body::empty())
    .unwrap();
assert_eq!(app.oneshot(pay).await.unwrap().status(), 200);

let id = &charge.provider_charge_id;
let paid = confirm_pix_payment(&provider, id, "order-1", 1990).await.unwrap();
assert_eq!(paid.outcome, PixConfirmationOutcomeEnum::Paid);
# });
```

The `POST .../pay` moves the order in the simulator, signs the notification and
delivers it to your `/webhooks/mercado-pago` route, which checks the signature
and reads the order again. It is the production path, minus Mercado Pago.

In production, drop `simulate` and `simulation` (with
`#[cfg(feature = "simulate")]`, in the same function). The rest does not change:

```rust
use tempest_rust_sdk::integrations::payment::adapters::{
    MercadoPagoCardProvider, MercadoPagoPixProvider, MercadoPagoProviderForOptions,
    mercado_pago_provider_for,
};
use tempest_rust_sdk::settings::{BaseAppSettings, MercadoPagoSettings, SettingsSources};

let settings = MercadoPagoSettings::load_from(
    SettingsSources::new().with_env("MERCADOPAGO_ACCESS_TOKEN", "TEST-token"),
)
.unwrap();
let options = MercadoPagoProviderForOptions::default;
let pix: MercadoPagoPixProvider = mercado_pago_provider_for(Some(&settings), options()).unwrap();
let card: MercadoPagoCardProvider = mercado_pago_provider_for(Some(&settings), options()).unwrap();
# let _ = (pix, card);
```

Without `settings` (`None`), the `MERCADOPAGO_*` variables come from the
environment and `.env`.

## 2. A refusal is not a doubt

Every call that moves money ends in one of these ways:

| Result | What happened | What to do |
| --- | --- | --- |
| `Ok` | The answer was read. | Follow the `status`. |
| `PaymentError::Status` | The provider refused. Nothing changed. | Show the error. |
| `PaymentError::Failed` | **Nobody knows.** | Read the order before acting. |

`Failed` covers a timeout, a lost connection, an unreadable `2xx`, `408`,
`425`, `429`, `5xx` and a `409` that does not say it refused. It also covers an
operation that was done but could not be read back.

!!! warning "Creating a Pix is different"
    The key of a create comes from the `reference`, so repeating the same
    charge is safe. That is why the adapter hands the `Status` over as it came,
    even for a `5xx`.

- **Same reference, another amount**: `409`. Mercado Pago ties the key to the
  whole body: amount, payer, description and expiry.
- **No payer email**: `400`.
- **A state the SDK does not know**: `Unknown`, never `Paid`. A Pix paid with
  less than the order asks is `Unknown` too.

## 3. Refunding a Pix

```rust
use tempest_rust_sdk::integrations::payment::{PaymentError, PixRefund, PixRefundProvider};

async fn refund_ticket(
    provider: &dyn PixRefundProvider,
    charge_id: &str,
) -> Result<Option<PixRefund>, PaymentError> {
    match provider.refund_pix_charge(charge_id, Some(500), "ticket-7").await {
        Ok(refund) => Ok(Some(refund)),
        Err(PaymentError::RefundExceedsBalance(_)) => Ok(None),
        Err(error) => Err(error),
    }
}
# let _ = refund_ticket;
```

- The key comes from the order and the refund reference. After a `Failed`,
  repeat with **the same reference and the same amount**: the provider hands
  back the first refund.
- The same reference with another amount is `RefundReferenceConflict`. `None`
  and the exact amount left are different bodies, so they conflict as well.
- Whitespace around the reference does not count, and a blank one is refused.

## 4. Cards

`MercadoPagoCardProvider` charges, captures, cancels and refunds. A declined
card is a `CardCharge` with status `Failed`, not an error.

!!! danger "Every call is a charge"
    A declined card is tried again with another token, so the key is new on
    every `create_card_charge` and every `refund_card_charge`. After a
    `Failed`, look the order up before repeating, or give your own key in
    `MercadoPagoProviderOptions::idempotency_key`.

## 5. The webhook route

`make_mercado_pago_router` mounts `POST /webhooks/mercado-pago`. The handler
gets the verified notification and the order as the API answers it **now**.

- `delivery.order` is `None` when the notification is not about an order, or
  when the API answers `404`, as in the test of the Mercado Pago dashboard.
- Returning `Err` makes Mercado Pago deliver again. The same delivery may
  arrive more than once.
- `parse_webhook` turns the delivery into a `PixPaymentEvent`; for cards, use
  `MercadoPagoCardProvider::charge_from_delivery`.
- `withdraw` also mounts the wallet's withdrawal route (`db` feature).

## 6. Simulating in development

| Route | What it does |
| --- | --- |
| `GET /dev/mercado-pago/orders` | Lists the orders. |
| `GET /dev/mercado-pago/orders/{id}` | One order, by its id or your reference. |
| `POST /dev/mercado-pago/orders/{id}/{move}` | `pay`, `expire`, `fail`, `cancel`, `capture` or `refund`. |

`?amount_cents=500` refunds a part.

!!! danger "These routes mark orders paid"
    Never let them reach production. Two locks take care of it.

1. **Compilation.** Without the `testing` feature none of this exists. Do
   not turn it on in the production build.
2. **`ENV`.** Only `development` and `test` pass. No `ENV` is production.

Pass the `env` of your `EnvironmentSettings` in `environment`. If the
process has an `ENV` variable, it has to be `development` or `test` too:
one of the two saying production is enough for the build to fail.

Only `settings` given, without `environment`? Then only the variable of the
process counts. With neither, the SDK reads `.env` as well.

### More than one process

The simulator in memory lives in one process. With a separate worker, serve the
simulated API and point everyone at it:

```bash
tempest mercado-pago fake-api --port 8090 --state-file orders.db
export MERCADOPAGO_BASE_URL=http://127.0.0.1:8090
```

The command needs the `cli`, `mercado-pago`, `api` and `testing` features.
`--state-file` keeps the orders across restarts, in the same format as
Python's. In the service, use
`MercadoPagoSimulationSource::Backend(Arc::new(RemoteMercadoPagoSimulation::new(url, None)?))`.

### Buttons in the panel

With `admin`, `mercado_pago_simulation_actions::<Entity>` returns the actions
"Simular pagamento", "Simular expiração" and "Simular estorno" for the
`AdminModel` of your charges. They need a `MercadoPagoSimulator` with a
`target`.

!!! warning "One connection is not enough"
    The action delivers the webhook while the panel's transaction is open. In a
    pool of one connection, your route waits for it until the pool gives up.
    Use at least two.

## Different from Python

- The simulator requires the `testing` feature. In Python, only `ENV`.
- An `ENV` in the process other than `development` and `test` always refuses,
  even when `environment` says otherwise.
- `408`, `425`, `429`, `5xx` and a `409` without a clear refusal are `Failed`
  for refunds, captures and card charges. In Python they look like a refusal,
  and a refund above the balance becomes "exceeds the balance" even when the
  status was `503`.
- Failing to read the order back after the operation is `Failed`.
- A Pix paid with less than the order asks is `Unknown`. In Python it is paid.
- A refund reference with whitespace around it uses the key of the clean one.
  In Python, repeating with the reference it returns refunds twice.
- A card refund of zero or less is refused before anything is sent.
- In-process delivery goes to a `Router` you pass.
- `tags`, `include_in_schema` and `docs_locale` do not exist.

## Recap

- `mercado_pago_provider_for` builds the adapter; `simulate` only swaps the
  transport.
- `Status` is a refusal. `Failed` is a doubt: read before repeating.
- The webhook warns; the order read again decides.
- Without `testing`, or with a production `ENV`, there is no simulation.
