//! What every Pix provider answers alike, run over an adapter and over the
//! fake: a test that passes with the fake has to pass in production.
//!
//! Port of `tests/integrations/payment/test_refund_contract.py` and of the
//! parts of `test_contract.py`, `test_settlement.py` and `test_routing.py`
//! that take a provider.

use std::sync::Arc;

use tempest_rust_sdk::exceptions::PixRefundExceedsBalanceException;
use tempest_rust_sdk::integrations::payment::{
    PaymentError, PaymentStatusEnum, PixCharge, PixChargeRequest, PixConfirmationOutcomeEnum,
    PixEventTypeEnum, PixPayer, PixPaymentConfirmation, PixPaymentEvent, PixProvider,
    PixProviderRouter, PixProviderRouterOptions, PixRefund, PixRefundProvider, PixRefundStatusEnum,
    confirm_pix_payment,
};

const TOTAL: i64 = 1990;

/// One provider, and the hand that moves what is behind it.
pub trait Stage {
    /// Whether the provider ties a reference to the whole request, and
    /// refuses the same one with anything changed, instead of answering what
    /// the reference already names.
    const SAME_REQUEST_ONLY: bool = false;

    /// The provider under test.
    fn provider(&self) -> Arc<dyn PixRefundProvider>;

    /// Move a charge to a state and answer the event the provider delivers.
    fn reach(&self, charge_id: &str, status: PaymentStatusEnum) -> PixPaymentEvent;

    /// How many refunds really happened on the charge.
    fn applied(&self, charge_id: &str) -> usize;

    /// Apply the next refund and lose its answer on the way back.
    fn lose_next_refund_answer(&self);
}

async fn open(stage: &impl Stage, reference: &str, amount: i64) -> PixCharge {
    create(stage, reference, amount).await.expect("a charge")
}

async fn create(
    stage: &impl Stage,
    reference: &str,
    amount: i64,
) -> Result<PixCharge, PaymentError> {
    let mut request: PixChargeRequest = PixChargeRequest::new(amount, reference).expect("valid");
    request.payer = Some(PixPayer {
        email: Some("buyer@example.com".to_owned()),
        ..PixPayer::default()
    });
    let provider: Arc<dyn PixRefundProvider> = stage.provider();
    provider.create_pix_charge(&request).await
}

async fn paid(stage: &impl Stage, reference: &str) -> String {
    let id: String = open(stage, reference, TOTAL).await.provider_charge_id;
    stage.reach(&id, PaymentStatusEnum::Paid);
    id
}

async fn refund(
    stage: &impl Stage,
    id: &str,
    amount: Option<i64>,
    reference: &str,
) -> Result<PixRefund, PaymentError> {
    let provider: Arc<dyn PixRefundProvider> = stage.provider();
    let result: Result<PixRefund, PaymentError> =
        provider.refund_pix_charge(id, amount, reference).await;
    result
}

async fn refunded(stage: &impl Stage, id: &str) -> i64 {
    let provider: Arc<dyn PixRefundProvider> = stage.provider();
    let total: Result<i64, PaymentError> = provider.get_refunded_cents(id).await;
    total.expect("a total")
}

async fn confirm(stage: &impl Stage, id: &str, amount: i64) -> PixConfirmationOutcomeEnum {
    let provider: Arc<dyn PixRefundProvider> = stage.provider();
    let confirmation: PixPaymentConfirmation =
        confirm_pix_payment(&*provider, id, "order-1", amount)
            .await
            .expect("a confirmation");
    confirmation.outcome
}

fn exceeded(result: Result<PixRefund, PaymentError>) -> PixRefundExceedsBalanceException {
    match result {
        Err(PaymentError::RefundExceedsBalance(error)) => error,
        other => panic!("unexpected {other:?}"),
    }
}

/// Every check, each over a stage of its own.
pub async fn conforms<S: Stage>(stage: impl AsyncFn() -> S) {
    a_charge_is_created_once(&stage().await).await;
    a_settlement_is_announced_and_confirmed(&stage().await).await;
    only_a_paid_charge_reads_as_paid(&stage().await).await;
    only_an_open_charge_is_cancelled(&stage().await).await;
    an_unknown_charge_is_a_refusal(&stage().await).await;
    a_refund_is_made_once_per_reference(&stage().await).await;
    a_lost_refund_is_found_again(&stage().await).await;
    refunds_add_up_to_the_charge(&stage().await).await;
    a_reference_names_one_amount(&stage().await).await;
    a_refund_nobody_can_make_moves_nothing(&stage().await).await;
    the_router_keeps_a_charge_where_it_was_born(&stage().await).await;
}

async fn a_charge_is_created_once<S: Stage>(stage: &S) {
    let first: PixCharge = open(stage, "order-1", TOTAL).await;
    assert_eq!(first.provider, stage.provider().provider_name());
    assert_eq!(first.reference, "order-1");
    assert_eq!(first.amount_cents, TOTAL);
    assert_eq!(first.currency, "BRL");
    assert_eq!(first.status, PaymentStatusEnum::Pending);
    assert!(first.br_code.is_some());
    assert_eq!(first.paid_at, None);

    let again: PixCharge = open(stage, "order-1", TOTAL).await;
    assert_eq!(again.provider_charge_id, first.provider_charge_id);
    let changed: Result<PixCharge, PaymentError> = create(stage, "order-1", 5).await;
    if S::SAME_REQUEST_ONLY {
        assert!(matches!(
            changed,
            Err(PaymentError::Status { status: 409, .. })
        ));
    } else {
        let changed: PixCharge = changed.expect("the charge that exists");
        assert_eq!(changed.provider_charge_id, first.provider_charge_id);
        assert_eq!(changed.amount_cents, TOTAL);
    }
    let other: PixCharge = open(stage, "order-2", TOTAL).await;
    assert_ne!(other.provider_charge_id, first.provider_charge_id);
}

async fn a_settlement_is_announced_and_confirmed(stage: &impl Stage) {
    let id: String = open(stage, "order-1", TOTAL).await.provider_charge_id;
    let before: PixConfirmationOutcomeEnum = confirm(stage, &id, TOTAL).await;
    assert_eq!(before, PixConfirmationOutcomeEnum::NotPaid);

    let event: PixPaymentEvent = stage.reach(&id, PaymentStatusEnum::Paid);
    assert_eq!(event.event_type, PixEventTypeEnum::ChargePaid);
    assert_eq!(event.provider, stage.provider().provider_name());
    let announced: PixCharge = event.charge.expect("a charge");
    assert_eq!(announced.provider_charge_id, id);
    assert_eq!(announced.reference, "order-1");
    assert_eq!(announced.amount_cents, TOTAL);
    assert_eq!(announced.status, PaymentStatusEnum::Paid);

    let after: PixConfirmationOutcomeEnum = confirm(stage, &id, TOTAL).await;
    assert_eq!(after, PixConfirmationOutcomeEnum::Paid);
    let dearer: PixConfirmationOutcomeEnum = confirm(stage, &id, TOTAL + 1).await;
    assert_eq!(dearer, PixConfirmationOutcomeEnum::AmountMismatch);
    let stranger: String = paid(stage, "order-2").await;
    let other: PixConfirmationOutcomeEnum = confirm(stage, &stranger, TOTAL).await;
    assert_eq!(other, PixConfirmationOutcomeEnum::ReferenceMismatch);
}

async fn only_a_paid_charge_reads_as_paid(stage: &impl Stage) {
    let id: String = open(stage, "order-1", TOTAL).await.provider_charge_id;
    for status in [PaymentStatusEnum::Expired, PaymentStatusEnum::Unknown] {
        let event: PixPaymentEvent = stage.reach(&id, status);
        assert_ne!(event.event_type, PixEventTypeEnum::ChargePaid);
        assert_eq!(event.charge.expect("a charge").status, status);
        let read: PixCharge = stage.provider().get_pix_charge(&id).await.expect("read");
        assert_eq!(read.status, status);
        assert!(!read.provider_status.is_empty());
        let outcome: PixConfirmationOutcomeEnum = confirm(stage, &id, TOTAL).await;
        assert_eq!(outcome, PixConfirmationOutcomeEnum::NotPaid);
    }
}

async fn only_an_open_charge_is_cancelled(stage: &impl Stage) {
    let open: String = open(stage, "order-1", TOTAL).await.provider_charge_id;
    let cancelled: PixCharge = stage
        .provider()
        .cancel_pix_charge(&open)
        .await
        .expect("cancelled");
    assert_eq!(cancelled.status, PaymentStatusEnum::Cancelled);
    assert_eq!(cancelled.provider_charge_id, open);

    let paid: String = paid(stage, "order-2").await;
    assert!(stage.provider().cancel_pix_charge(&paid).await.is_err());
    let read: PixCharge = stage.provider().get_pix_charge(&paid).await.expect("read");
    assert_eq!(read.status, PaymentStatusEnum::Paid);
}

async fn an_unknown_charge_is_a_refusal(stage: &impl Stage) {
    let provider: Arc<dyn PixRefundProvider> = stage.provider();
    for error in [
        provider.get_pix_charge("nope").await.err(),
        provider.cancel_pix_charge("nope").await.err(),
        provider.refund_pix_charge("nope", None, "r-1").await.err(),
        provider.get_refunded_cents("nope").await.err(),
    ] {
        let Some(PaymentError::Status { status, .. }) = error else {
            panic!("unexpected {error:?}");
        };
        assert!((400..500).contains(&status));
    }
}

async fn a_refund_is_made_once_per_reference<S: Stage>(stage: &S) {
    let id: String = paid(stage, "order-1").await;
    let first: PixRefund = refund(stage, &id, Some(500), "r-1")
        .await
        .expect("a refund");
    assert_eq!(first.provider, stage.provider().provider_name());
    assert_eq!(first.provider_charge_id, id);
    assert_eq!(first.refund_reference, "r-1");
    assert_eq!((first.amount_cents, first.refunded_cents), (500, 500));
    assert_eq!(first.status, PixRefundStatusEnum::Completed);
    assert!(first.provider_refund_id.is_some());

    refund(stage, &id, Some(300), "r-2")
        .await
        .expect("a refund");
    for reference in ["r-1", " r-1\n"] {
        for amount in [Some(500), None] {
            let again: Result<PixRefund, PaymentError> =
                refund(stage, &id, amount, reference).await;
            if S::SAME_REQUEST_ONLY && amount.is_none() {
                assert!(matches!(
                    again,
                    Err(PaymentError::RefundReferenceConflict(_))
                ));
                continue;
            }
            let again: PixRefund = again.expect("replay");
            assert_eq!(again.provider_refund_id, first.provider_refund_id);
            assert_eq!(again.refund_reference, "r-1");
            assert_eq!((again.amount_cents, again.refunded_cents), (500, 800));
        }
    }
    assert_eq!(stage.applied(&id), 2);
    assert_eq!(refunded(stage, &id).await, 800);
}

async fn a_lost_refund_is_found_again(stage: &impl Stage) {
    let id: String = paid(stage, "order-1").await;
    stage.lose_next_refund_answer();
    let lost: Result<PixRefund, PaymentError> = refund(stage, &id, None, "r-1").await;
    assert!(
        matches!(
            lost,
            Err(PaymentError::Failed(_) | PaymentError::Status { status: 500.., .. })
        ),
        "{lost:?}"
    );
    assert_eq!(stage.applied(&id), 1);

    let found: PixRefund = refund(stage, &id, None, "r-1").await.expect("a replay");
    assert_eq!((found.amount_cents, found.refunded_cents), (TOTAL, TOTAL));
    assert_eq!(stage.applied(&id), 1);
}

async fn refunds_add_up_to_the_charge(stage: &impl Stage) {
    let id: String = paid(stage, "order-1").await;
    assert_eq!(refunded(stage, &id).await, 0);
    refund(stage, &id, Some(1500), "r-1")
        .await
        .expect("a refund");

    let error: PixRefundExceedsBalanceException =
        exceeded(refund(stage, &id, Some(600), "r-2").await);
    assert_eq!(error.charge_id, id);
    assert_eq!(
        (error.requested_cents, error.refundable_cents),
        (Some(600), 490)
    );

    let rest: PixRefund = refund(stage, &id, None, "r-2").await.expect("the rest");
    assert_eq!((rest.amount_cents, rest.refunded_cents), (490, TOTAL));
    let error: PixRefundExceedsBalanceException = exceeded(refund(stage, &id, None, "r-3").await);
    assert_eq!((error.requested_cents, error.refundable_cents), (None, 0));
    let again: PixRefund = refund(stage, &id, None, "r-2").await.expect("a replay");
    assert_eq!(again.amount_cents, 490);
    assert_eq!(stage.applied(&id), 2);
    assert_eq!(refunded(stage, &id).await, TOTAL);

    let status: PaymentStatusEnum = stage
        .provider()
        .get_pix_charge(&id)
        .await
        .expect("read")
        .status;
    assert!(matches!(
        status,
        PaymentStatusEnum::Paid | PaymentStatusEnum::Refunded
    ));
}

async fn a_reference_names_one_amount(stage: &impl Stage) {
    let id: String = paid(stage, "order-1").await;
    refund(stage, &id, Some(500), "r-1")
        .await
        .expect("a refund");
    let result: Result<PixRefund, PaymentError> = refund(stage, &id, Some(400), "r-1").await;
    let Err(PaymentError::RefundReferenceConflict(error)) = result else {
        panic!("unexpected {result:?}");
    };
    assert_eq!(
        (error.charge_id, error.refund_reference),
        (id.clone(), "r-1".to_owned())
    );
    assert_eq!(stage.applied(&id), 1);
}

async fn a_refund_nobody_can_make_moves_nothing(stage: &impl Stage) {
    let id: String = paid(stage, "order-1").await;
    for (amount, reference, message) in [
        (Some(0), "r-1", "amount_cents must be positive: 0"),
        (Some(-1), "r-1", "amount_cents must be positive: -1"),
        (Some(1), "", "refund_reference must not be blank"),
        (None, " \t", "refund_reference must not be blank"),
    ] {
        let error: Option<PaymentError> = refund(stage, &id, amount, reference).await.err();
        assert!(
            matches!(&error, Some(PaymentError::Invalid(text)) if text == message),
            "{error:?}"
        );
    }
    let open: String = open(stage, "order-2", TOTAL).await.provider_charge_id;
    assert!(refund(stage, &open, None, "r-1").await.is_err());
    assert_eq!((stage.applied(&id), stage.applied(&open)), (0, 0));
}

async fn the_router_keeps_a_charge_where_it_was_born(stage: &impl Stage) {
    let provider: Arc<dyn PixProvider> = stage.provider();
    let name: String = provider.provider_name().to_owned();
    let router: PixProviderRouter =
        PixProviderRouter::new([provider], &name, PixProviderRouterOptions::default())
            .expect("a router");
    let mut request: PixChargeRequest = PixChargeRequest::new(TOTAL, "order-1").expect("valid");
    request.payer = Some(PixPayer {
        email: Some("buyer@example.com".to_owned()),
        ..PixPayer::default()
    });
    let charge: PixCharge = router.create_pix_charge(&request).await.expect("a charge");
    let id: &str = &charge.provider_charge_id;
    stage.reach(id, PaymentStatusEnum::Paid);
    let read: PixCharge = router
        .get_pix_charge(&charge.provider, id)
        .await
        .expect("read");
    assert_eq!(read.status, PaymentStatusEnum::Paid);
    let refund: PixRefund = router
        .refund_pix_charge(&charge.provider, id, None, "r-1")
        .await
        .expect("a refund");
    assert_eq!(refund.refunded_cents, TOTAL);
    let unknown: Result<PixCharge, PaymentError> = router.get_pix_charge("other", id).await;
    assert!(matches!(unknown, Err(PaymentError::UnknownProvider(_))));
}
