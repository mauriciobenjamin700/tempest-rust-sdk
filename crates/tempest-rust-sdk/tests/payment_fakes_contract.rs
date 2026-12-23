//! Contract of the payment fakes with the Python SDK, recorded by
//! `scripts/python_payment_fakes_fixtures.py`: the same steps give the same
//! answers, the same log and the same state.
#![cfg(feature = "testing")]

use serde::Serialize;
use serde_json::{Value, json};
use tempest_rust_sdk::Schema;
use tempest_rust_sdk::integrations::payment::{
    CardChargeRequest, CardProvider, PaymentError, PaymentStatusEnum, PayoutError, PayoutProvider,
    PayoutRequest, PayoutStatusEnum, PixChargeRequest, PixProvider, PixRefundProvider,
    PixWebhookProvider,
};
use tempest_rust_sdk::testing::fakes::{
    FakeCardProvider, FakePayoutProvider, FakePixProvider, FakePixWebhookEvent,
};

fn fixtures() -> Value {
    serde_json::from_str(include_str!("fixtures/payment_fakes.json")).expect("fixture")
}

fn text(value: &Value) -> &str {
    value.as_str().expect("string")
}

fn status(value: &Value) -> PaymentStatusEnum {
    PaymentStatusEnum::from_value(text(value)).expect("a status")
}

fn queued(value: &Value) -> PaymentError {
    PaymentError::Failed(text(value).into())
}

fn answer(result: Result<impl Serialize, PaymentError>) -> Value {
    let error: PaymentError = match result {
        Ok(value) => return json!({"ok": value}),
        Err(error) => error,
    };
    let error: Value = match error {
        PaymentError::Invalid(message) => json!({"value_error": message}),
        PaymentError::Status { status: 404, .. } => json!({"unknown": true}),
        PaymentError::RefundExceedsBalance(error) => {
            json!({"exceeds": [error.charge_id, error.requested_cents, error.refundable_cents]})
        }
        PaymentError::RefundReferenceConflict(error) => {
            json!({"conflict": [error.charge_id, error.refund_reference]})
        }
        PaymentError::Failed(error) => json!({"queued": error.to_string()}),
        other => panic!("unexpected {other:?}"),
    };
    json!({"error": error})
}

fn done(action: impl FnOnce()) -> Value {
    action();
    json!({"ok": null})
}

#[tokio::test]
async fn the_pix_fake_matches_python() {
    let fake: FakePixProvider = FakePixProvider::new("openpix");
    for step in fixtures()["pix"].as_array().expect("steps") {
        let args: &Value = &step["args"];
        let result: Value = match text(&step["op"]) {
            "create" => {
                let request = PixChargeRequest::model_validate(&args[0]).expect("an order");
                answer(fake.create_pix_charge(&request).await)
            }
            "get" => answer(fake.get_pix_charge(text(&args[0])).await),
            "cancel" => answer(fake.cancel_pix_charge(text(&args[0])).await),
            "refund" => answer(
                fake.refund_pix_charge(text(&args[0]), args[1].as_i64(), text(&args[2]))
                    .await,
            ),
            "refunded" => answer(fake.get_refunded_cents(text(&args[0])).await),
            "advance" => answer(fake.advance(text(&args[0]), status(&args[1]))),
            "webhook" => answer(fake.parse_webhook(&FakePixWebhookEvent {
                charge_id: text(&args[0]).to_owned(),
                status: status(&args[1]),
            })),
            "fail_next" => done(|| fake.fail_next(queued(&args[0]))),
            "fail_after_next_refund" => done(|| fake.fail_after_next_refund(queued(&args[0]))),
            "charges" => json!({"ok": fake.charges()}),
            "refunds" => json!({"ok": fake.refunds()}),
            "calls" => json!({"ok": fake.calls()}),
            other => panic!("unexpected {other}"),
        };
        assert_eq!(result, step["result"], "{step}");
    }
}

#[tokio::test]
async fn the_card_fake_matches_python() {
    let fake: FakeCardProvider = FakeCardProvider::default();
    for step in fixtures()["card"].as_array().expect("steps") {
        let args: &Value = &step["args"];
        let result: Value = match text(&step["op"]) {
            "create" => {
                let request = CardChargeRequest::model_validate(&args[0]).expect("a charge");
                answer(fake.create_card_charge(&request).await)
            }
            "get" => answer(fake.get_card_charge(text(&args[0])).await),
            "capture" => answer(fake.capture_card_charge(text(&args[0])).await),
            "cancel" => answer(fake.cancel_card_charge(text(&args[0])).await),
            "refund" => answer(
                fake.refund_card_charge(text(&args[0]), args[1].as_i64())
                    .await,
            ),
            "decline" => {
                let reason: &str = args[0]
                    .as_str()
                    .unwrap_or(FakeCardProvider::DEFAULT_DECLINE);
                done(|| fake.decline_next(reason))
            }
            "fail_next" => done(|| fake.fail_next(queued(&args[0]))),
            "advance" => answer(fake.advance(text(&args[0]), status(&args[1]), args[2].as_str())),
            "charges" => json!({"ok": fake.charges()}),
            "calls" => json!({"ok": fake.calls()}),
            other => panic!("unexpected {other}"),
        };
        assert_eq!(result, step["result"], "{step}");
    }
}

#[tokio::test]
async fn the_payout_fake_matches_python() {
    for status in PayoutStatusEnum::MEMBERS {
        let fake: FakePayoutProvider = FakePayoutProvider::new(*status);
        for step in fixtures()["payout"][status.value()]
            .as_array()
            .expect("steps")
        {
            let args: &Value = &step["args"];
            let result: Value = match text(&step["op"]) {
                "transfer" => {
                    let request = PayoutRequest::model_validate(&args[0]).expect("a payout");
                    match fake.transfer_to_pix_key(&request).await {
                        Ok(result) => json!({"ok": result}),
                        Err(PayoutError::Failed(error)) => {
                            json!({"error": {"queued": error.to_string()}})
                        }
                        Err(other) => panic!("unexpected {other:?}"),
                    }
                }
                "fail_next" => done(|| fake.fail_next(PayoutError::Failed(text(&args[0]).into()))),
                "transfers" => json!({"ok": fake.transfers()}),
                "calls" => json!({"ok": fake.calls()}),
                other => panic!("unexpected {other}"),
            };
            assert_eq!(result, step["result"], "{step}");
        }
    }
}

/// Python's fake cancels a charge that was paid.
#[tokio::test]
async fn a_paid_charge_is_not_cancelled() {
    assert_eq!(fixtures()["cancel_paid"]["status"], "cancelled");
    let fake: FakePixProvider = FakePixProvider::default();
    let request: PixChargeRequest = PixChargeRequest::new(1, "order-1").expect("valid");
    let id: String = fake
        .create_pix_charge(&request)
        .await
        .expect("a charge")
        .provider_charge_id;
    for status in [
        PaymentStatusEnum::Paid,
        PaymentStatusEnum::Refunded,
        PaymentStatusEnum::ChargedBack,
    ] {
        fake.advance(&id, status).expect("advances");
        let error: PaymentError = fake.cancel_pix_charge(&id).await.expect_err("refused");
        assert_eq!(
            error.to_string(),
            format!("Cannot cancel 'fake-1': it is {status}, not pending.")
        );
        assert_eq!(fake.charges()[&id].status, status);
    }
}

#[test]
fn a_delivery_that_does_not_say_is_a_payment() {
    let event = FakePixWebhookEvent::model_validate(&json!({"charge_id": "fake-1"}));
    assert_eq!(event.expect("valid"), FakePixWebhookEvent::paid("fake-1"));
}

/// The clones share one state, and `Debug` shows nothing of it.
#[tokio::test]
async fn clones_share_the_state() {
    let fake: FakeCardProvider = FakeCardProvider::default();
    let request = CardChargeRequest::new(1, "order-1", "tok_test", "visa").expect("valid");
    fake.clone()
        .create_card_charge(&request)
        .await
        .expect("a charge");
    assert_eq!(fake.charges().len(), 1);
    assert!(!format!("{fake:?}").contains("order-1"));
}
