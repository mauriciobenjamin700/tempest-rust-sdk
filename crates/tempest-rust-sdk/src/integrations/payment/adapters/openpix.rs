//! `OpenPix` as a [`PixProvider`] that refunds and as a [`PayoutProvider`].
//!
//! `OpenPix` speaks integer cents and three charge states (`ACTIVE`,
//! `COMPLETED`, `EXPIRED`). A state it reports beyond those is
//! [`PaymentStatusEnum::Unknown`], with its own word in
//! [`PixCharge::provider_status`]: not recognizing a state is no reason to
//! report a charge as pending, let alone as paid.

use serde::Serialize;
use serde_json::{Map, Value, json};

use crate::core::{BoxError, BoxFuture};
use crate::exceptions::{
    PayoutRejectedException, PixRefundExceedsBalanceException, PixRefundReferenceConflictException,
};
use crate::http_client::{HttpClient, HttpResponse};
use crate::integrations::payment::openpix::{
    Charge, ChargePayload, ChargeRefund, ChargeRefundPayload, ChargeRefundStatus, ChargeStatus,
    CreateChargeParams, CreatePaymentBody, CreatePaymentBodyPixKey, CreatePaymentResponse,
    CustomerPayload, OpenPixClient, OpenPixEventEnum, OpenPixMoneyError, OpenPixWebhookEvent,
    PaymentCreatePayloadPixKeyDestinationAliasType, PaymentCreatePayloadPixKeyType, PaymentStatus,
    to_cents,
};

use crate::integrations::payment::{
    PaymentClientError, PaymentError, PaymentStatusEnum, PayoutError, PayoutProvider,
    PayoutRequest, PayoutResult, PayoutStatusEnum, PixCharge, PixChargeRequest, PixEventTypeEnum,
    PixPayer, PixPaymentEvent, PixProvider, PixRefund, PixRefundProvider, PixRefundStatusEnum,
    PixWebhookProvider, check_refund,
};
use crate::integrations::wire::OpenEnum;
use crate::pix::PixKeyType;
use crate::python::{is_truthy, loads, parse_isoformat, repr_str, repr_value, strip};

/// What this adapter writes into [`PixCharge::provider`].
pub const PROVIDER_NAME: &str = "openpix";

/// What an error message says when the refusal is about the payout existing
/// already, compared in lowercase. `OpenPix` documents neither the refusal
/// nor its text, so the list errs on the side of keeping the debit.
const ALREADY_SENT_WORDS: [&str; 5] = ["correlation", "already", "duplicat", "duplicad", "já "];

fn charge_status(status: ChargeStatus) -> PaymentStatusEnum {
    match status {
        ChargeStatus::Active => PaymentStatusEnum::Pending,
        ChargeStatus::Completed => PaymentStatusEnum::Paid,
        ChargeStatus::Expired => PaymentStatusEnum::Expired,
    }
}

fn refund_status(status: ChargeRefundStatus) -> PixRefundStatusEnum {
    match status {
        ChargeRefundStatus::InProcessing => PixRefundStatusEnum::Pending,
        ChargeRefundStatus::Confirmed => PixRefundStatusEnum::Completed,
        ChargeRefundStatus::Rejected => PixRefundStatusEnum::Failed,
    }
}

/// The canonical meaning of an event. Only the ones about a charge have one.
///
/// `CHARGE_COMPLETED_NOT_SAME_CUSTOMER_PAYER` is settlement too: the money
/// arrived, sent by somebody other than the registered customer.
fn event_type(event: Option<OpenPixEventEnum>) -> PixEventTypeEnum {
    match event {
        Some(OpenPixEventEnum::ChargeCreated) => PixEventTypeEnum::ChargeCreated,
        Some(
            OpenPixEventEnum::ChargeCompleted
            | OpenPixEventEnum::ChargeCompletedNotSameCustomerPayer,
        ) => PixEventTypeEnum::ChargePaid,
        Some(OpenPixEventEnum::ChargeExpired) => PixEventTypeEnum::ChargeExpired,
        Some(
            OpenPixEventEnum::TransactionRefundReceived
            | OpenPixEventEnum::PixTransactionRefundReceivedConfirmed
            | OpenPixEventEnum::PixTransactionRefundSentConfirmed,
        ) => PixEventTypeEnum::ChargeRefunded,
        _ => PixEventTypeEnum::Unknown,
    }
}

/// A non-empty text of a payload, without surrounding whitespace.
fn text(value: Option<&Value>) -> Option<String> {
    value
        .and_then(Value::as_str)
        .filter(|text| !text.is_empty())
        .map(|text| strip(text).to_owned())
}

/// A model as the wire object it was read from.
fn wire(model: &impl Serialize) -> Map<String, Value> {
    match serde_json::to_value(model) {
        Ok(Value::Object(object)) => object,
        _ => Map::new(),
    }
}

/// An amount of a `2xx` that cannot be read as cents: the call may have been
/// applied.
fn unreadable(error: OpenPixMoneyError) -> PaymentError {
    PaymentError::Failed(Box::new(error))
}

fn cents(value: Option<i64>) -> Result<i64, PaymentError> {
    to_cents(value.unwrap_or_default()).map_err(unreadable)
}

/// The block `OpenPix` accepts: a name plus one way to reach the payer. A
/// payer short of that is left out, since the charge is valid without it and
/// an invented contact would end up on the receipt.
fn customer(payer: Option<&PixPayer>) -> Option<CustomerPayload> {
    let payer: &PixPayer = payer?;
    let name: &str = payer.name.as_deref().filter(|name| !name.is_empty())?;
    [&payer.tax_id, &payer.email, &payer.phone]
        .into_iter()
        .flatten()
        .find(|contact| !contact.is_empty())?;
    let mut customer: CustomerPayload = CustomerPayload::new(name);
    customer.email.clone_from(&payer.email);
    customer.phone.clone_from(&payer.phone);
    customer.tax_id.clone_from(&payer.tax_id);
    Some(customer)
}

fn charge_from_api(charge: &Charge) -> Result<PixCharge, PaymentError> {
    let (status, provider_status): (PaymentStatusEnum, &str) = match &charge.status {
        Some(OpenEnum::Known(status)) => (charge_status(*status), status.as_str()),
        Some(OpenEnum::Unknown(status)) => (PaymentStatusEnum::Unknown, status),
        None => (PaymentStatusEnum::Unknown, ""),
    };
    let correlation_id: &str = charge.correlation_id.as_deref().unwrap_or_default();
    let charge_id: &str = [
        charge.global_id.as_ref().and_then(Value::as_str),
        charge.identifier.as_deref(),
    ]
    .into_iter()
    .flatten()
    .find(|id| !id.is_empty())
    .unwrap_or(correlation_id);
    let mut mapped: PixCharge = PixCharge::new(
        PROVIDER_NAME,
        charge_id,
        correlation_id,
        cents(charge.value)?,
        status,
        provider_status,
    );
    mapped.br_code.clone_from(&charge.br_code);
    mapped.qr_code_image_url = text(charge.qr_code_image.as_ref());
    mapped.expires_at = charge.expires_date.as_deref().and_then(parse_isoformat);
    mapped.raw = wire(charge);
    Ok(mapped)
}

/// A charge out of a delivery, read as an object: the published deliveries
/// carry fields the `Charge` of the document does not declare.
fn charge_from_delivery(payload: &Map<String, Value>) -> Result<PixCharge, PaymentError> {
    let value: &Value = payload.get("value").unwrap_or(&Value::Null);
    let amount_cents: i64 = to_cents(value).map_err(|error| {
        let reference: &Value = ["correlationID", "identifier"]
            .into_iter()
            .filter_map(|name| payload.get(name))
            .find(|id| is_truthy(id))
            .unwrap_or(&Value::Null);
        PaymentError::Invalid(format!(
            "OpenPix delivered a charge whose value cannot be read as cents: {} \
             (correlationID={}) — {error}",
            repr_value(value),
            repr_value(reference)
        ))
    })?;
    let provider_status: &str = payload
        .get("status")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let charge_id: String = ["globalID", "identifier", "correlationID"]
        .into_iter()
        .find_map(|name| text(payload.get(name)))
        .unwrap_or_default();
    let moment = |name: &str| {
        payload
            .get(name)
            .and_then(Value::as_str)
            .and_then(parse_isoformat)
    };
    let mut mapped: PixCharge = PixCharge::new(
        PROVIDER_NAME,
        &charge_id,
        &text(payload.get("correlationID")).unwrap_or_default(),
        amount_cents,
        ChargeStatus::from_value(provider_status).map_or(PaymentStatusEnum::Unknown, charge_status),
        provider_status,
    );
    mapped.br_code = text(payload.get("brCode"));
    mapped.qr_code_image_url = text(payload.get("qrCodeImage"));
    mapped.expires_at = moment("expiresDate");
    mapped.paid_at = moment("paidAt");
    mapped.raw.clone_from(payload);
    Ok(mapped)
}

/// Whether the Pix of a settlement delivery is worth less than the charge
/// asked for, its discount taken off. A value that cannot be read counts as
/// less: nothing says the charge was covered.
fn paid_short(charge: &PixCharge, delivery: &Map<String, Value>) -> bool {
    let Some(paid) = delivery
        .get("pix")
        .and_then(|pix| pix.get("value"))
        .filter(|value| !value.is_null())
    else {
        return false;
    };
    let due: i64 = charge
        .raw
        .get("valueWithDiscount")
        .and_then(|value| to_cents(value).ok())
        .unwrap_or(charge.amount_cents);
    to_cents(paid).map_or(true, |paid| paid < due)
}

/// The refunds of one charge, as `OpenPix` lists them.
struct Refunds<'a> {
    charge_id: &'a str,
    listed: Vec<ChargeRefund>,
}

impl Refunds<'_> {
    /// What was given back, or is on its way: every refund but the rejected
    /// ones.
    fn counted_cents(&self) -> Result<i64, PaymentError> {
        self.listed
            .iter()
            .filter(|refund| refund.status != Some(ChargeRefundStatus::Rejected))
            .try_fold(0_i64, |total, refund| {
                Ok(total.saturating_add(cents(refund.value)?))
            })
    }

    /// The refund already made under `reference`, if any.
    fn find(
        &self,
        reference: &str,
        amount_cents: Option<i64>,
    ) -> Result<Option<PixRefund>, PaymentError> {
        let Some(refund) = self
            .listed
            .iter()
            .find(|refund| refund.correlation_id.as_deref() == Some(reference))
        else {
            return Ok(None);
        };
        let value: i64 = cents(refund.value)?;
        if amount_cents.is_some_and(|amount| amount != value) {
            return Err(PixRefundReferenceConflictException {
                charge_id: self.charge_id.to_owned(),
                refund_reference: reference.to_owned(),
            }
            .into());
        }
        refund_from_api(self.charge_id, refund, reference, self.counted_cents()?).map(Some)
    }
}

fn refund_from_api(
    charge_id: &str,
    refund: &ChargeRefund,
    reference: &str,
    refunded_cents: i64,
) -> Result<PixRefund, PaymentError> {
    let mut mapped: PixRefund = PixRefund::new(
        PROVIDER_NAME,
        charge_id,
        reference,
        cents(refund.value)?,
        refunded_cents,
        refund
            .status
            .map_or(PixRefundStatusEnum::Unknown, refund_status),
        refund.status.map_or("", ChargeRefundStatus::as_str),
    );
    let present = |id: &Option<String>| id.clone().filter(|id| !id.is_empty());
    mapped.provider_refund_id = present(&refund.refund_id);
    mapped.end_to_end_id = present(&refund.end_to_end_id);
    mapped.raw = wire(refund);
    Ok(mapped)
}

/// `OpenPix` through the canonical contract: `OpenPixPixProvider`.
///
/// Creating a charge sends `return_existing=true`, so repeating it with the
/// same reference answers the charge that exists instead of opening another.
///
/// `OpenPix` has no `refunded` state: a refunded charge keeps reading as
/// [`PaymentStatusEnum::Paid`]. Ask
/// [`get_refunded_cents`](PixRefundProvider::get_refunded_cents) what went
/// back.
///
/// ```
/// use tempest_rust_sdk::http_client::{HttpClient, HttpClientConfigError, HttpClientOptions};
/// use tempest_rust_sdk::integrations::payment::PixProvider;
/// use tempest_rust_sdk::integrations::payment::adapters::OpenPixPixProvider;
/// use tempest_rust_sdk::integrations::payment::openpix::{OpenPixClient, OpenPixEnvironmentEnum};
///
/// let http = HttpClient::new(HttpClientOptions {
///     base_url: OpenPixEnvironmentEnum::Sandbox.base_url().to_owned(),
///     default_headers: vec![("Authorization".to_owned(), "<your AppID>".to_owned())],
///     ..HttpClientOptions::default()
/// })?;
/// let provider = OpenPixPixProvider::new(OpenPixClient::new(http));
/// assert_eq!(provider.provider_name(), "openpix");
/// # Ok::<(), HttpClientConfigError>(())
/// ```
#[derive(Debug, Clone)]
pub struct OpenPixPixProvider {
    client: OpenPixClient,
}

impl OpenPixPixProvider {
    /// Charge through `client`.
    #[must_use]
    pub const fn new(client: OpenPixClient) -> Self {
        Self { client }
    }

    async fn create(&self, request: &PixChargeRequest) -> Result<PixCharge, PaymentError> {
        let mut payload: ChargePayload =
            ChargePayload::new(request.reference.as_str(), request.amount_cents);
        payload.comment.clone_from(&request.description);
        payload.expires_in = request.expires_in.map(|window| window.num_seconds());
        payload.customer = customer(request.payer.as_ref());
        let params: CreateChargeParams = CreateChargeParams::default().return_existing(true);
        let response = self.client.create_charge(&params, &payload).await?;
        let Some(charge) = &response.charge else {
            return Err(PaymentError::Failed(
                "OpenPix accepted the charge but returned no charge body.".into(),
            ));
        };
        let mut charge: PixCharge = charge_from_api(charge)?;
        if charge.br_code.is_none() {
            charge.br_code = response.br_code;
        }
        Ok(charge)
    }

    async fn charge(&self, charge_id: &str) -> Result<Charge, PaymentError> {
        self.client
            .get_charge(charge_id)
            .await?
            .charge
            .ok_or_else(|| no_charge(charge_id))
    }

    async fn cancel(&self, charge_id: &str) -> Result<PixCharge, PaymentError> {
        let response = self.client.delete_charge(charge_id).await?;
        let id: Option<&str> = response.id.as_deref().filter(|id| !id.is_empty());
        let mut charge: PixCharge = PixCharge::new(
            PROVIDER_NAME,
            id.unwrap_or(charge_id),
            "",
            0,
            PaymentStatusEnum::Cancelled,
            response.status.as_deref().unwrap_or_default(),
        );
        charge.raw = wire(&response);
        Ok(charge)
    }

    async fn refunds<'a>(
        &self,
        charge_id: &'a str,
        correlation_id: &str,
    ) -> Result<Refunds<'a>, PaymentError> {
        let listed: Vec<ChargeRefund> = self
            .client
            .list_charge_refunds(correlation_id)
            .await?
            .refunds;
        Ok(Refunds { charge_id, listed })
    }

    /// Refund, asking `OpenPix` before and, when the call failed, after.
    ///
    /// Nothing documents what it answers to a repeated refund id, so the
    /// guarantee comes from the list and not from the refusal. When the list
    /// after a failure fails too, the first error is the one reported: it
    /// says whether the money may have moved.
    async fn refund(
        &self,
        charge_id: &str,
        amount_cents: Option<i64>,
        reference: &str,
    ) -> Result<PixRefund, PaymentError> {
        let reference: &str = check_refund(amount_cents, reference)?;
        let charge: Charge = self.charge(charge_id).await?;
        let correlation_id: &str = correlation_id(&charge, charge_id)?;
        let total: i64 = cents(charge.value)?;
        let refunds: Refunds<'_> = self.refunds(charge_id, correlation_id).await?;
        if let Some(existing) = refunds.find(reference, amount_cents)? {
            return Ok(existing);
        }
        let refunded: i64 = refunds.counted_cents()?;
        let refundable: i64 = total.saturating_sub(refunded).max(0);
        let amount: i64 = amount_cents.unwrap_or(refundable);
        if amount == 0 || amount > refundable {
            return Err(PixRefundExceedsBalanceException {
                charge_id: charge_id.to_owned(),
                requested_cents: amount_cents,
                refundable_cents: refundable,
            }
            .into());
        }
        let payload: ChargeRefundPayload = ChargeRefundPayload::new(reference).value(amount);
        let created = match self.client.refund_charge(correlation_id, &payload).await {
            Ok(created) => created,
            Err(error) => {
                let landed: Option<PixRefund> = match self.refunds(charge_id, correlation_id).await
                {
                    Ok(refunds) => refunds.find(reference, Some(amount))?,
                    Err(_) => None,
                };
                return landed.ok_or_else(|| error.into());
            }
        };
        if let Some(refund) = &created.refund
            && refund.status == Some(ChargeRefundStatus::Rejected)
        {
            return refund_from_api(charge_id, refund, reference, refunded);
        }
        let refunded: i64 = refunded.saturating_add(amount);
        if let Some(refund) = &created.refund {
            return refund_from_api(charge_id, refund, reference, refunded);
        }
        let mut refund: PixRefund = PixRefund::new(
            PROVIDER_NAME,
            charge_id,
            reference,
            amount,
            refunded,
            PixRefundStatusEnum::Unknown,
            "",
        );
        refund.raw = Map::from_iter([
            ("correlationID".to_owned(), json!(reference)),
            ("value".to_owned(), json!(amount)),
        ]);
        Ok(refund)
    }

    async fn refunded_cents(&self, charge_id: &str) -> Result<i64, PaymentError> {
        let charge: Charge = self.charge(charge_id).await?;
        self.refunds(charge_id, correlation_id(&charge, charge_id)?)
            .await?
            .counted_cents()
    }
}

fn no_charge(charge_id: &str) -> PaymentError {
    PaymentError::Invalid(format!(
        "OpenPix returned no charge for {}.",
        repr_str(charge_id)
    ))
}

/// The id the refund routes are addressed by.
fn correlation_id<'a>(charge: &'a Charge, charge_id: &str) -> Result<&'a str, PaymentError> {
    charge
        .correlation_id
        .as_deref()
        .filter(|id| !id.is_empty())
        .ok_or_else(|| no_charge(charge_id))
}

impl PixProvider for OpenPixPixProvider {
    fn provider_name(&self) -> &str {
        PROVIDER_NAME
    }

    fn create_pix_charge<'a>(
        &'a self,
        request: &'a PixChargeRequest,
    ) -> BoxFuture<'a, Result<PixCharge, PaymentError>> {
        Box::pin(self.create(request))
    }

    fn get_pix_charge<'a>(
        &'a self,
        charge_id: &'a str,
    ) -> BoxFuture<'a, Result<PixCharge, PaymentError>> {
        Box::pin(async move { charge_from_api(&self.charge(charge_id).await?) })
    }

    /// `OpenPix` answers only the id and a word: the reference comes back
    /// empty and the amount `0`.
    fn cancel_pix_charge<'a>(
        &'a self,
        charge_id: &'a str,
    ) -> BoxFuture<'a, Result<PixCharge, PaymentError>> {
        Box::pin(self.cancel(charge_id))
    }

    fn refund_provider(&self) -> Option<&dyn PixRefundProvider> {
        Some(self)
    }
}

impl PixRefundProvider for OpenPixPixProvider {
    /// The reference is the refund's `correlationID`, unique across the
    /// account, not only on this charge.
    ///
    /// The charge's refunds are listed before the refund goes out, and again
    /// when it fails, so a refund whose answer was lost is found and
    /// answered. Two calls **at the same time** with one reference can both
    /// find nothing: serialize them.
    fn refund_pix_charge<'a>(
        &'a self,
        charge_id: &'a str,
        amount_cents: Option<i64>,
        refund_reference: &'a str,
    ) -> BoxFuture<'a, Result<PixRefund, PaymentError>> {
        Box::pin(self.refund(charge_id, amount_cents, refund_reference))
    }

    fn get_refunded_cents<'a>(
        &'a self,
        charge_id: &'a str,
    ) -> BoxFuture<'a, Result<i64, PaymentError>> {
        Box::pin(self.refunded_cents(charge_id))
    }
}

impl PixWebhookProvider for OpenPixPixProvider {
    type Event = OpenPixWebhookEvent;

    /// A settlement whose Pix is worth less than the charge, discount taken
    /// off, is [`Unknown`](PaymentStatusEnum::Unknown) in both the event and
    /// the charge: Python reports it as paid.
    fn parse_webhook(&self, event: &OpenPixWebhookEvent) -> Result<PixPaymentEvent, PaymentError> {
        let mut event_type: PixEventTypeEnum = event_type(event.event);
        let mut charge: Option<PixCharge> = event
            .payload
            .get("charge")
            .and_then(Value::as_object)
            .map(charge_from_delivery)
            .transpose()?;
        if let Some(charge) = &mut charge
            && event_type == PixEventTypeEnum::ChargePaid
            && paid_short(charge, &event.payload)
        {
            event_type = PixEventTypeEnum::Unknown;
            charge.status = PaymentStatusEnum::Unknown;
        }
        Ok(PixPaymentEvent {
            provider: PROVIDER_NAME.to_owned(),
            event_type,
            provider_event_name: strip(&event.event_name).to_owned(),
            charge,
            raw: event.payload.clone(),
        })
    }
}

/// `OpenPix` as the provider the wallet withdraws through:
/// `OpenPixPayoutProvider`.
///
/// The payout goes out **once**, whatever the retry policy of the client:
/// Python asks for a client that never retries, here
/// [`OpenPixClient::create_payment`] never does.
///
/// [`PayoutError::Rejected`] gives the money back to the wallet, so it is
/// answered only for what cannot have paid:
///
/// | Answer | Outcome |
/// | --- | --- |
/// | `2xx` with `DENIED` or `FAILED` | rejected |
/// | `2xx` with `CONFIRMED` | [`PayoutStatusEnum::Confirmed`] |
/// | `2xx` with anything else, or nothing | [`PayoutStatusEnum::Pending`] |
/// | `400`, `401`, `402`, `403`, `404`, `405`, `406`, `411`, `413`, `414`, `415`, `422`, `431` | rejected, unless the message says the payout exists |
/// | `408`: the request was cut, maybe after it was forwarded | failed |
/// | `409`: a conflict with the state, which may be the payout itself | failed |
/// | `425`: refused as a possible replay of something already sent | failed |
/// | `429`: undocumented here, and it does not say nothing was done | failed |
/// | any other status, a timeout, an answer that cannot be read | failed |
///
/// "Failed" is [`PayoutError::Failed`]: the outcome is unknown and the debit
/// is kept until somebody looks the payout up by its `correlation_id`.
/// Python rejects every `4xx`.
#[derive(Debug, Clone)]
pub struct OpenPixPayoutProvider {
    client: OpenPixClient,
}

impl OpenPixPayoutProvider {
    /// Pay through `http`, whose base URL and `Authorization` are the ones
    /// of an [`OpenPixClient`].
    #[must_use]
    pub const fn new(http: HttpClient) -> Self {
        Self {
            client: OpenPixClient::new(http),
        }
    }

    async fn transfer(&self, request: &PayoutRequest) -> Result<PayoutResult, PayoutError> {
        let mut body: CreatePaymentBodyPixKey = CreatePaymentBodyPixKey::new(
            PaymentCreatePayloadPixKeyType::PixKey,
            request.amount_cents,
            request.pix_key.as_str(),
            alias_type(request.pix_key_type),
            request.correlation_id.as_str(),
        );
        body.comment.clone_from(&request.comment);
        body.auto_approve = Some(true);
        let response: CreatePaymentResponse = self
            .client
            .create_payment(&CreatePaymentBody::PixKey(body))
            .await
            .map_err(payout_error)?;
        let status: Option<OpenEnum<PaymentStatus>> =
            response.payment.and_then(|payment| payment.status);
        let provider_status: Option<String> = match &status {
            Some(OpenEnum::Known(status)) => Some(status.as_str().to_owned()),
            Some(OpenEnum::Unknown(status)) => Some(status.clone()).filter(|text| !text.is_empty()),
            None => None,
        };
        let status: PayoutStatusEnum = match status.as_ref().and_then(OpenEnum::known) {
            Some(refused @ (PaymentStatus::Denied | PaymentStatus::Failed)) => {
                return Err(rejected(format!("OpenPix answered {refused}")));
            }
            Some(PaymentStatus::Confirmed) => PayoutStatusEnum::Confirmed,
            Some(PaymentStatus::Created) | None => PayoutStatusEnum::Pending,
        };
        Ok(PayoutResult {
            correlation_id: strip(&request.correlation_id).to_owned(),
            status,
            provider: PROVIDER_NAME.to_owned(),
            provider_status,
        })
    }
}

impl PayoutProvider for OpenPixPayoutProvider {
    fn provider_name(&self) -> &str {
        PROVIDER_NAME
    }

    fn transfer_to_pix_key<'a>(
        &'a self,
        request: &'a PayoutRequest,
    ) -> BoxFuture<'a, Result<PayoutResult, PayoutError>> {
        Box::pin(self.transfer(request))
    }
}

fn alias_type(kind: PixKeyType) -> PaymentCreatePayloadPixKeyDestinationAliasType {
    match kind {
        PixKeyType::Cpf => PaymentCreatePayloadPixKeyDestinationAliasType::Cpf,
        PixKeyType::Cnpj => PaymentCreatePayloadPixKeyDestinationAliasType::Cnpj,
        PixKeyType::Email => PaymentCreatePayloadPixKeyDestinationAliasType::Email,
        PixKeyType::Phone => PaymentCreatePayloadPixKeyDestinationAliasType::Phone,
        PixKeyType::Random => PaymentCreatePayloadPixKeyDestinationAliasType::Random,
    }
}

fn rejected(message: String) -> PayoutError {
    PayoutError::Rejected(PayoutRejectedException {
        message: Some(message),
        ..PayoutRejectedException::default()
    })
}

/// A refusal when the answer proves nothing was paid, a doubt otherwise.
fn payout_error(error: PaymentClientError) -> PayoutError {
    if let PaymentClientError::Status { response, .. } = &error
        && refuses(response)
    {
        return rejected(format!("OpenPix refused the payout ({})", response.status));
    }
    let error: BoxError = Box::new(PaymentError::from(error));
    PayoutError::Failed(error)
}

/// Whether an answer that is not `2xx` proves the payout was not made.
fn refuses(response: &HttpResponse) -> bool {
    matches!(
        response.status,
        400..=406 | 411 | 413..=415 | 422 | 431
    ) && !says_already_sent(response)
}

/// Whether the message of a refusal hints that the payout exists.
fn says_already_sent(response: &HttpResponse) -> bool {
    let message: String = loads(&response.content)
        .ok()
        .and_then(|body| text(body.get("error")))
        .unwrap_or_else(|| response.text())
        .to_lowercase();
    ALREADY_SENT_WORDS.iter().any(|word| message.contains(word))
}
