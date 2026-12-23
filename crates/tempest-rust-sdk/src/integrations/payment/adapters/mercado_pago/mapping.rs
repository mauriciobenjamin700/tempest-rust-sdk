//! Orders mapped to and from the canonical payment types: the constants and
//! the pure functions, with no network and no client state.
//!
//! Orders are read as raw JSON on purpose: a malformed field the adapter
//! does not use cannot fail a create after the order exists.

use chrono::{DateTime, Utc};
use serde_json::{Map, Value};
use sha1::{Digest, Sha1};
use uuid::Uuid;

use crate::http_client::HttpResponse;
use crate::integrations::payment::mercado_pago::value_cents;
use crate::integrations::payment::{
    CardCharge, PaymentStatusEnum, PixCharge, PixEventTypeEnum, PixPayer, PixRefundStatusEnum,
};
use crate::python::{loads, repr_value};
use crate::schemas::input::{FromInput, InputErrors};

/// Written into `provider` by both adapters.
pub const PROVIDER_NAME: &str = "mercado_pago";

/// Collection path of the Orders API.
pub const ORDERS_PATH: &str = "/v1/orders";

/// Topic of a notification about an order.
pub const ORDER_TOPIC: &str = "order";

/// An order's `status` and the canonical state. Anything else is
/// [`PaymentStatusEnum::Unknown`], with the provider's string kept.
///
/// Two states are refined by `status_detail`: see
/// [`AUTHORIZED_STATUS_DETAIL`] and [`EXPIRED_STATUS_DETAIL`].
pub const STATUS_MAP: [(&str, PaymentStatusEnum); 7] = [
    ("created", PaymentStatusEnum::Pending),
    ("action_required", PaymentStatusEnum::Pending),
    ("processing", PaymentStatusEnum::InAnalysis),
    ("processed", PaymentStatusEnum::Paid),
    ("canceled", PaymentStatusEnum::Cancelled),
    ("failed", PaymentStatusEnum::Failed),
    ("refunded", PaymentStatusEnum::Refunded),
];

/// `status_detail` that makes an `action_required` order an authorization.
pub const AUTHORIZED_STATUS_DETAIL: &str = "waiting_capture";

/// `status_detail` that makes a `canceled` order an expiry.
pub const EXPIRED_STATUS_DETAIL: &str = "expired";

/// The canonical Pix event read off the order's state. A state that is not
/// here is [`PixEventTypeEnum::Unknown`].
pub const STATUS_EVENT_MAP: [(PaymentStatusEnum, PixEventTypeEnum); 5] = [
    (PaymentStatusEnum::Pending, PixEventTypeEnum::ChargeCreated),
    (PaymentStatusEnum::Paid, PixEventTypeEnum::ChargePaid),
    (PaymentStatusEnum::Expired, PixEventTypeEnum::ChargeExpired),
    (
        PaymentStatusEnum::Cancelled,
        PixEventTypeEnum::ChargeCancelled,
    ),
    (
        PaymentStatusEnum::Refunded,
        PixEventTypeEnum::ChargeRefunded,
    ),
];

/// Status and error code of the answers to an order action that mean "not
/// yet", measured right after an order was created. The adapter sends these
/// again, with the same idempotency key.
pub const RETRYABLE_ACTION_ERRORS: [(u16, &str); 2] = [
    (409, "processor_communication_error"),
    (409, "post_processing_operation_pending"),
];

/// Answers worth retrying on a refund only: an approved card order answers
/// it while its capture is still finishing.
pub const REFUND_RETRYABLE_ERRORS: [(u16, &str); 1] = [(422, "unprocessable_entity")];

/// Seconds to wait before each retry of a [`RETRYABLE_ACTION_ERRORS`].
pub const DEFAULT_ACTION_RETRY_DELAYS: [f64; 3] = [1.0, 2.0, 4.0];

/// A refund's `status` and the canonical state. Anything else is
/// [`PixRefundStatusEnum::Unknown`], which **counts** as refunded: no failed
/// refund was ever observed, so no string is trusted to mean one.
pub const REFUND_STATUS_MAP: [(&str, PixRefundStatusEnum); 1] =
    [("processed", PixRefundStatusEnum::Completed)];

/// Error code of an idempotency key reused with another body.
pub const IDEMPOTENCY_KEY_REUSED_CODE: &str = "idempotency_key_already_used";

/// The `409` codes known to refuse the call. Any other `409` is a conflict
/// with the order's state, which may be the call itself, applied by a
/// request whose answer was lost.
pub const REFUSED_CONFLICT_CODES: [&str; 2] =
    [IDEMPOTENCY_KEY_REUSED_CODE, CANNOT_REFUND_ORDER_CODE];

/// Error code of a refund the order's state does not take: it is not paid,
/// or nothing is left of it.
pub const CANNOT_REFUND_ORDER_CODE: &str = "cannot_refund_order";

/// Namespace of the UUID5 a Pix create's `X-Idempotency-Key` is derived
/// from, the Python SDK's.
///
/// Fixed forever: another one changes the key of every reference, and a
/// create retried across the change would open a second order.
pub const PIX_IDEMPOTENCY_NAMESPACE: Uuid = Uuid::from_u128(0xdf785527_7cac_5f33_aae2_6dd6500fcd9b);

/// Namespace of the UUID5 a refund's `X-Idempotency-Key` is derived from,
/// the Python SDK's. Fixed forever, as [`PIX_IDEMPOTENCY_NAMESPACE`].
pub const REFUND_IDEMPOTENCY_NAMESPACE: Uuid =
    Uuid::from_u128(0x6f1b0d2e_4a57_5c3e_9b1d_7d2f0e8a4c61);

/// The empty object a missing block reads as.
static EMPTY: std::sync::LazyLock<Map<String, Value>> = std::sync::LazyLock::new(Map::new);

/// Python's `str(uuid.uuid5(namespace, name))`.
fn uuid5(namespace: Uuid, name: &str) -> String {
    let digest = Sha1::new()
        .chain_update(namespace.as_bytes())
        .chain_update(name.as_bytes())
        .finalize();
    let mut bytes: [u8; 16] = [0; 16];
    bytes.copy_from_slice(&digest[..16]);
    uuid::Builder::from_sha1_bytes(bytes)
        .into_uuid()
        .to_string()
}

/// The `X-Idempotency-Key` of a Pix create, derived from its reference: the
/// default of [`MercadoPagoPixProvider`](super::MercadoPagoPixProvider), and
/// the key the Python SDK sends for the same reference.
///
/// ```
/// use tempest_rust_sdk::integrations::payment::adapters::mercado_pago::reference_idempotency_key;
///
/// let key: String = reference_idempotency_key("order-1042");
/// assert_eq!(key, reference_idempotency_key("order-1042"));
/// assert_ne!(key, reference_idempotency_key("order-1043"));
/// ```
#[must_use]
pub fn reference_idempotency_key(reference: &str) -> String {
    uuid5(PIX_IDEMPOTENCY_NAMESPACE, reference)
}

/// The `X-Idempotency-Key` of a refund, from the order id and the refund's
/// reference.
pub(super) fn refund_idempotency_key(charge_id: &str, refund_reference: &str) -> String {
    uuid5(
        REFUND_IDEMPOTENCY_NAMESPACE,
        &format!("{charge_id}\n{refund_reference}"),
    )
}

/// Whether `value` has the shape of an order id, ASCII letters and digits:
/// Python's `ORDER_ID_PATTERN`.
#[must_use]
pub fn is_order_id(value: &str) -> bool {
    !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_alphanumeric())
}

/// The field as a non-empty string.
pub(super) fn text<'a>(source: &'a Map<String, Value>, key: &str) -> Option<&'a str> {
    source
        .get(key)
        .and_then(Value::as_str)
        .filter(|text| !text.is_empty())
}

/// The field as a string, `""` for anything else.
fn raw_text<'a>(source: &'a Map<String, Value>, key: &str) -> &'a str {
    text(source, key).unwrap_or_default()
}

/// Python's `{source.get(key)!r}`.
fn repr(source: &Map<String, Value>, key: &str) -> String {
    repr_value(source.get(key).unwrap_or(&Value::Null))
}

/// Read an amount into cents, or refuse it: an unreadable amount is never
/// read as zero, because the settlement check compares amounts.
pub(super) fn cents(source: &Map<String, Value>, key: &str) -> Result<i64, String> {
    let value: &Value = match source.get(key) {
        None | Some(Value::Null | Value::Bool(_)) => {
            return Err(format!(
                "Mercado Pago returned no readable {key}: {} (id={})",
                repr(source, key),
                repr(source, "id")
            ));
        }
        Some(value) => value,
    };
    value_cents(value).map_err(|error| {
        format!(
            "Mercado Pago returned a {key} that cannot be read as cents: {} (id={}) — {error}",
            repr(source, key),
            repr(source, "id")
        )
    })
}

/// `transactions.payments[0]`, or an empty object.
pub(super) fn first_payment(order: &Map<String, Value>) -> &Map<String, Value> {
    order
        .get("transactions")
        .and_then(|transactions| transactions.get("payments"))
        .and_then(|payments| payments.get(0))
        .and_then(Value::as_object)
        .unwrap_or(&EMPTY)
}

/// The first payment's `payment_method`, or an empty object.
pub(super) fn payment_method(order: &Map<String, Value>) -> &Map<String, Value> {
    first_payment(order)
        .get("payment_method")
        .and_then(Value::as_object)
        .unwrap_or(&EMPTY)
}

/// The order's canonical state.
fn status(order: &Map<String, Value>) -> PaymentStatusEnum {
    let detail: Option<&str> = text(order, "status_detail");
    match raw_text(order, "status") {
        "canceled" if detail == Some(EXPIRED_STATUS_DETAIL) => PaymentStatusEnum::Expired,
        "action_required" if detail == Some(AUTHORIZED_STATUS_DETAIL) => {
            PaymentStatusEnum::Authorized
        }
        raw => STATUS_MAP
            .iter()
            .find(|(name, _)| *name == raw)
            .map_or(PaymentStatusEnum::Unknown, |(_, status)| *status),
    }
}

/// The canonical Pix event of a state.
pub(super) fn event_of(status: PaymentStatusEnum) -> PixEventTypeEnum {
    STATUS_EVENT_MAP
        .iter()
        .find(|(state, _)| *state == status)
        .map_or(PixEventTypeEnum::Unknown, |(_, event)| *event)
}

/// `transactions.refunds`, oldest first.
pub(super) fn refund_entries(
    order: &Map<String, Value>,
) -> impl DoubleEndedIterator<Item = &Map<String, Value>> {
    order
        .get("transactions")
        .and_then(|transactions| transactions.get("refunds"))
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_object)
}

/// A refund entry's canonical state.
pub(super) fn refund_status(entry: &Map<String, Value>) -> PixRefundStatusEnum {
    let raw: &str = raw_text(entry, "status");
    REFUND_STATUS_MAP
        .iter()
        .find(|(name, _)| *name == raw)
        .map_or(PixRefundStatusEnum::Unknown, |(_, status)| *status)
}

/// Add up `amount` over `entries`, refusing a sum that does not fit.
fn sum_amounts<'a>(
    mut entries: impl Iterator<Item = &'a Map<String, Value>>,
) -> Result<i64, String> {
    entries.try_fold(0_i64, |total, entry| {
        total
            .checked_add(cents(entry, "amount")?)
            .ok_or_else(|| "amount out of range".to_owned())
    })
}

/// The refunds the provider reports as done, for
/// [`CardCharge::refunded_cents`].
fn refunded_cents(order: &Map<String, Value>) -> Result<i64, String> {
    sum_amounts(refund_entries(order).filter(|entry| raw_text(entry, "status") == "processed"))
}

/// Every refund that is not known to have failed: a refund in a state the
/// SDK does not classify counts, so that a retry never refunds twice.
pub(super) fn counted_refund_cents(order: &Map<String, Value>) -> Result<i64, String> {
    sum_amounts(
        refund_entries(order).filter(|entry| refund_status(entry) != PixRefundStatusEnum::Failed),
    )
}

/// The `errors[].code` of an error answer.
pub(super) fn error_codes(response: &HttpResponse) -> Vec<String> {
    let Ok(body) = loads(&response.content) else {
        return Vec::new();
    };
    body.get("errors")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|error| error.get("code")?.as_str().map(str::to_owned))
        .collect()
}

/// The order's `payer`. An empty one is sent as `{}`, and the provider says
/// what is missing.
///
/// The full name goes in `first_name` rather than being split, and the
/// number of digits says whether the document is a CPF or a CNPJ.
pub(super) fn payer_block(payer: Option<&PixPayer>) -> Map<String, Value> {
    let mut block: Map<String, Value> = Map::new();
    let Some(payer) = payer else {
        return block;
    };
    let given = |field: &Option<String>| field.clone().filter(|text| !text.is_empty());
    if let Some(email) = given(&payer.email) {
        block.insert("email".to_owned(), email.into());
    }
    if let Some(name) = given(&payer.name) {
        block.insert("first_name".to_owned(), name.into());
    }
    if let Some(document) = given(&payer.tax_id) {
        let digits: String = document.chars().filter(char::is_ascii_digit).collect();
        let kind: Option<&str> = match digits.len() {
            11 => Some("CPF"),
            14 => Some("CNPJ"),
            _ => None,
        };
        let mut identification: Map<String, Value> = Map::new();
        identification.insert("number".to_owned(), digits.into());
        if let Some(kind) = kind {
            identification.insert("type".to_owned(), kind.into());
        }
        block.insert("identification".to_owned(), identification.into());
    }
    block
}

/// The order's id.
fn order_id(order: &Map<String, Value>) -> Result<&str, String> {
    text(order, "id").ok_or_else(|| "Mercado Pago returned an order without an id.".to_owned())
}

/// A timestamp, or `None` when absent or malformed: a date is cosmetic, and
/// refusing the order over it would invite a retry.
fn moment(value: Option<&str>) -> Option<DateTime<Utc>> {
    let value: Value = Value::from(value.filter(|text| text.contains('-'))?);
    DateTime::<Utc>::from_input(&value, &[], &mut InputErrors::default())
}

/// Whether the payment says less was paid than `total`, or an amount that
/// cannot be read. An order without a `paid_amount` says neither.
fn is_short(order: &Map<String, Value>, total: i64) -> bool {
    let payment: &Map<String, Value> = first_payment(order);
    payment
        .get("paid_amount")
        .is_some_and(|paid| !paid.is_null())
        && cents(payment, "paid_amount").map_or(true, |paid| paid < total)
}

/// The order as the canonical Pix charge. Only a missing id or an
/// unreadable `total_amount` is refused.
///
/// A paid order whose payment carries a `paid_amount` below `total_amount` is
/// [`PaymentStatusEnum::Unknown`]: the charge only has the full amount, which
/// a settlement check would accept.
pub(super) fn to_pix_charge(order: Map<String, Value>) -> Result<PixCharge, String> {
    let method: &Map<String, Value> = payment_method(&order);
    let total: i64 = cents(&order, "total_amount")?;
    let status: PaymentStatusEnum = match status(&order) {
        PaymentStatusEnum::Paid if is_short(&order, total) => PaymentStatusEnum::Unknown,
        status => status,
    };
    let mut charge: PixCharge = PixCharge::new(
        PROVIDER_NAME,
        order_id(&order)?,
        raw_text(&order, "external_reference"),
        total,
        status,
        raw_text(&order, "status"),
    );
    text(&order, "currency")
        .unwrap_or("BRL")
        .clone_into(&mut charge.currency);
    charge.br_code = text(method, "qr_code").map(str::to_owned);
    charge.qr_code_base64 = text(method, "qr_code_base64").map(str::to_owned);
    charge.end_to_end_id = text(method, "e2e_id").map(str::to_owned);
    charge.expires_at = moment(text(first_payment(&order), "date_of_expiration"));
    charge.raw = order;
    Ok(charge)
}

/// The order as the canonical card charge.
///
/// `payer_total_cents` is the payment's `paid_amount`, not the order's
/// `total_paid_amount`: with installments the two differ by a cent, and the
/// payment's is what the payer owes.
pub(super) fn to_card_charge(order: Map<String, Value>) -> Result<CardCharge, String> {
    let method: &Map<String, Value> = payment_method(&order);
    let payment: &Map<String, Value> = first_payment(&order);
    let mut charge: CardCharge = CardCharge::new(
        PROVIDER_NAME,
        order_id(&order)?,
        raw_text(&order, "external_reference"),
        cents(&order, "total_amount")?,
        status(&order),
        raw_text(&order, "status"),
    );
    charge.refunded_cents = refunded_cents(&order)?;
    text(&order, "currency")
        .unwrap_or("BRL")
        .clone_into(&mut charge.currency);
    charge.status_detail = text(payment, "status_detail")
        .or_else(|| text(&order, "status_detail"))
        .map(str::to_owned);
    charge.payment_method_id = text(method, "id").map(str::to_owned);
    charge.installments = method
        .get("installments")
        .and_then(Value::as_u64)
        .and_then(|count| u32::try_from(count).ok());
    charge.installment_amount_cents = cents(method, "installment_amount").ok();
    charge.payer_total_cents = cents(payment, "paid_amount").ok();
    charge.raw = order;
    Ok(charge)
}
