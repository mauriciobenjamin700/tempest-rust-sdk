//! Pix, card and payout providers answered from memory: the port of
//! `testing/fakes/payment.py`.

use std::collections::{HashMap, VecDeque};

use indexmap::IndexMap;
use serde_json::{Map, json};

use super::control::{Shared, Steering, steerable};
use crate::core::BoxFuture;
use crate::exceptions::{PixRefundExceedsBalanceException, PixRefundReferenceConflictException};

use crate::integrations::payment::{
    CardCharge, CardChargeRequest, CardProvider, PaymentError, PaymentStatusEnum, PayoutError,
    PayoutProvider, PayoutRequest, PayoutResult, PayoutStatusEnum, PixCharge, PixChargeRequest,
    PixEventTypeEnum, PixPaymentEvent, PixProvider, PixRefund, PixRefundProvider,
    PixRefundStatusEnum, PixWebhookProvider, check_refund,
};
use crate::python::{repr_str, strip};

const DEFAULT_PROVIDER_NAME: &str = "fake";

/// The answer for an id the fake never gave out: Python's `KeyError`. A real
/// provider says it with a status, so this one does too.
fn unknown_charge(charge_id: &str) -> PaymentError {
    PaymentError::Status {
        status: 404,
        url: "https://fake.invalid/charges".to_owned(),
        body: json!({"error": format!("no charge {}", repr_str(charge_id))}).to_string(),
    }
}

/// Which event a settlement state would arrive as.
fn event_type(status: PaymentStatusEnum) -> PixEventTypeEnum {
    match status {
        PaymentStatusEnum::Paid => PixEventTypeEnum::ChargePaid,
        PaymentStatusEnum::Expired => PixEventTypeEnum::ChargeExpired,
        PaymentStatusEnum::Cancelled => PixEventTypeEnum::ChargeCancelled,
        PaymentStatusEnum::Refunded => PixEventTypeEnum::ChargeRefunded,
        _ => PixEventTypeEnum::Unknown,
    }
}

/// What [`FakePixProvider`] takes as a verified delivery: the charge and the
/// state it reached.
#[derive(Debug, Clone, PartialEq, Eq, crate::Schema)]
pub struct FakePixWebhookEvent {
    /// The charge's id at the provider.
    pub charge_id: String,
    /// The state it reached, `paid` when the delivery does not say.
    #[schema(default = PaymentStatusEnum::Paid)]
    pub status: PaymentStatusEnum,
}

impl FakePixWebhookEvent {
    /// The charge was paid.
    #[must_use]
    pub fn paid(charge_id: impl Into<String>) -> Self {
        Self {
            charge_id: charge_id.into(),
            status: PaymentStatusEnum::Paid,
        }
    }
}

struct PixState {
    steering: Steering<PaymentError>,
    charges: IndexMap<String, PixCharge>,
    refunds: IndexMap<String, Vec<PixRefund>>,
    lost_refund_answers: VecDeque<PaymentError>,
    by_reference: HashMap<String, String>,
    next_id: u64,
    next_refund_id: u64,
}

/// A Pix provider that charges, settles and refunds without a network, for
/// what asks for a [`PixProvider`] or a [`PixRefundProvider`].
///
/// [`advance`](Self::advance) moves a charge to any state, the ones no
/// sandbox reaches included. Repeating a reference answers the same charge,
/// and the same refund, as the contract promises.
///
/// Three answers depend on the provider, so do not test against them: a
/// charge given back in full reads as `Refunded` here and stays `Paid` at
/// `OpenPix`; cancelling answers the whole charge here and, at `OpenPix`,
/// only its id; an unknown id is a `404` here.
///
/// ```
/// use tempest_rust_sdk::integrations::payment::{
///     PaymentStatusEnum, PixChargeRequest, PixProvider, confirm_pix_payment,
/// };
/// use tempest_rust_sdk::testing::fakes::FakePixProvider;
///
/// # tokio::runtime::Runtime::new().unwrap().block_on(async {
/// let fake = FakePixProvider::default();
/// let request = PixChargeRequest::new(1_990, "order-1042").unwrap();
/// let charge = fake.create_pix_charge(&request).await.unwrap();
/// assert_eq!(charge.status, PaymentStatusEnum::Pending);
///
/// fake.advance(&charge.provider_charge_id, PaymentStatusEnum::Paid).unwrap();
/// let confirmed = confirm_pix_payment(&fake, &charge.provider_charge_id, "order-1042", 1_990)
///     .await
///     .unwrap();
/// assert!(confirmed.paid());
/// # });
/// ```
#[derive(Debug, Clone)]
pub struct FakePixProvider {
    provider_name: String,
    state: Shared<PixState>,
}

steerable!(FakePixProvider, PaymentError);

impl Default for FakePixProvider {
    fn default() -> Self {
        Self::new(DEFAULT_PROVIDER_NAME)
    }
}

impl FakePixProvider {
    /// A fake that calls itself `provider_name`, for two of them behind one
    /// [`PixProviderRouter`](crate::integrations::payment::PixProviderRouter).
    #[must_use]
    pub fn new(provider_name: impl Into<String>) -> Self {
        Self {
            provider_name: provider_name.into(),
            state: Shared::new(PixState {
                steering: Steering::default(),
                charges: IndexMap::new(),
                refunds: IndexMap::new(),
                lost_refund_answers: VecDeque::new(),
                by_reference: HashMap::new(),
                next_id: 1,
                next_refund_id: 1,
            }),
        }
    }

    /// Every charge, by its provider id, in order of creation.
    #[must_use]
    pub fn charges(&self) -> IndexMap<String, PixCharge> {
        self.state.lock().charges.clone()
    }

    /// The refunds applied, by charge id. A charge without one is absent.
    #[must_use]
    pub fn refunds(&self) -> IndexMap<String, Vec<PixRefund>> {
        self.state.lock().refunds.clone()
    }

    /// Apply the next refund and then answer `error`: a refund whose answer
    /// was lost. [`fail_next`](Self::fail_next) fails before applying.
    ///
    /// A replay applies nothing, so it does not use the queued error up.
    pub fn fail_after_next_refund(&self, error: impl Into<PaymentError>) {
        self.state
            .lock()
            .lost_refund_answers
            .push_back(error.into());
    }

    /// Move a charge to `status`, as the provider would, and answer the
    /// event it would deliver. This is the test acting: it is not in
    /// [`calls`](Self::calls) and uses no queued failure up.
    ///
    /// # Errors
    ///
    /// A `404` when no charge has this id.
    pub fn advance(
        &self,
        charge_id: &str,
        status: PaymentStatusEnum,
    ) -> Result<PixPaymentEvent, PaymentError> {
        let charge: PixCharge = self.state.lock().transition(charge_id, status)?.clone();
        Ok(PixPaymentEvent {
            provider: self.provider_name.clone(),
            event_type: event_type(status),
            provider_event_name: format!("fake.{status}"),
            charge: Some(charge),
            raw: Map::from_iter([
                ("charge_id".to_owned(), json!(charge_id)),
                ("status".to_owned(), json!(status)),
            ]),
        })
    }

    fn create(&self, request: &PixChargeRequest) -> Result<PixCharge, PaymentError> {
        let mut state = self.state.lock();
        state.steering.record("create_pix_charge")?;
        let reference: &str = strip(&request.reference);
        if let Some(charge) = state
            .by_reference
            .get(reference)
            .and_then(|charge_id| state.charges.get(charge_id))
        {
            return Ok(charge.clone());
        }
        let charge_id: String = format!("{}-{}", self.provider_name, state.next_id);
        state.next_id += 1;
        let mut charge: PixCharge = PixCharge::new(
            &self.provider_name,
            &charge_id,
            reference,
            request.amount_cents,
            PaymentStatusEnum::Pending,
            "created",
        );
        charge.br_code = Some(format!("000201{charge_id}"));
        state
            .by_reference
            .insert(reference.to_owned(), charge_id.clone());
        state.charges.insert(charge_id, charge.clone());
        Ok(charge)
    }

    fn cancel(&self, charge_id: &str) -> Result<PixCharge, PaymentError> {
        let mut state = self.state.lock();
        state.steering.record("cancel_pix_charge")?;
        let status: PaymentStatusEnum = state.charge(charge_id)?.status;
        if matches!(
            status,
            PaymentStatusEnum::Paid | PaymentStatusEnum::Refunded | PaymentStatusEnum::ChargedBack
        ) {
            return Err(PaymentError::Invalid(format!(
                "Cannot cancel {}: it is {status}, not pending.",
                repr_str(charge_id)
            )));
        }
        state
            .transition(charge_id, PaymentStatusEnum::Cancelled)
            .cloned()
    }

    fn refund(
        &self,
        charge_id: &str,
        amount_cents: Option<i64>,
        reference: &str,
    ) -> Result<PixRefund, PaymentError> {
        let mut state = self.state.lock();
        state.steering.record("refund_pix_charge")?;
        let reference: &str = check_refund(amount_cents, reference)?;
        let charge: &PixCharge = state.charge(charge_id)?;
        let (status, total): (PaymentStatusEnum, i64) = (charge.status, charge.amount_cents);
        let refunded: i64 = state.refunded_cents(charge_id);
        let applied: Option<&PixRefund> = state
            .refunds
            .get(charge_id)
            .into_iter()
            .flatten()
            .find(|refund| refund.refund_reference == reference);
        if let Some(refund) = applied {
            if amount_cents.is_some_and(|amount| amount != refund.amount_cents) {
                return Err(PixRefundReferenceConflictException {
                    charge_id: charge_id.to_owned(),
                    refund_reference: reference.to_owned(),
                }
                .into());
            }
            return Ok(PixRefund {
                refunded_cents: refunded,
                ..refund.clone()
            });
        }
        if !matches!(
            status,
            PaymentStatusEnum::Paid | PaymentStatusEnum::Refunded
        ) {
            return Err(PaymentError::Invalid(format!(
                "Cannot refund {}: it is {status}, not paid.",
                repr_str(charge_id)
            )));
        }
        let left: i64 = total - refunded;
        let amount: i64 = amount_cents.unwrap_or(left);
        if amount <= 0 || amount > left {
            return Err(PixRefundExceedsBalanceException {
                charge_id: charge_id.to_owned(),
                requested_cents: amount_cents,
                refundable_cents: left,
            }
            .into());
        }
        let mut refund: PixRefund = PixRefund::new(
            &self.provider_name,
            charge_id,
            reference,
            amount,
            refunded + amount,
            PixRefundStatusEnum::Completed,
            PixRefundStatusEnum::Completed.value(),
        );
        refund.provider_refund_id = Some(format!(
            "{}-refund-{}",
            self.provider_name, state.next_refund_id
        ));
        state.next_refund_id += 1;
        state
            .refunds
            .entry(charge_id.to_owned())
            .or_default()
            .push(refund.clone());
        if amount == left {
            state.transition(charge_id, PaymentStatusEnum::Refunded)?;
        }
        state
            .lost_refund_answers
            .pop_front()
            .map_or(Ok(refund), Err)
    }
}

impl PixState {
    fn charge(&self, charge_id: &str) -> Result<&PixCharge, PaymentError> {
        self.charges
            .get(charge_id)
            .ok_or_else(|| unknown_charge(charge_id))
    }

    fn transition(
        &mut self,
        charge_id: &str,
        status: PaymentStatusEnum,
    ) -> Result<&PixCharge, PaymentError> {
        let charge: &mut PixCharge = self
            .charges
            .get_mut(charge_id)
            .ok_or_else(|| unknown_charge(charge_id))?;
        charge.status = status;
        status.value().clone_into(&mut charge.provider_status);
        Ok(charge)
    }

    fn refunded_cents(&self, charge_id: &str) -> i64 {
        self.refunds
            .get(charge_id)
            .into_iter()
            .flatten()
            .map(|refund| refund.amount_cents)
            .sum()
    }
}

impl PixProvider for FakePixProvider {
    fn provider_name(&self) -> &str {
        &self.provider_name
    }

    fn create_pix_charge<'a>(
        &'a self,
        request: &'a PixChargeRequest,
    ) -> BoxFuture<'a, Result<PixCharge, PaymentError>> {
        Box::pin(async move { self.create(request) })
    }

    fn get_pix_charge<'a>(
        &'a self,
        charge_id: &'a str,
    ) -> BoxFuture<'a, Result<PixCharge, PaymentError>> {
        Box::pin(async move {
            let mut state = self.state.lock();
            state.steering.record("get_pix_charge")?;
            state.charge(charge_id).cloned()
        })
    }

    /// Refused once the charge was paid. Python's fake cancels it anyway,
    /// which hides the race of a payer who paid while the order was being
    /// cancelled.
    fn cancel_pix_charge<'a>(
        &'a self,
        charge_id: &'a str,
    ) -> BoxFuture<'a, Result<PixCharge, PaymentError>> {
        Box::pin(async move { self.cancel(charge_id) })
    }

    fn refund_provider(&self) -> Option<&dyn PixRefundProvider> {
        Some(self)
    }
}

impl PixRefundProvider for FakePixProvider {
    fn refund_pix_charge<'a>(
        &'a self,
        charge_id: &'a str,
        amount_cents: Option<i64>,
        refund_reference: &'a str,
    ) -> BoxFuture<'a, Result<PixRefund, PaymentError>> {
        Box::pin(async move { self.refund(charge_id, amount_cents, refund_reference) })
    }

    fn get_refunded_cents<'a>(
        &'a self,
        charge_id: &'a str,
    ) -> BoxFuture<'a, Result<i64, PaymentError>> {
        Box::pin(async move {
            let mut state = self.state.lock();
            state.steering.record("get_refunded_cents")?;
            state.charge(charge_id)?;
            Ok(state.refunded_cents(charge_id))
        })
    }
}

impl PixWebhookProvider for FakePixProvider {
    type Event = FakePixWebhookEvent;

    /// Moves the charge to the state of the delivery, as the payment itself
    /// would have.
    fn parse_webhook(&self, event: &FakePixWebhookEvent) -> Result<PixPaymentEvent, PaymentError> {
        self.state.lock().steering.record("parse_webhook")?;
        self.advance(&event.charge_id, event.status)
    }
}

#[derive(Default)]
struct PayoutState {
    steering: Steering<PayoutError>,
    transfers: Vec<PayoutRequest>,
}

/// A payout provider that sends nothing, for what asks for a
/// [`PayoutProvider`], such as the wallet.
///
/// Queue [`PayoutError::Rejected`] with [`fail_next`](Self::fail_next) to see
/// the debit given back, and [`PayoutError::Failed`] to see it kept.
#[derive(Debug, Clone)]
pub struct FakePayoutProvider {
    status: PayoutStatusEnum,
    state: Shared<PayoutState>,
}

steerable!(FakePayoutProvider, PayoutError);

impl Default for FakePayoutProvider {
    fn default() -> Self {
        Self::new(PayoutStatusEnum::Confirmed)
    }
}

impl FakePayoutProvider {
    /// A fake whose accepted payouts answer `status`.
    #[must_use]
    pub fn new(status: PayoutStatusEnum) -> Self {
        Self {
            status,
            state: Shared::default(),
        }
    }

    /// The payouts accepted, in order. One that failed is not here.
    #[must_use]
    pub fn transfers(&self) -> Vec<PayoutRequest> {
        self.state.lock().transfers.clone()
    }
}

impl PayoutProvider for FakePayoutProvider {
    fn provider_name(&self) -> &str {
        DEFAULT_PROVIDER_NAME
    }

    fn transfer_to_pix_key<'a>(
        &'a self,
        request: &'a PayoutRequest,
    ) -> BoxFuture<'a, Result<PayoutResult, PayoutError>> {
        Box::pin(async move {
            let mut state = self.state.lock();
            state.steering.record("transfer_to_pix_key")?;
            state.transfers.push(request.clone());
            Ok(PayoutResult {
                correlation_id: request.correlation_id.clone(),
                status: self.status,
                provider: DEFAULT_PROVIDER_NAME.to_owned(),
                provider_status: Some(self.status.value().to_owned()),
            })
        })
    }
}

struct CardState {
    steering: Steering<PaymentError>,
    charges: IndexMap<String, CardCharge>,
    declines: VecDeque<String>,
    next_id: u64,
}

/// A card provider that charges, authorizes, captures and refunds without a
/// network, for what asks for a [`CardProvider`].
///
/// ```
/// use tempest_rust_sdk::integrations::payment::{
///     CardChargeRequest, CardProvider, PaymentStatusEnum,
/// };
/// use tempest_rust_sdk::testing::fakes::FakeCardProvider;
///
/// # tokio::runtime::Runtime::new().unwrap().block_on(async {
/// let fake = FakeCardProvider::default();
/// fake.decline_next("insufficient_funds");
/// let request = CardChargeRequest::new(1_990, "order-1042", "tok_123", "visa").unwrap();
/// let declined = fake.create_card_charge(&request).await.unwrap();
/// assert_eq!(declined.status, PaymentStatusEnum::Failed);
/// assert_eq!(declined.status_detail.as_deref(), Some("insufficient_funds"));
/// # });
/// ```
#[derive(Debug, Clone)]
pub struct FakeCardProvider {
    provider_name: String,
    state: Shared<CardState>,
}

steerable!(FakeCardProvider, PaymentError);

impl Default for FakeCardProvider {
    fn default() -> Self {
        Self::new(DEFAULT_PROVIDER_NAME)
    }
}

impl FakeCardProvider {
    /// The reason Python's `decline_next()` gives when none is chosen.
    pub const DEFAULT_DECLINE: &'static str = "rejected_by_issuer";

    /// A fake that calls itself `provider_name`.
    #[must_use]
    pub fn new(provider_name: impl Into<String>) -> Self {
        Self {
            provider_name: provider_name.into(),
            state: Shared::new(CardState {
                steering: Steering::default(),
                charges: IndexMap::new(),
                declines: VecDeque::new(),
                next_id: 1,
            }),
        }
    }

    /// Every charge, by its provider id, the declined ones included.
    #[must_use]
    pub fn charges(&self) -> IndexMap<String, CardCharge> {
        self.state.lock().charges.clone()
    }

    /// Decline the next charge with `status_detail` as the reason. A decline
    /// is an answer, not an error: for that there is
    /// [`fail_next`](Self::fail_next).
    pub fn decline_next(&self, status_detail: impl Into<String>) {
        self.state.lock().declines.push_back(status_detail.into());
    }

    /// Move a charge to `status`, as the provider would. This is the test
    /// acting: it is not in [`calls`](Self::calls) and uses no queued failure
    /// up.
    ///
    /// # Errors
    ///
    /// A `404` when no charge has this id.
    pub fn advance(
        &self,
        charge_id: &str,
        status: PaymentStatusEnum,
        status_detail: Option<&str>,
    ) -> Result<CardCharge, PaymentError> {
        self.state
            .lock()
            .transition(charge_id, status, status_detail)
    }

    fn create(&self, request: &CardChargeRequest) -> Result<CardCharge, PaymentError> {
        let mut state = self.state.lock();
        state.steering.record("create_card_charge")?;
        let charge_id: String = format!("{}-{}", self.provider_name, state.next_id);
        state.next_id += 1;
        let (status, status_detail): (PaymentStatusEnum, String) = match state.declines.pop_front()
        {
            Some(reason) => (PaymentStatusEnum::Failed, reason),
            None if request.capture => (PaymentStatusEnum::Paid, "accredited".to_owned()),
            None => (PaymentStatusEnum::Authorized, "waiting_capture".to_owned()),
        };
        let mut charge: CardCharge = CardCharge::new(
            &self.provider_name,
            &charge_id,
            &request.reference,
            request.amount_cents,
            status,
            status.value(),
        );
        charge.status_detail = Some(status_detail);
        charge.payment_method_id = Some(request.payment_method_id.clone());
        charge.installments = Some(request.installments);
        state.charges.insert(charge_id, charge.clone());
        Ok(charge)
    }

    /// Leave `Authorized` for `status`, which only an authorization can.
    fn settle(
        &self,
        method: &str,
        action: &str,
        charge_id: &str,
        status: PaymentStatusEnum,
        status_detail: Option<&str>,
    ) -> Result<CardCharge, PaymentError> {
        let mut state = self.state.lock();
        state.steering.record(method)?;
        state.require(charge_id, PaymentStatusEnum::Authorized, action)?;
        state.transition(charge_id, status, status_detail)
    }

    fn refund(
        &self,
        charge_id: &str,
        amount_cents: Option<i64>,
    ) -> Result<CardCharge, PaymentError> {
        let mut state = self.state.lock();
        state.steering.record("refund_card_charge")?;
        let charge: &mut CardCharge =
            state.require(charge_id, PaymentStatusEnum::Paid, "refund")?;
        let left: i64 = charge.amount_cents - charge.refunded_cents;
        let amount: i64 = amount_cents.unwrap_or(left);
        if amount <= 0 || amount > left {
            return Err(PaymentError::Invalid(format!(
                "Cannot refund {amount} cents of {}: {left} left.",
                repr_str(charge_id)
            )));
        }
        charge.refunded_cents += amount;
        let detail: &str = if amount == left {
            charge.status = PaymentStatusEnum::Refunded;
            "refunded"
        } else {
            "partially_refunded"
        };
        charge.status_detail = Some(detail.to_owned());
        charge
            .status
            .value()
            .clone_into(&mut charge.provider_status);
        Ok(charge.clone())
    }
}

impl CardState {
    fn charge(&mut self, charge_id: &str) -> Result<&mut CardCharge, PaymentError> {
        self.charges
            .get_mut(charge_id)
            .ok_or_else(|| unknown_charge(charge_id))
    }

    fn require(
        &mut self,
        charge_id: &str,
        status: PaymentStatusEnum,
        action: &str,
    ) -> Result<&mut CardCharge, PaymentError> {
        let charge: &mut CardCharge = self.charge(charge_id)?;
        if charge.status != status {
            return Err(PaymentError::Invalid(format!(
                "Cannot {action} {}: it is {}, not {status}.",
                repr_str(charge_id),
                charge.status
            )));
        }
        Ok(charge)
    }

    fn transition(
        &mut self,
        charge_id: &str,
        status: PaymentStatusEnum,
        status_detail: Option<&str>,
    ) -> Result<CardCharge, PaymentError> {
        let charge: &mut CardCharge = self.charge(charge_id)?;
        charge.status = status;
        status.value().clone_into(&mut charge.provider_status);
        charge.status_detail = status_detail.map(str::to_owned);
        Ok(charge.clone())
    }
}

impl CardProvider for FakeCardProvider {
    fn provider_name(&self) -> &str {
        &self.provider_name
    }

    fn create_card_charge<'a>(
        &'a self,
        request: &'a CardChargeRequest,
    ) -> BoxFuture<'a, Result<CardCharge, PaymentError>> {
        Box::pin(async move { self.create(request) })
    }

    fn get_card_charge<'a>(
        &'a self,
        charge_id: &'a str,
    ) -> BoxFuture<'a, Result<CardCharge, PaymentError>> {
        Box::pin(async move {
            let mut state = self.state.lock();
            state.steering.record("get_card_charge")?;
            state.charge(charge_id).cloned()
        })
    }

    fn capture_card_charge<'a>(
        &'a self,
        charge_id: &'a str,
    ) -> BoxFuture<'a, Result<CardCharge, PaymentError>> {
        Box::pin(async move {
            self.settle(
                "capture_card_charge",
                "capture",
                charge_id,
                PaymentStatusEnum::Paid,
                Some("accredited"),
            )
        })
    }

    fn cancel_card_charge<'a>(
        &'a self,
        charge_id: &'a str,
    ) -> BoxFuture<'a, Result<CardCharge, PaymentError>> {
        Box::pin(async move {
            self.settle(
                "cancel_card_charge",
                "cancel",
                charge_id,
                PaymentStatusEnum::Cancelled,
                None,
            )
        })
    }

    fn refund_card_charge<'a>(
        &'a self,
        charge_id: &'a str,
        amount_cents: Option<i64>,
    ) -> BoxFuture<'a, Result<CardCharge, PaymentError>> {
        Box::pin(async move { self.refund(charge_id, amount_cents) })
    }
}
