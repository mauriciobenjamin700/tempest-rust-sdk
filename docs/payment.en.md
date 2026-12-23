# Payments: Pix and card

`tempest_rust_sdk::integrations::payment` is the port of
`tempest_fastapi_sdk.integrations.payment` 1.0.0: one contract to charge,
refund and transfer, whatever the provider.

```toml
[dependencies]
tempest-rust-sdk = { version = "0.3", features = ["api"] }
```

The contract is in every build. Each provider comes with its own feature.
OpenPix's is [`OpenPixPixProvider`](openpix.md#5-charge-through-the-common-contract); in tests,
use [`FakePixProvider`](testing-fakes.md#payments).

Your service depends on `PixProvider` and gets a `PixCharge` back. The
provider's JSON never reaches your business rules, so changing providers does
not touch them.

!!! tip "Money is an integer"
    Every amount is an `i64` in **cents**. R$ 19.90 is `1_990`. A float does
    not even compile.

## 1. Charge

```rust
use tempest_rust_sdk::integrations::payment::{
    PaymentError, PixCharge, PixChargeRequest, PixProvider,
};
use tempest_rust_sdk::schemas::ValidateError;

async fn open_charge(
    provider: &dyn PixProvider,
    request: &PixChargeRequest,
) -> Result<PixCharge, PaymentError> {
    provider.create_pix_charge(request).await
}

let mut request = PixChargeRequest::new(1_990, "order-1042")?;
request.description = Some("Order 1042".to_owned());

assert!(PixChargeRequest::new(0, "order-1042").is_err());
# let _ = open_charge;
# Ok::<(), ValidateError>(())
```

`reference` is **your** identifier and the idempotency key: repeating the
create with the same reference answers the charge that already exists.

Store `charge.provider` **and** `charge.provider_charge_id` with the order, in
the same row. You need both to read the charge later.

`status` is the closed vocabulary (`PaymentStatusEnum`). The provider's own
word stays in `provider_status`, for logs and support.

## 2. Confirm before releasing

A webhook is a **notice**, not an authorization. What authorizes the delivery
is the provider answering, now, that the charge you stored is paid, for that
order, in that amount:

```rust
use tempest_rust_sdk::integrations::payment::{
    PaymentError, PixConfirmationOutcomeEnum, PixProvider, confirm_pix_payment,
};

async fn settle(provider: &dyn PixProvider, stored_charge_id: &str) -> Result<bool, PaymentError> {
    let confirmation = confirm_pix_payment(provider, stored_charge_id, "order-1042", 1_990).await?;
    match confirmation.outcome {
        PixConfirmationOutcomeEnum::Paid => Ok(true),
        PixConfirmationOutcomeEnum::NotPaid => Ok(false),
        other => {
            eprintln!("order needs a review: {other}");
            Ok(false)
        }
    }
}
# let _ = settle;
```

| Outcome | What it means |
| --- | --- |
| `Paid` | The only answer that releases the order. |
| `ReferenceMismatch` | The charge belongs to another order. |
| `NotPaid` | The provider does not say it is paid. |
| `AmountMismatch` | Paid, but another amount. |

!!! warning "Release only once"
    Nothing is written here. The same notice arrives more than once: release
    the order with `wallet::claim_once`, in the same transaction.

A provider failure surfaces as `PaymentError`. An unanswered question is not
a "no".

## 3. Refund

A refund has its own reference, and that is the idempotency key. If the answer
was lost to a timeout, repeat with the **same** reference: you get the refund
that already exists, and the money does not leave twice.

```rust
use tempest_rust_sdk::integrations::payment::{PaymentError, PixRefund, PixRefundProvider};

async fn refund(provider: &dyn PixRefundProvider, charge_id: &str) -> Result<PixRefund, PaymentError> {
    provider
        .refund_pix_charge(charge_id, Some(500), "ticket-42-refund")
        .await
}
# let _ = refund;
```

`None` as the amount refunds what is left. Refusals are ready answers:

| Error | HTTP | Code |
| --- | --- | --- |
| `RefundExceedsBalance` | 409 | `PIX_REFUND_EXCEEDS_BALANCE` |
| `RefundReferenceConflict` | 409 | `PIX_REFUND_REFERENCE_CONFLICT` |

`PaymentError` implements `IntoResponse`: in a handler, `?` is enough.
Everything else becomes a logged 500, without the body the provider sent.

## 4. Move to another provider gradually

`PixProviderRouter` sends a slice of the **new** charges to the candidate.
Existing ones stay where they were created:

```rust
use std::sync::Arc;

use tempest_rust_sdk::integrations::payment::{
    PixProvider, PixProviderRouter, PixProviderRouterConfigError, PixProviderRouterOptions,
};

fn rollout(
    current: Arc<dyn PixProvider>,
    next: Arc<dyn PixProvider>,
) -> Result<PixProviderRouter, PixProviderRouterConfigError> {
    let candidate: String = next.provider_name().to_owned();
    let primary: String = current.provider_name().to_owned();
    PixProviderRouter::new(
        [current, next],
        &primary,
        PixProviderRouterOptions {
            candidate: Some(candidate),
            candidate_percent: 10,
        },
    )
}
# let _ = rollout;
assert!(PixProviderRouter::bucket("order-1042") < 100);
```

The slice comes from a hash of the reference: the same in every process, and
the same as the Python SDK. Raising the percentage only adds orders to the
candidate. Going back to `0` is the kill switch. To change the percentage,
build another router over the same providers.

Reads, cancels and refunds take the provider name you stored:
`router.get_pix_charge(&order.provider, &order.charge_id)`.

!!! warning "Do not drop the old provider too early"
    While it still has open charges, it stays registered. Otherwise the read
    answers `UnknownProvider`.

## 5. Card

`CardProvider` charges a **token** produced in the browser or app. The card
number never goes through your service, and the token does not show in
`Debug`:

```rust
use tempest_rust_sdk::integrations::payment::CardChargeRequest;
use tempest_rust_sdk::schemas::ValidateError;

let mut request = CardChargeRequest::new(1_990, "order-1042", "tok_123", "visa")?;
request.installments = 3;
request.capture = false;

assert!(!format!("{request:?}").contains("tok_123"));
# Ok::<(), ValidateError>(())
```

`capture = false` only holds the amount. Later, `capture_card_charge` charges
it and `cancel_card_charge` releases the hold.

A declined card is **not an error**: it is a `CardCharge` with status `Failed`
and the reason in `status_detail`.

## Writing a provider

Implement `PixProvider`. One that refunds also implements `PixRefundProvider`
and answers `Some(self)` from `refund_provider`. One that receives webhooks
implements `PixWebhookProvider`, whose `Event` is the type the provider's
verifier produces: an unverified body does not compile.

## What differs from Python

- `PixChargeRequest::new` returns the validation error instead of raising.
- The router's percentage does not change after it is built.
- Errors are a single `PaymentError`; the router's `KeyError` is
  `UnknownProvider` and its `TypeError` is `CannotRefund`.
- For international cards, see the [Stripe](stripe.md) page; the client, money
  and webhook of OpenPix are in [OpenPix](openpix.md) and Mercado Pago's in
  [Mercado Pago](mercado-pago.md).
- The ready adapters: [OpenPix](openpix.md) and
  [Mercado Pago](mercado-pago-adapter.md).

## Recap

- Cents in `i64`, always.
- Store the provider and the charge id together.
- The webhook notifies; `confirm_pix_payment` authorizes.
- A refund repeated with the same reference does not pay twice.
